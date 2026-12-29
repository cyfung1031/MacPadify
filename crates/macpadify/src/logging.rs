//! Size-capped file log (ARCHITECTURE.md §7): `logs/<name>.log`, rotated to `<name>.1.log` at
//! 1 MiB, so logs never exceed 2 MiB per process kind. Unbuffered writes: the last line before
//! a crash is on disk. Level: `MACPADIFY_LOG` (error|warn|info|debug|trace), default info.
//! Debug builds also print to stderr. Once settings are loaded, the agent applies
//! `general.log_level` (`mp_agent::level_filter`) unless `MACPADIFY_LOG` is set. Release builds
//! keep at most debug lines (`release_max_level_debug`).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use log::{LevelFilter, Log, Metadata, Record};

const MAX_BYTES: u64 = 1 << 20;

/// After a rotation fails, the next attempt waits this long (or for another `max_bytes` of growth).
const ROTATE_RETRY: Duration = Duration::from_secs(60);

struct FileLog {
    dir: Option<PathBuf>,
    name: &'static str,
    /// The current file is rotated once it reaches this size (`MAX_BYTES`; tests use less).
    max_bytes: u64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The open file and its size in bytes; `None` until the first write.
    file: Option<(File, u64)>,
    /// Set when a rename failed: the file's size then, and when.
    rotation_failed: Option<(u64, Instant)>,
}

pub fn init(dir: Option<PathBuf>, name: &'static str) {
    let level = std::env::var("MACPADIFY_LOG")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(LevelFilter::Info);
    let logger = FileLog::new(dir, name);
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(level);
    }
}

/// Appends one ERROR line to `<dir>/cli-errors.log` without installing the logger. For failures
/// before logging starts (a bad command line). It has its own file, so a second process never
/// rotates the running agent's `agent.log`. Does nothing when there is no logs folder.
pub fn record_error(dir: Option<PathBuf>, message: &str) {
    FileLog::new(dir, "cli-errors").write_line(&format_line(
        log::Level::Error,
        "macpadify",
        format_args!("{message}"),
    ));
}

fn format_line(level: log::Level, target: &str, args: std::fmt::Arguments<'_>) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{secs} {level:5} [{target}] {args}\n")
}

impl FileLog {
    fn new(dir: Option<PathBuf>, name: &'static str) -> FileLog {
        FileLog {
            dir,
            name,
            max_bytes: MAX_BYTES,
            state: Mutex::new(State::default()),
        }
    }

    fn path(&self, suffix: &str) -> Option<PathBuf> {
        Some(
            self.dir
                .as_ref()?
                .join(format!("{}{suffix}.log", self.name)),
        )
    }

    fn open(&self) -> Option<(File, u64)> {
        let path = self.path("")?;
        std::fs::create_dir_all(path.parent()?).ok()?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        Some((file, len))
    }

    /// Writes one whole line, rotating first if the current file is already full. The check runs
    /// after opening, so a file that was left over the limit by an earlier run is moved aside too.
    fn write_line(&self, line: &str) {
        if cfg!(debug_assertions) {
            eprint!("{line}");
        }
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        let state = &mut *guard;
        if state.file.is_none() {
            state.file = self.open();
        }
        if let Some(len) = state.file.as_ref().map(|(_, len)| *len) {
            if rotation_due(len, self.max_bytes, state.rotation_failed, Instant::now()) {
                // Close before renaming: Windows cannot rename an open file.
                state.file = None;
                let renamed = match (self.path(""), self.path(".1")) {
                    (Some(cur), Some(old)) => std::fs::rename(cur, old).is_ok(),
                    _ => false,
                };
                state.rotation_failed = if renamed {
                    None
                } else {
                    Some((len, Instant::now()))
                };
                state.file = self.open();
            }
        }
        if let Some((file, len)) = state.file.as_mut() {
            if file.write_all(line.as_bytes()).is_ok() {
                *len += line.len() as u64;
            }
        }
    }
}

