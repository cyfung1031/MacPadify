//! Size-capped file log (ARCHITECTURE.md §7): `logs/<name>.log`, rotated to `<name>.1.log` at
//! 1 MiB, so logs never exceed 2 MiB per process kind. Unbuffered writes: the last line before
//! a crash is on disk. Level: `MACPADIFY_LOG` (error|warn|info|debug|trace), default info.
//! Debug builds also print to stderr. TODO \[P2\]: apply `general.log_level` via `log::set_max_level`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use log::{LevelFilter, Log, Metadata, Record};

const MAX_BYTES: u64 = 1 << 20;

struct FileLog {
    dir: Option<PathBuf>,
    name: &'static str,
    /// The current file is rotated once it reaches this size (`MAX_BYTES`; tests use less).
    max_bytes: u64,
    /// The open file and its size in bytes; `None` until the first write.
    file: Mutex<Option<(File, u64)>>,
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

/// Appends one ERROR line to `<dir>/agent.log` without installing the logger. For failures before
/// logging starts (a bad command line), which would otherwise leave no trace. Does nothing when
/// there is no logs folder.
pub fn record_error(dir: Option<PathBuf>, message: &str) {
    FileLog::new(dir, "agent").write_line(&format_line(
        log::Level::Error,
        "macpadify",
        format_args!("{message}"),
    ));
}

fn format_line(level: log::Level, target: &str, args: std::fmt::Arguments) -> String {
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
            file: Mutex::new(None),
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
        let Ok(mut guard) = self.file.lock() else {
            return;
        };
        if guard.is_none() {
            *guard = self.open();
        }
        if guard
            .as_ref()
            .is_some_and(|(_, len)| *len >= self.max_bytes)
        {
            // Close before renaming: Windows cannot rename an open file.
            *guard = None;
            if let (Some(cur), Some(old)) = (self.path(""), self.path(".1")) {
                let _ = std::fs::rename(cur, old);
            }
            *guard = self.open();
        }
        if let Some((file, len)) = guard.as_mut() {
            if file.write_all(line.as_bytes()).is_ok() {
                *len += line.len() as u64;
            }
        }
    }
}

impl Log for FileLog {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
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
        if let Ok(mut guard) = self.file.lock() {
            if let Some((file, _)) = guard.as_mut() {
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
    fn record_error_appends_an_error_line_to_agent_log() {
        let tmp = TempDir::new("record-error");
        record_error(Some(tmp.0.clone()), "unknown argument `--x`");
        record_error(Some(tmp.0.clone()), "second failure");

        let text = read(&tmp.0.join("agent.log"));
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
    fn format_line_has_timestamp_level_target_and_message() {
        let line = format_line(log::Level::Warn, "target", format_args!("message {}", 7));
        assert!(line.ends_with(" WARN  [target] message 7\n"), "{line:?}");
        assert!(
            line.split(' ').next().unwrap().parse::<u64>().is_ok(),
            "{line:?}"
        );
    }
}
