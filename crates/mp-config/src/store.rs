//! Load/save `settings.toml`. Only the agent uses this (single-writer rule, ARCHITECTURE.md §2).

use std::fs;
use std::path::{Path, PathBuf};

use crate::schema::Settings;
use crate::validate::{normalize, Warning};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot serialize settings: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("no config directory available")]
    NoConfigDir,
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(path: PathBuf) -> Self {
        SettingsStore { path }
    }

    /// `settings.toml` in the data folder chosen by [`crate::Paths::resolve`] (portable or %APPDATA%).
    pub fn default_location() -> Result<Self, StoreError> {
        let paths = crate::Paths::resolve().ok_or(StoreError::NoConfigDir)?;
        Ok(SettingsStore::new(paths.settings()))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Missing file ⇒ defaults (and saved). Corrupt file ⇒ backed up as `settings.toml.bad`,
    /// defaults returned with a warning. Never fails the agent startup for content problems.
    pub fn load(&self) -> Result<(Settings, Vec<Warning>), StoreError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut s = Settings::default();
                let w = normalize(&mut s);
                self.save(&s)?;
                return Ok((s, w));
            }
            Err(source) => {
                return Err(StoreError::Io {
                    path: self.path.clone(),
                    source,
                })
            }
        };

        let parsed = text.parse::<toml::Table>().ok().and_then(|mut table| {
            let migrated = crate::migrate::migrate(&mut table);
            toml::Value::Table(table)
                .try_into::<Settings>()
                .ok()
                .map(|s| (s, migrated))
        });

        match parsed {
            Some((mut s, migrated)) => {
                let w = normalize(&mut s);
                if migrated {
                    self.save(&s)?;
                }
                Ok((s, w))
            }
            None => {
                log::warn!("settings file unreadable, backing up and using defaults");
                let bad = self.path.with_extension("toml.bad");
                fs::rename(&self.path, &bad)
                    .map_err(|source| StoreError::Io { path: bad, source })?;
                let mut s = Settings::default();
                let mut w = normalize(&mut s);
                w.push(Warning {
                    key: "general".into(),
                    message_id: "warn-settings-reset".into(),
                });
                self.save(&s)?;
                Ok((s, w))
            }
        }
    }

    /// Atomic and durable (`crate::atomic_write`). The agent debounces calls (ARCHITECTURE.md §7).
    pub fn save(&self, s: &Settings) -> Result<(), StoreError> {
        let text = toml::to_string_pretty(s)?;
        crate::atomic_write(&self.path, text.as_bytes()).map_err(|source| StoreError::Io {
            path: self.path.clone(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> SettingsStore {
        let dir =
            std::env::temp_dir().join(format!("macpadify-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        SettingsStore::new(dir.join("settings.toml"))
    }

    #[test]
    fn roundtrip_defaults() {
        let store = temp_store("roundtrip");
        let (first, _) = store.load().unwrap();
        assert!(store.path().exists());
        let (second, w) = store.load().unwrap();
        assert_eq!(first, second);
        assert!(w.is_empty());
    }

    #[test]
    fn partial_file_fills_defaults() {
        let store = temp_store("partial");
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(
            store.path(),
            "version = 1\n[dragging]\nrelease_delay_ms = 0\n",
        )
        .unwrap();
        let (s, _) = store.load().unwrap();
        assert_eq!(s.dragging.release_delay_ms, 0);
        assert_eq!(s.point_click, Settings::default().point_click);
    }

    #[test]
    fn corrupt_file_is_backed_up() {
        let store = temp_store("corrupt");
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(store.path(), "this is = = not toml").unwrap();
        let (s, w) = store.load().unwrap();
        assert_eq!(s, Settings::default());
        assert!(w.iter().any(|w| w.message_id == "warn-settings-reset"));
        assert!(store.path().with_extension("toml.bad").exists());
    }
}