/// Whether a file of `len` bytes should be rotated now. After a failed rename (`failed` holds the
/// size and time of the failure) it is retried only once the file has grown by another `max_bytes`
/// or a minute has passed, so a rename that stays blocked is not retried on every line.
fn rotation_due(len: u64, max_bytes: u64, failed: Option<(u64, Instant)>, now: Instant) -> bool {
    if len < max_bytes {
        return false;
    }
    match failed {
        None => true,
        Some((failed_len, failed_at)) => {
            len >= failed_len.saturating_add(max_bytes)
                || now.saturating_duration_since(failed_at) >= ROTATE_RETRY
        }
    }
}

impl Log for FileLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        self.write_line(&format_line(
            record.level(),
            record.target(),
            *record.args(),
        ));
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some((file, _)) = guard.file.as_mut() {
                let _ = file.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// A unique scratch directory per test, removed on drop (no extra dev-dependencies).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str) -> TempDir {
            let dir = std::env::temp_dir()
                .join(format!("macpadify-logtest-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A file log in `dir` that rotates at `max_bytes`.
    fn file_log(dir: &Path, max_bytes: u64) -> FileLog {
        FileLog {
            max_bytes,
            ..FileLog::new(Some(dir.to_path_buf()), "agent")
        }
    }

    /// Logs one INFO line through the `log` facade, as the agent does.
    fn info(log: &FileLog, msg: &str) {
        log::set_max_level(LevelFilter::Info);
        log.log(
            &Record::builder()
                .args(format_args!("{msg}"))
                .level(log::Level::Info)
                .target("test")
                .build(),
        );
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn rotates_a_file_that_is_already_at_the_limit_before_writing() {
        let tmp = TempDir::new("already-full");
        let current = tmp.0.join("agent.log");
        std::fs::write(&current, vec![b'x'; MAX_BYTES as usize]).unwrap();

        info(&file_log(&tmp.0, MAX_BYTES), "first line of this run");

        let rotated = std::fs::metadata(tmp.0.join("agent.1.log")).expect("rotated file exists");
        assert_eq!(
            rotated.len(),
            MAX_BYTES,
            "old content moved aside unchanged"
        );
        let now = read(&current);
        assert!(now.ends_with("first line of this run\n"));
        assert!(
            now.len() < 1024,
            "new file holds only this run's line, got {} bytes",
            now.len()
        );
    }

    #[test]
    fn appends_to_an_existing_file_below_the_limit() {
        let tmp = TempDir::new("append");
        std::fs::write(tmp.0.join("agent.log"), "earlier run\n").unwrap();

        info(&file_log(&tmp.0, 1000), "this run");

        let text = read(&tmp.0.join("agent.log"));
        assert!(
            text.starts_with("earlier run\n"),
            "earlier content kept: {text:?}"
        );
        assert!(text.ends_with(" INFO  [test] this run\n"), "{text:?}");
        assert!(
            !tmp.0.join("agent.1.log").exists(),
            "no rotation below the limit"
        );
    }

    #[test]
    fn rotates_once_the_limit_is_reached_and_keeps_one_old_file() {
        let tmp = TempDir::new("rotate");
        let log = file_log(&tmp.0, 100);
        // Each line is 53 bytes, so every second write finds the file at the 100-byte limit.
        // Lines 00-01 rotate out at line 02, 02-04 at line 05, 05-07 at line 08.
        let filler = "-".repeat(20);
        for i in 0..10 {
            info(&log, &format!("line {i:02} {filler}"));
        }

        let current = read(&tmp.0.join("agent.log"));
        let previous = read(&tmp.0.join("agent.1.log"));
        assert!(
            current.ends_with(&format!("line 09 {filler}\n")),
            "newest line is in the live file"
        );
        assert!(
            current.contains("line 08 "),
            "the live file holds the lines since the last rotation"
        );
        assert!(
            !current.contains("line 07 "),
            "rotated lines left the live file"
        );
        assert!(
            previous.ends_with(&format!("line 07 {filler}\n")),
            "the rotated file ends where the live one starts"
        );
        assert!(
            !previous.contains("line 04 "),
            "only one rotated file is kept, older lines are dropped"
        );
        assert!(
            !tmp.0.join("agent.2.log").exists(),
            "no second rotated file"
        );
    }

    #[test]
    fn each_file_stays_within_the_limit_plus_one_line() {
        let tmp = TempDir::new("size");
        let limit = 300;
        let log = file_log(&tmp.0, limit);
        for _ in 0..200 {
            info(&log, &"x".repeat(60));
        }
        // A file is rotated only before a write, so it can exceed the limit by one line at most.
        // A formatted line here is about 85 bytes (timestamp, level, target, 60 chars, newline).
        let max_allowed = limit + 100;
        for name in ["agent.log", "agent.1.log"] {
            let len = std::fs::metadata(tmp.0.join(name))
                .map(|m| m.len())
                .unwrap_or(0);
            assert!(len <= max_allowed, "{name} is {len} bytes, limit {limit}");
        }
    }

    #[test]
    fn record_error_appends_to_cli_errors_and_leaves_agent_log_alone() {
        let tmp = TempDir::new("record-error");
        std::fs::write(tmp.0.join("agent.log"), "the running agent\n").unwrap();

        record_error(Some(tmp.0.clone()), "unknown argument `--x`");
        record_error(Some(tmp.0.clone()), "second failure");

        assert_eq!(read(&tmp.0.join("agent.log")), "the running agent\n");
        let text = read(&tmp.0.join("cli-errors.log"));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].ends_with(" ERROR [macpadify] unknown argument `--x`"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].ends_with(" ERROR [macpadify] second failure"),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn record_error_without_a_logs_folder_does_nothing() {
        record_error(None, "no folder");
    }

    #[test]
    fn a_blocked_rotation_keeps_every_line_and_is_not_retried_on_each_line() {
        let tmp = TempDir::new("blocked-rotation");
        let limit = 100;
        std::fs::write(tmp.0.join("agent.log"), vec![b'x'; limit as usize]).unwrap();
        // A directory where the rotated file should go makes the rename fail.
        std::fs::create_dir(tmp.0.join("agent.1.log")).unwrap();
        let log = file_log(&tmp.0, limit);

        info(&log, "while blocked");
        std::fs::remove_dir(tmp.0.join("agent.1.log")).unwrap();
        // Less than another limit's worth of growth, and well under a minute: no retry yet.
        info(&log, "still growing");
        assert!(
            !tmp.0.join("agent.1.log").exists(),
            "rotation retried before the file grew by a limit's worth"
        );
        let text = read(&tmp.0.join("agent.log"));
        assert!(text.contains("while blocked") && text.contains("still growing"));

        // Once the file has grown by a limit's worth, the rotation happens. Later rotations would
        // overwrite the rotated file, so the size is checked at the first one.
        let mut i = 0;
        while !tmp.0.join("agent.1.log").exists() {
            assert!(i < 20, "no rotation after {i} more lines");
            info(&log, &format!("filler {i:02} {}", "-".repeat(20)));
            i += 1;
        }
        let rotated = std::fs::metadata(tmp.0.join("agent.1.log")).expect("rotated file");
        assert!(
            rotated.len() >= limit + limit,
            "rotated only after growing by a limit, got {} bytes",
            rotated.len()
        );
    }

    #[test]
    fn rotation_waits_for_a_limit_of_growth_or_a_minute_after_a_failure() {
        let t0 = Instant::now();
        let minute = ROTATE_RETRY;
        let failed = Some((100, t0));
        // Below the limit nothing is due, whatever the history.
        assert!(!rotation_due(99, 100, None, t0 + minute * 2));
        // A file at the limit with no earlier failure is rotated at once.
        assert!(rotation_due(100, 100, None, t0));
        // After a failure at 100 bytes: not again until 200 bytes, or a minute.
        assert!(!rotation_due(150, 100, failed, t0));
        assert!(!rotation_due(
            199,
            100,
            failed,
            t0 + Duration::from_secs(59)
        ));
        assert!(rotation_due(200, 100, failed, t0));
        assert!(rotation_due(150, 100, failed, t0 + minute));
        assert!(rotation_due(150, 100, failed, t0 + minute * 3));
    }

    #[test]
    fn format_line_has_timestamp_level_target_and_message() {
        let line = format_line(log::Level::Warn, "target", format_args!("message {}", 7));
        assert!(line.ends_with(" WARN  [target] message 7\n"), "{line:?}");
        assert!(
            line.split(' ').next().unwrap().parse::<u64>().is_ok(),
            "{line:?}"
        );
    }
}
