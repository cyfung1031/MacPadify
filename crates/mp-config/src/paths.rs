//! Where MacPadify keeps its files (ARCHITECTURE.md §7). Resolution order:
//! 1. `MACPADIFY_CONFIG_DIR` (dev runs, tests);
//! 2. portable mode: a folder named `MacPadifyData` next to the executable — everything stays
//!    inside it, so the app runs from a USB stick or a synced folder without touching %APPDATA%;
//! 3. `%APPDATA%\MacPadify` (macOS dev: `~/Library/Application Support/MacPadify`,
//!    other Unix: `$XDG_CONFIG_HOME/MacPadify` or `~/.config/MacPadify`).

use std::path::{Path, PathBuf};

/// Name of the folder that switches on portable mode when it sits next to the executable.
pub const PORTABLE_DIR: &str = "MacPadifyData";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub root: PathBuf,
    pub portable: bool,
}

impl Paths {
    /// `None` only when no home/app-data location exists at all.
    pub fn resolve() -> Option<Paths> {
        if let Some(d) = std::env::var_os("MACPADIFY_CONFIG_DIR") {
            return Some(Paths {
                root: PathBuf::from(d),
                portable: false,
            });
        }
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join(PORTABLE_DIR)))
        {
            if dir.is_dir() {
                return Some(Paths {
                    root: dir,
                    portable: true,
                });
            }
        }
        user_config_dir().map(|d| Paths {
            root: d.join("MacPadify"),
            portable: false,
        })
    }

    pub fn settings(&self) -> PathBuf {
        self.root.join("settings.toml")
    }

    /// Windows touchpad values as they were before MacPadify changed them (WINDOWS_INTEGRATION.md §4).
    pub fn windows_originals(&self) -> PathBuf {
        self.root.join("windows-originals.toml")
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn recordings(&self) -> PathBuf {
        self.root.join("recordings")
    }
}

fn user_config_dir() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config")))
    }
}

/// Crash-safe replace: write `<path>.tmp`, flush to disk, rename over `path`.
/// A power cut leaves either the old or the new file, never a truncated one.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces() {
        let dir = std::env::temp_dir().join(format!("macpadify-paths-{}", std::process::id()));
        let file = dir.join("a.toml");
        atomic_write(&file, b"one").unwrap();
        atomic_write(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        assert!(!dir.join("a.toml.tmp").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
