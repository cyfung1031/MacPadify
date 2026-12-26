//! Where MacPadify keeps its files (ARCHITECTURE.md §7). Resolution order:
//! 1. `MACPADIFY_CONFIG_DIR` (dev runs, tests); an empty value is ignored;
//! 2. portable mode: a folder named `MacPadifyData` next to the executable — everything stays
//!    inside it, so the app runs from a USB stick or a synced folder without touching %APPDATA%;
//! 3. `%APPDATA%\MacPadify` (macOS dev: `~/Library/Application Support/MacPadify`,
//!    other Unix: `$XDG_CONFIG_HOME/MacPadify` or `~/.config/MacPadify`).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Name of the folder that switches on portable mode when it sits next to the executable.
pub const PORTABLE_DIR: &str = "MacPadifyData";

#[derive(Debug, Clone, PartialEq, Eq)]
/// Where MacPadify keeps its files.
pub struct Paths {
    /// The data folder.
    pub root: PathBuf,
    /// The folder is `MacPadifyData` next to the executable, so nothing is written elsewhere.
    pub portable: bool,
}

impl Paths {
    /// `None` only when no home/app-data location exists at all. Directories are not created
    /// here; every writer creates its own parent (see [`atomic_write`]).
    pub fn resolve() -> Option<Paths> {
        Self::resolve_with(|k| std::env::var_os(k), std::env::current_exe().ok())
    }

    /// [`Paths::resolve`] with the environment and executable path injected, for tests.
    fn resolve_with(
        var: impl Fn(&str) -> Option<std::ffi::OsString>,
        exe: Option<PathBuf>,
    ) -> Option<Paths> {
        let non_empty = |k: &str| var(k).filter(|v| !v.is_empty());
        if let Some(d) = non_empty("MACPADIFY_CONFIG_DIR") {
            return Some(Paths {
                root: PathBuf::from(d),
                portable: false,
            });
        }
        if let Some(dir) = exe.and_then(|exe| Some(exe.parent()?.join(PORTABLE_DIR))) {
            if dir.is_dir() {
                return Some(Paths {
                    root: dir,
                    portable: true,
                });
            }
        }
        user_config_dir(&var).map(|d| Paths {
            root: d.join("MacPadify"),
            portable: false,
        })
    }

    /// `settings.toml`.
    pub fn settings(&self) -> PathBuf {
        self.root.join("settings.toml")
    }

    /// Windows touchpad values as they were before MacPadify changed them (WINDOWS_INTEGRATION.md §4).
    pub fn windows_originals(&self) -> PathBuf {
        self.root.join("windows-originals.toml")
    }

    /// The executables this installation has registered to start at sign-in (WINDOWS_INTEGRATION.md §6).
    pub fn autostart_record(&self) -> PathBuf {
        self.root.join("autostart.toml")
    }

    /// The log folder.
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Where gesture recordings (`.mprec`) are saved.
    pub fn recordings(&self) -> PathBuf {
        self.root.join("recordings")
    }
}

/// Per-platform user config base. Relative `XDG_CONFIG_HOME` values are ignored (XDG spec).
fn user_config_dir(var: &impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let non_empty = |k: &str| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        non_empty("APPDATA")
    } else if cfg!(target_os = "macos") {
        non_empty("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        non_empty("XDG_CONFIG_HOME")
            .filter(|p| p.is_absolute())
            .or_else(|| non_empty("HOME").map(|h| h.join(".config")))
    }
}

/// Atomic replace of `path` with `bytes`.
///
/// 1. Creates the parent directory if it is missing.
/// 2. Creates a temp file with a name unique to this process and call (`<name>.<pid>.<n>.tmp`)
///    using `create_new`. If that name already exists (a stale file from a crashed process that
///    reused the pid), another name is tried; the existing file is never touched.
/// 3. `fsync`s the temp file, renames it over `path` (atomic replace on Windows and POSIX), and
///    on Unix `fsync`s the directory, best effort.
///
/// Guarantee: other readers see either the old file or the complete new one, never a truncated
/// mix (atomic visibility). Durability across a power cut is best effort: it relies on the
/// filesystem honouring rename ordering, and a failed directory `fsync` (or a newly created
/// parent directory) is not reported. On any error the temp file this call created is removed;
/// files it did not create are left alone. Last-writer-wins when two processes race; neither
/// produces a torn file.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    fs::create_dir_all(dir)?;
    let (tmp, mut file) = create_tmp(path)?;
    let synced = write_and_sync(&mut file, bytes);
    drop(file); // Closed before rename or removal (Windows cannot do either on an open file).
    let written = synced.and_then(|()| rename_replace(&tmp, path));
    if let Err(e) = written {
        // Ours: `create_tmp` created it exclusively.
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(dir);
    Ok(())
}

