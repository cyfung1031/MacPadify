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
    file: Mutex<Option<(File, u64)>>,
}

pub fn init(dir: Option<PathBuf>, name: &'static str) {
    let level = std::env::var("MACPADIFY_LOG")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(LevelFilter::Info);
    let logger = FileLog {
        dir,
        name,
        file: Mutex::new(None),
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(level);
    }
}

impl FileLog {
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
}

impl Log for FileLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let line = format!(
            "{secs} {:5} [{}] {}\n",
            record.level(),
            record.target(),
            record.args()
        );
        if cfg!(debug_assertions) {
            eprint!("{line}");
        }
        let Ok(mut guard) = self.file.lock() else {
            return;
        };
        if guard.as_ref().is_some_and(|(_, len)| *len >= MAX_BYTES) {
            *guard = None;
            if let (Some(cur), Some(old)) = (self.path(""), self.path(".1")) {
                let _ = std::fs::rename(cur, old);
            }
        }
        if guard.is_none() {
            *guard = self.open();
        }
        if let Some((file, len)) = guard.as_mut() {
            if file.write_all(line.as_bytes()).is_ok() {
                *len += line.len() as u64;
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.file.lock() {
            if let Some((file, _)) = guard.as_mut() {
                let _ = file.flush();
            }
        }
    }
}