/// Distinct temp names tried before giving up.
const TMP_ATTEMPTS: u32 = 16;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_tmp_path(path: &Path) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{n}.tmp", std::process::id()));
    PathBuf::from(tmp)
}

/// Exclusively creates a fresh temp file next to `path`. A name that already exists belongs to
/// someone else: skip it, never remove it.
fn create_tmp(path: &Path) -> io::Result<(PathBuf, fs::File)> {
    let mut last = None;
    for _ in 0..TMP_ATTEMPTS {
        let tmp = unique_tmp_path(path);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("no temp file name available")))
}

fn write_and_sync(f: &mut fs::File, bytes: &[u8]) -> io::Result<()> {
    f.write_all(bytes)?;
    f.sync_all()
}

/// Windows can refuse a rename while another process has the destination open (antivirus
/// scanners, indexers). A few short retries make that transient case invisible. At most
/// `ATTEMPTS` renames are tried in total.
fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    const ATTEMPTS: u32 = 5;
    let mut attempt = 1;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if cfg!(windows) && attempt < ATTEMPTS && is_transient_busy(&e) => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(10 * u64::from(attempt)));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Windows error codes for "file in use" (`ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`,
/// `ERROR_LOCK_VIOLATION`). The raw code is checked as well as the kind, because the `ErrorKind`
/// that the sharing codes map to depends on the Rust version.
#[cfg(windows)]
fn is_transient_busy(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(not(windows))]
fn is_transient_busy(_: &io::Error) -> bool {
    false
}

/// Best-effort directory fsync (POSIX only; Windows cannot open a directory for this). Failure
/// is ignored: the rename has already happened, and some filesystems reject the call.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

/// Age after which a temp file is a leftover of a crashed write rather than one still being
/// written. A write takes milliseconds, so minutes is a wide margin.
const STALE_TMP_AGE: Duration = Duration::from_secs(5 * 60);

/// Removes leftovers that a crash stranded beside `path`: files named exactly
/// `<name>.<pid>.<n>.tmp` (the pattern [`unique_tmp_path`] makes) whose pid is not this process
/// and that are at least [`STALE_TMP_AGE`] old at `now`. Anything else is left alone, and a file
/// that cannot be read or removed is skipped: this is cleanup, not a load failure.
pub(crate) fn remove_stale_temp_files(path: &Path, now: SystemTime) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let own_pid = std::process::id();
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else {
            continue;
        };
        if !is_leftover_temp_name(file, name, own_pid) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        // A modification time after `now` (a clock that moved back) is not old enough to remove.
        if now
            .duration_since(modified)
            .is_ok_and(|age| age >= STALE_TMP_AGE)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether `file` is `<name>.<pid>.<n>.tmp` for a pid other than `own_pid`. Both numbers must be
/// plain digits, so a name this module would not have made is never matched.
fn is_leftover_temp_name(file: &str, name: &str, own_pid: u32) -> bool {
    let rest = file
        .strip_prefix(name)
        .and_then(|r| r.strip_prefix('.'))
        .and_then(|r| r.strip_suffix(".tmp"));
    let Some((pid, counter)) = rest.and_then(|r| r.split_once('.')) else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(counter) && digits(pid) && pid.parse::<u32>().is_ok_and(|p| p != own_pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::ffi::OsString;

    /// A unique scratch directory under the system temp dir. Removed by the caller.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "macpadify-paths-{name}-{}-{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn atomic_write_replaces() {
        let dir = scratch("replace");
        let file = dir.join("a.toml");
        atomic_write(&file, b"one").unwrap();
        atomic_write(&file, b"two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two");
        assert!(!dir.join("a.toml.tmp").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn atomic_write_creates_missing_parent_directories() {
        let dir = scratch("mkdir");
        let file = dir.join("deep/er/a.toml");
        atomic_write(&file, b"x").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"x");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn atomic_write_leaves_no_temp_files_behind() {
        let dir = scratch("notmp");
        let file = dir.join("a.toml");
        for i in 0..5 {
            atomic_write(&file, format!("v{i}").as_bytes()).unwrap();
        }
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        assert_eq!(fs::read(&file).unwrap(), b"v4");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn colliding_temp_name_is_skipped_and_never_deleted() {
        // Review CFG-03: a stale temp file with the next name belongs to someone else.
        let dir = scratch("collide");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.toml");
        let n = TMP_COUNTER.load(Ordering::Relaxed);
        let mut stale = Vec::new();
        for k in 0..4 {
            let mut name = file.as_os_str().to_owned();
            name.push(format!(".{}.{}.tmp", std::process::id(), n + k));
            let p = PathBuf::from(name);
            fs::write(&p, b"not mine").unwrap();
            stale.push(p);
        }
        atomic_write(&file, b"new").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"new");
        for p in &stale {
            // Parallel tests share the counter, so not every name was necessarily tried; none
            // of them may have been removed or overwritten.
            assert_eq!(fs::read(p).unwrap(), b"not mine", "{}", p.display());
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn atomic_write_accepts_empty_payload() {
        let dir = scratch("empty");
        let file = dir.join("a.toml");
        atomic_write(&file, b"").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn atomic_write_accepts_bare_file_name() {
        // A path with no parent component must not try to create "" as a directory.
        let rel = PathBuf::from(format!("macpadify-bare-{}.toml", std::process::id()));
        atomic_write(&rel, b"ok").unwrap();
        assert_eq!(fs::read(&rel).unwrap(), b"ok");
        let _ = fs::remove_file(rel);
    }

    #[test]
    fn atomic_write_failure_removes_its_temp_file() {
        let dir = scratch("fail");
        fs::create_dir_all(&dir).unwrap();
        // The destination is a directory, so the rename must fail after the temp file is written.
        let file = dir.join("blocked");
        fs::create_dir_all(&file).unwrap();
        assert!(atomic_write(&file, b"data").is_err());
        let leftovers = fs::read_dir(&dir).unwrap().count();
        assert_eq!(leftovers, 1, "only the blocking directory may remain");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn atomic_write_under_a_file_parent_reports_an_error() {
        let dir = scratch("notdir");
        fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("file");
        fs::write(&blocker, b"x").unwrap();
        assert!(atomic_write(&blocker.join("child.toml"), b"y").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_writers_never_produce_a_torn_file() {
        let dir = scratch("race");
        let file = dir.join("settings.toml");
        let payloads: Vec<Vec<u8>> = (0..4u8).map(|i| vec![b'a' + i; 64 * 1024]).collect();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            // A reader runs alongside the writers. Any read that succeeds must be exactly one
            // writer's payload; a read may fail while a rename is in progress (Windows), which is
            // fine.
            let reader = s.spawn(|| {
                let mut reads = 0u32;
                while !done.load(Ordering::Acquire) {
                    if let Ok(bytes) = fs::read(&file) {
                        assert!(
                            payloads.contains(&bytes),
                            "torn read: {} bytes match no writer",
                            bytes.len()
                        );
                        reads += 1;
                    }
                    std::thread::yield_now();
                }
                reads
            });
            let writers: Vec<_> = payloads
                .iter()
                .map(|p| {
                    let file = file.clone();
                    s.spawn(move || {
                        for _ in 0..20 {
                            // Renames may race and fail; the write that succeeds must be whole.
                            let _ = atomic_write(&file, p);
                        }
                    })
                })
                .collect();
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::Release);
            reader.join().unwrap();
        });
        let got = fs::read(&file).unwrap();
        assert!(
            payloads.contains(&got),
            "final file must equal exactly one writer's payload"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn env_override_wins_and_empty_override_is_ignored() {
        let p = Paths::resolve_with(
            env(&[("MACPADIFY_CONFIG_DIR", "/x/y"), ("HOME", "/h")]),
            None,
        )
        .unwrap();
        assert_eq!(
            p,
            Paths {
                root: PathBuf::from("/x/y"),
                portable: false
            }
        );

        if cfg!(all(unix, not(target_os = "macos"))) {
            let p = Paths::resolve_with(env(&[("MACPADIFY_CONFIG_DIR", ""), ("HOME", "/h")]), None)
                .unwrap();
            assert_eq!(p.root, PathBuf::from("/h/.config/MacPadify"));
        }
    }

    #[test]
    fn portable_folder_next_to_exe_is_used_when_present() {
        let dir = scratch("portable");
        let exe_dir = dir.join("app");
        fs::create_dir_all(exe_dir.join(PORTABLE_DIR)).unwrap();
        let exe = exe_dir.join("macpadify.exe");
        let p =
            Paths::resolve_with(env(&[("HOME", "/h"), ("APPDATA", "/roam")]), Some(exe)).unwrap();
        assert!(p.portable);
        assert_eq!(p.root, exe_dir.join(PORTABLE_DIR));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_portable_folder_falls_back_to_user_config() {
        let dir = scratch("noportable");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("macpadify.exe");
        let p = Paths::resolve_with(
            env(&[
                ("HOME", "/h"),
                ("APPDATA", "/roam"),
                ("XDG_CONFIG_HOME", "/cfg"),
            ]),
            Some(exe),
        )
        .unwrap();
        assert!(!p.portable);
        assert!(p.root.ends_with("MacPadify"), "{:?}", p.root);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn portable_marker_that_is_a_file_is_not_portable_mode() {
        let dir = scratch("portablefile");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(PORTABLE_DIR), b"not a folder").unwrap();
        // APPDATA is the user-config base on Windows; HOME is used elsewhere.
        let p = Paths::resolve_with(
            env(&[("HOME", "/h"), ("APPDATA", "/h")]),
            Some(dir.join("macpadify.exe")),
        )
        .unwrap();
        assert!(!p.portable);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn no_home_and_no_override_yields_none_on_unix() {
        if cfg!(unix) {
            assert_eq!(Paths::resolve_with(env(&[]), None), None);
        }
    }

    #[test]
    fn relative_xdg_config_home_is_ignored() {
        if cfg!(all(unix, not(target_os = "macos"))) {
            let p = Paths::resolve_with(
                env(&[("XDG_CONFIG_HOME", "relative/cfg"), ("HOME", "/h")]),
                None,
            )
            .unwrap();
            assert_eq!(p.root, PathBuf::from("/h/.config/MacPadify"));
            let p = Paths::resolve_with(
                env(&[("XDG_CONFIG_HOME", "/abs/cfg"), ("HOME", "/h")]),
                None,
            )
            .unwrap();
            assert_eq!(p.root, PathBuf::from("/abs/cfg/MacPadify"));
        }
    }

    #[test]
    fn stale_temp_files_of_other_processes_are_removed_once_old_enough() {
        let dir = scratch("staletmp");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.toml");
        let own = std::process::id();
        let other = own.wrapping_add(1);
        // (name, removed once stale). Only a crashed writer's own temp name may go.
        let cases = [
            (format!("settings.toml.{other}.3.tmp"), true),
            (format!("settings.toml.{other}.0.tmp"), true),
            (format!("settings.toml.{own}.3.tmp"), false),
            ("settings.toml.bad".to_owned(), false),
            ("settings.toml.bad.1".to_owned(), false),
            (format!("settings.toml.{other}.tmp"), false),
            (format!("settings.toml.x{other}.3.tmp"), false),
            (format!("settings.toml.+{other}.3.tmp"), false),
            (format!("settings.toml.{other}.3.4.tmp"), false),
            (format!("settings.toml.{other}.3.tmp.bak"), false),
            (format!("other.toml.{other}.3.tmp"), false),
            ("settings.toml".to_owned(), false),
        ];
        for (name, _) in &cases {
            fs::write(dir.join(name), b"x").unwrap();
        }

        // Just written: a write from another process may still be in progress.
        let now = SystemTime::now();
        remove_stale_temp_files(&file, now);
        for (name, _) in &cases {
            assert!(dir.join(name).exists(), "{name} removed while fresh");
        }

        // Ten minutes on, every candidate is old; only the other processes' names go.
        remove_stale_temp_files(&file, now + Duration::from_secs(600));
        for (name, removed) in &cases {
            assert_eq!(dir.join(name).exists(), !removed, "{name}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn derived_file_locations_sit_under_root() {
        let p = Paths {
            root: PathBuf::from("/r"),
            portable: false,
        };
        assert_eq!(p.settings(), PathBuf::from("/r/settings.toml"));
        assert_eq!(
            p.windows_originals(),
            PathBuf::from("/r/windows-originals.toml")
        );
        assert_eq!(p.logs(), PathBuf::from("/r/logs"));
        assert_eq!(p.recordings(), PathBuf::from("/r/recordings"));
    }
}
