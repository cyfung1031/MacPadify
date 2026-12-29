//! Load/save `settings.toml`. Only the agent uses this (single-writer rule, ARCHITECTURE.md §2).
//!
//! Content problems never fail startup (ARCHITECTURE.md §7, docs/SETTINGS_SPEC.md §10):
//! - missing file: defaults, written out;
//! - not-UTF-8 or invalid TOML or invalid values: the file is moved to `settings.toml.bad`
//!   (never over an earlier backup), defaults are written, a warning is shown. When either step
//!   fails, nothing is lost and defaults only stand in ([`LoadHealth::Damaged`]);
//! - unreadable (I/O error): the file is left alone, defaults are used, a warning is shown;
//! - newer `version`: the file is left byte-for-byte, defaults are used, saving is refused so
//!   the newer file is never overwritten;
//! - unwritable folder: the settings are used in memory and a warning is shown.
//!
//! Unknown keys survive a rewrite: keys that the schema does not know are copied back into the
//! file on every save. Inside `[[app_rules]]`, unknown keys of a rule (including unknown
//! binding keys) are kept with the rule that has the same process name (case-insensitive,
//! trimmed); when two rules share a name, the first one's extras are used. A rule deleted in the
//! UI takes its extras with it. Arrays are never merged by position.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use toml::{Table, Value};

use crate::migrate::{self, MigrateError};
use crate::paths::{atomic_write, remove_stale_temp_files};
use crate::schema::{Settings, CURRENT_VERSION};
use crate::validate::{normalize, Warning};

#[derive(Debug, thiserror::Error)]
/// Why settings could not be saved.
pub enum StoreError {
    /// Reading or writing `path` failed.
    #[error("io error at {path}: {source}")]
    Io {
        /// The file or folder.
        path: PathBuf,
        /// The I/O error.
        source: io::Error,
    },
    #[error("cannot serialize settings: {0}")]
    /// The settings could not be written as TOML.
    Serialize(#[from] toml::ser::Error),
    #[error("no config directory available")]
    /// No data folder could be found.
    NoConfigDir,
    /// The file was written by a newer MacPadify. It is not overwritten.
    #[error("{path} was written by a newer MacPadify (settings version {found}); not overwritten")]
    NewerVersion {
        /// The settings file.
        path: PathBuf,
        /// Its version.
        found: i64,
    },
}

/// Warning ids shown by the UI (text in `crates/mp-settings/src/vm.rs`).
const WARN_RESET: &str = "warn-settings-reset";
const WARN_UNWRITABLE: &str = "warn-settings-unwritable";
const WARN_UNREADABLE: &str = "warn-settings-unreadable";
const WARN_NEWER: &str = "warn-settings-newer";
const WARN_DAMAGED: &str = "warn-settings-damaged";
const WARN_MOVED: &str = "warn-settings-moved";

/// Numbered backups tried after `settings.toml.bad` (`.bad.1` … `.bad.MAX_BACKUPS`).
const MAX_BACKUPS: u32 = 99;

/// Parts of the file the schema does not model, copied back on every rewrite.
#[derive(Default)]
struct Preserved {
    /// Unknown keys outside arrays, with their nesting.
    keys: Table,
    /// Unknown keys of `[[app_rules]]` entries, by normalized process name.
    rules: Vec<(String, Table)>,
}

/// A migration step over the raw table; see [`crate::migrate::migrate`].
type Migrator = fn(&mut Table) -> Result<bool, MigrateError>;

/// Loads, normalizes and saves `settings.toml`, recovering from damaged files.
pub struct SettingsStore {
    path: PathBuf,
}

/// Whether the user's own settings are in effect. The agent changes nothing outside its process
/// (Windows touchpad settings, autostart) on settings that are only a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoadHealth {
    /// Read from the file, or first-run defaults, or defaults after a corrupt file was moved
    /// aside (`settings.toml` then holds them).
    #[default]
    Good,
    /// A settings file exists but cannot be read; defaults stand in for it.
    Unreadable,
    /// A settings file from a newer MacPadify exists; defaults stand in for it.
    Newer,
    /// The settings file was damaged and could not be replaced: it is still in place, or it was
    /// moved aside and no new one could be written. Defaults stand in for it.
    Damaged,
}

impl LoadHealth {
    /// The settings in memory are the user's (or a fresh start), not a stand-in.
    pub fn intent_known(self) -> bool {
        self == LoadHealth::Good
    }
}

/// The result of [`SettingsStore::load_checked`].
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    /// The settings to run on.
    pub settings: Settings,
    /// Notes for the settings window.
    pub warnings: Vec<Warning>,
    /// Whether `settings` are the user's own.
    pub health: LoadHealth,
}

/// Reads `path` for a tool: migrated and normalized like the agent does, but strictly read-only
/// (nothing is rewritten, moved or cleaned up). Unlike [`SettingsStore::load`], a missing,
/// damaged or newer file is an error, so a tool never runs on defaults by accident.
pub fn read_settings(path: &Path) -> Result<(Settings, Vec<Warning>), String> {
    let fail = |why: String| Err(format!("{}: {why}", path.display()));
    match SettingsStore::new(path.to_owned()).read_disk(migrate::migrate) {
        Disk::Valid { settings, .. } => {
            let mut settings = *settings;
            let warnings = normalize(&mut settings);
            Ok((settings, warnings))
        }
        Disk::Missing => fail("no such file".into()),
        Disk::Unreadable(e) => fail(e.to_string()),
        Disk::Newer(found) => fail(format!(
            "settings version {found} is newer than this build reads ({CURRENT_VERSION})"
        )),
        Disk::Corrupt(reason) => fail(reason),
    }
}

/// What the file on disk currently holds.
enum Disk {
    Missing,
    Unreadable(io::Error),
    Newer(i64),
    /// Bad bytes, bad TOML, bad `version`, or values the schema rejects.
    Corrupt(String),
    Valid {
        /// Parsed and migrated, before clamping and conflict resolution. Boxed: `Settings` is
        /// large and the other variants are small.
        settings: Box<Settings>,
        /// Keys the schema ignored. Copied back on every rewrite.
        unknown: Preserved,
        /// The migration changed the file, so it should be rewritten at the current version.
        migrated: bool,
    },
}

impl SettingsStore {
    /// A store for the file at `path`. Nothing is read until [`SettingsStore::load`].
    pub fn new(path: PathBuf) -> Self {
        SettingsStore { path }
    }

    /// `settings.toml` in the data folder chosen by [`crate::Paths::resolve`] (portable or %APPDATA%).
    pub fn default_location() -> Result<Self, StoreError> {
        let paths = crate::Paths::resolve().ok_or(StoreError::NoConfigDir)?;
        Ok(SettingsStore::new(paths.settings()))
    }

    /// The settings file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the settings, applying the rules in the module docs. Infallible: every content or I/O
    /// problem becomes defaults plus a [`Warning`], so the agent can always start.
    pub fn load(&self) -> (Settings, Vec<Warning>) {
        self.load_with(migrate::migrate)
    }

    /// [`SettingsStore::load`], also saying whether the settings are the user's own.
    pub fn load_checked(&self) -> Loaded {
        self.load_full(migrate::migrate)
    }

    /// `general.language` as the file has it. Only reads, so it is safe while an agent runs and for a
    /// file that [`SettingsStore::load`] would move aside.
    pub fn peek_language(&self) -> Option<String> {
        let table: toml::Table = std::fs::read_to_string(&self.path).ok()?.parse().ok()?;
        Some(table.get("general")?.get("language")?.as_str()?.to_owned())
    }

    /// The user chose to start over: moves the existing file aside (never deletes it) and writes
    /// defaults. This is the only way a newer or unreadable file is replaced.
    pub fn reset(&self) -> Result<Settings, StoreError> {
        if self.path.exists() {
            let kept = self.back_up().map_err(|e| self.io_error(e))?;
            log::warn!(
                "settings reset by the user; the old file is {}",
                kept.display()
            );
        }
        let s = Settings::default();
        self.write(&s, None)?;
        Ok(s)
    }

    /// [`SettingsStore::load`] with an injected migration, so tests can exercise a rewrite.
    fn load_with(&self, migrate: Migrator) -> (Settings, Vec<Warning>) {
        let loaded = self.load_full(migrate);
        (loaded.settings, loaded.warnings)
    }

    fn load_full(&self, migrate: Migrator) -> Loaded {
        // A crash during an earlier save can strand its temp file; clear those out here.
        remove_stale_temp_files(&self.path, SystemTime::now());
        let mut warnings = Vec::new();
        let mut health = LoadHealth::Good;
        let settings = match self.read_disk(migrate) {
            Disk::Missing => {
                let s = Settings::default();
                match self.write(&s, None) {
                    Ok(()) => {}
                    // Not a first run: an earlier file was moved aside and never replaced.
                    Err(e) if self.backup_name(0).exists() => {
                        log::error!("cannot write settings after a reset: {e}");
                        warnings.push(warning(WARN_MOVED));
                        health = LoadHealth::Damaged;
                    }
                    Err(e) => {
                        log::error!("cannot write settings: {e}; using them in memory only");
                        warnings.push(warning(WARN_UNWRITABLE));
                    }
                }
                s
            }
            Disk::Unreadable(e) => {
                log::error!("cannot read {} ({e}); using defaults", self.path.display());
                warnings.push(warning(WARN_UNREADABLE));
                health = LoadHealth::Unreadable;
                Settings::default()
            }
            Disk::Newer(found) => {
                log::warn!(
                    "{} is from a newer version ({found}); using defaults, file left unchanged",
                    self.path.display()
                );
                warnings.push(warning(WARN_NEWER));
                health = LoadHealth::Newer;
                Settings::default()
            }
            Disk::Corrupt(reason) => {
                log::warn!("settings file is damaged ({reason}); backing up and using defaults");
                let s = Settings::default();
                // The file is reset only once both steps worked.
                let note = match self.back_up() {
                    Ok(bad) => {
                        log::warn!("damaged settings moved to {}", bad.display());
                        match self.write(&s, None) {
                            Ok(()) => WARN_RESET,
                            Err(e) => {
                                log::error!("cannot write settings after the reset: {e}");
                                WARN_MOVED
                            }
                        }
                    }
                    Err(e) => {
                        log::error!("cannot back up damaged settings ({e}); keeping the file");
                        WARN_DAMAGED
                    }
                };
                warnings.push(warning(note));
                if note != WARN_RESET {
                    health = LoadHealth::Damaged;
                }
                s
            }
            Disk::Valid {
                settings,
                unknown,
                migrated,
            } => {
                let mut settings = *settings;
                let mut names = key_paths(&unknown.keys);
                for (process, extra) in &unknown.rules {
                    names.extend(
                        key_paths(extra)
                            .into_iter()
                            .map(|k| format!("app_rules[{process}].{k}")),
                    );
                }
                if !names.is_empty() {
                    log::warn!(
                        "settings: ignoring unknown keys (kept on save): {}",
                        names.join(", ")
                    );
                }
                warnings.extend(normalize(&mut settings));
                if migrated {
                    self.write_or_warn(&settings, Some(&unknown), &mut warnings);
                }
                settings
            }
        };
        // Defaults are already normal; the valid branch normalized above.
        Loaded {
            settings,
            warnings,
            health,
        }
    }

    /// Writes `s` to disk, keeping unknown keys from the existing file. Clamps and resolves
    /// conflicts first, so the file never holds out-of-range values. Refuses to overwrite a newer
    /// file, and refuses to overwrite a file it cannot read.
    pub fn save(&self, s: &Settings) -> Result<(), StoreError> {
        let mut s = s.clone();
        normalize(&mut s);
        match self.read_disk(migrate::migrate) {
            Disk::Missing => self.write(&s, None),
            Disk::Valid { unknown, .. } => self.write(&s, Some(&unknown)),
            Disk::Newer(found) => Err(StoreError::NewerVersion {
                path: self.path.clone(),
                found,
            }),
            Disk::Unreadable(source) => Err(self.io_error(source)),
            Disk::Corrupt(reason) => {
                log::warn!("settings file was corrupted while running ({reason}); backing it up");
                self.back_up().map_err(|e| self.io_error(e))?;
                self.write(&s, None)
            }
        }
    }

    /// Reads and classifies the file. Never fails: every outcome is a [`Disk`] variant.
    fn read_disk(&self, migrate: Migrator) -> Disk {
        let bytes = match fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Disk::Missing,
            Err(e) => return Disk::Unreadable(e),
        };
        let text = match decode(&bytes) {
            Ok(t) => t,
            Err(e) => return Disk::Corrupt(format!("not UTF-8: {e}")),
        };
        let mut table: Table = match text.parse() {
            Ok(t) => t,
            Err(e) => {
                // A newer build may write TOML this build cannot parse. Its version line still
                // tells us the file is not ours, so it must not be moved aside as corrupt.
                return match peek_newer_version(text) {
                    Some(found) => Disk::Newer(found),
                    None => Disk::Corrupt(format!("invalid TOML: {e}")),
                };
            }
        };
        let migrated = match migrate(&mut table) {
            Ok(changed) => changed,
            Err(MigrateError::NewerVersion { found }) => return Disk::Newer(found),
            Err(e @ MigrateError::InvalidVersion) => return Disk::Corrupt(e.to_string()),
            // A build error, not a content error: leave the file alone and run on defaults.
            Err(e @ MigrateError::MissingStep { .. }) => {
                return Disk::Unreadable(io::Error::other(e.to_string()))
            }
        };
        let settings: Settings = match crate::disk::from_table(table.clone()) {
            Ok(s) => s,
            Err(e) => return Disk::Corrupt(format!("invalid value: {e}")),
        };
        let typed = match crate::disk::to_table(&settings) {
            Ok(t) => t,
            Err(e) => return Disk::Corrupt(format!("cannot re-serialize: {e}")),
        };
        let unknown = Preserved {
            keys: unknown_keys(&typed, &table),
            rules: rule_extras(&settings, &table),
        };
        Disk::Valid {
            settings: Box::new(settings),
            unknown,
            migrated,
        }
    }

    /// Writes `s`, adding back `unknown` keys that the new table does not already have.
    fn write(&self, s: &Settings, unknown: Option<&Preserved>) -> Result<(), StoreError> {
        let mut table = crate::disk::to_table(s)?;
        if let Some(unknown) = unknown {
            merge_missing(&mut table, &unknown.keys);
            if let Some(Value::Array(rules)) = table.get_mut("app_rules") {
                let extras: HashMap<&str, &Table> = unknown
                    .rules
                    .iter()
                    .map(|(key, extra)| (key.as_str(), extra))
                    .collect();
                for rule in rules {
                    let Value::Table(rule) = rule else { continue };
                    let Some(Value::String(process)) = rule.get("process") else {
                        continue;
                    };
                    if let Some(extra) = extras.get(rule_key(process).as_str()) {
                        merge_missing(rule, extra);
                    }
                }
            }
        }
        let text = toml::to_string_pretty(&table)?;
        // Moving a slider and back leaves the file as it was: no temp file, fsync and rename.
        if fs::read(&self.path).is_ok_and(|now| now == text.as_bytes()) {
            return Ok(());
        }
        atomic_write(&self.path, text.as_bytes()).map_err(|e| self.io_error(e))
    }

    fn write_or_warn(
        &self,
        s: &Settings,
        unknown: Option<&Preserved>,
        warnings: &mut Vec<Warning>,
    ) {
        if let Err(e) = self.write(s, unknown) {
            log::error!("cannot write settings: {e}; using them in memory only");
            warnings.push(warning(WARN_UNWRITABLE));
        }
    }

    /// Moves the current file to the first free `settings.toml.bad[.N]` name, so an earlier
    /// backup is never overwritten. Fails (leaving the file in place) when all names are taken.
    ///
    /// Precondition: the agent is the only writer of the settings folder (ARCHITECTURE.md). The
    /// free-name check and the rename are separate steps, so two concurrent writers could pick
    /// the same name; that case is out of scope rather than guarded.
    fn back_up(&self) -> io::Result<PathBuf> {
        let target = (0..=MAX_BACKUPS)
            .map(|n| self.backup_name(n))
            .find(|candidate| !candidate.exists())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "all settings backup names are taken",
                )
            })?;
        fs::rename(&self.path, &target)?;
        Ok(target)
    }

    /// `settings.toml.bad` for 0, else `settings.toml.bad.<n>`.
    fn backup_name(&self, n: u32) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(".bad");
        if n > 0 {
            name.push(format!(".{n}"));
        }
        name.into()
    }

    fn io_error(&self, source: io::Error) -> StoreError {
        StoreError::Io {
            path: self.path.clone(),
            source,
        }
    }
}

fn warning(message_id: &str) -> Warning {
    Warning {
        key: "general".into(),
        message_id: message_id.into(),
    }
}

/// Strips a UTF-8 byte-order mark (Notepad writes one) and checks the bytes are UTF-8.
fn decode(bytes: &[u8]) -> Result<&str, std::str::Utf8Error> {
    std::str::from_utf8(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes))
}

/// Best-effort version check for text that does not parse as TOML. Scans the top-level lines
/// (those before the first `[table]` header) for `version = N` and returns `N` when it is a
/// positive integer newer than [`CURRENT_VERSION`]. Returns `None` for anything else, so the
/// caller falls back to treating the file as corrupt.
fn peek_newer_version(text: &str) -> Option<i64> {
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break;
        }
        let Some(rest) = line.strip_prefix("version") else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let digits: &str = value.trim_start();
        let end = digits
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(digits.len());
        let (num, tail) = digits.split_at(end);
        let tail = tail.trim_start();
        if !tail.is_empty() && !tail.starts_with('#') {
            return None;
        }
        return match num.parse::<i64>() {
            Ok(n) if n > i64::from(CURRENT_VERSION) => Some(n),
            _ => None,
        };
    }
    None
}

/// The part of `raw` that `known` does not contain, with the same nesting. Tables are compared
/// recursively; arrays and scalars are compared as a whole.
fn unknown_keys(known: &Table, raw: &Table) -> Table {
    let mut out = Table::new();
    for (key, raw_value) in raw {
        match (known.get(key), raw_value) {
            (None, _) => {
                out.insert(key.clone(), raw_value.clone());
            }
            (Some(Value::Table(k)), Value::Table(r)) => {
                let sub = unknown_keys(k, r);
                if !sub.is_empty() {
                    out.insert(key.clone(), Value::Table(sub));
                }
            }
            _ => {}
        }
    }
    out
}

/// Identity of an app rule across a rewrite: its process name, trimmed and lower-cased.
fn rule_key(process: &str) -> String {
    process.trim().to_lowercase()
}

/// Unknown keys of each raw `[[app_rules]]` entry (binding keys outside `BINDING_KEYS` count as
/// unknown: `normalize` drops them in memory), keyed by [`rule_key`]. First rule per key wins.
fn rule_extras(settings: &Settings, raw: &Table) -> Vec<(String, Table)> {
    let Some(Value::Array(raw_rules)) = raw.get("app_rules") else {
        return Vec::new();
    };
    // `out` keeps the file's order; `seen` makes the first-rule-wins check a hash lookup.
    let mut out: Vec<(String, Table)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (raw_rule, rule) in raw_rules.iter().zip(&settings.app_rules) {
        let Value::Table(raw_rule) = raw_rule else {
            continue;
        };
        let mut known = rule.clone();
        known
            .bindings
            .retain(|k, _| crate::schema::BINDING_KEYS.contains(&k.as_str()));
        let Ok(known) = Table::try_from(&known) else {
            continue;
        };
        let extra = unknown_keys(&known, raw_rule);
        let key = rule_key(&rule.process);
        if !extra.is_empty() && !key.is_empty() && !seen.contains(&key) {
            seen.insert(key.clone());
            out.push((key, extra));
        }
    }
    out
}

/// Inserts every key of `extra` that `table` lacks, recursing into shared tables.
fn merge_missing(table: &mut Table, extra: &Table) {
    for (key, value) in extra {
        if !table.contains_key(key) {
            table.insert(key.clone(), value.clone());
        } else if let (Some(Value::Table(t)), Value::Table(e)) = (table.get_mut(key), value) {
            merge_missing(t, e);
        }
    }
}

/// Dotted paths of every leaf in `t`, for logs.
fn key_paths(t: &Table) -> Vec<String> {
    fn walk(t: &Table, prefix: &str, out: &mut Vec<String>) {
        for (k, v) in t {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            match v {
                Value::Table(sub) => walk(sub, &path, out),
                _ => out.push(path),
            }
        }
    }
    let mut out = Vec::new();
    walk(t, "", &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Action, KeyChord, MouseButton, MouseClickKind, SystemAction};
    use crate::schema::{AppRule, DeviceOverrides, DragStyle, Engine, FingerChoice, PageSwipe};
    use mp_core::DeviceKey;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    /// A fresh directory for one test. The file is `settings.toml` inside it; the directory
    /// itself is not created, so tests can exercise missing-directory creation.
    fn fixture(name: &str) -> (PathBuf, SettingsStore) {
        let dir = std::env::temp_dir().join(format!(
            "macpadify-store-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = SettingsStore::new(dir.join("settings.toml"));
        (dir, store)
    }

    fn write_raw(store: &SettingsStore, text: &str) {
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(store.path(), text).unwrap();
    }

    fn has(warnings: &[Warning], id: &str) -> bool {
        warnings.iter().any(|w| w.message_id == id)
    }

    fn bad_path(store: &SettingsStore) -> PathBuf {
        store.path().with_file_name("settings.toml.bad")
    }

    fn cleanup(dir: PathBuf) {
        let _ = fs::remove_dir_all(dir);
    }

    // ───────────── load: missing, partial, valid ─────────────

    #[test]
    fn roundtrip_defaults() {
        let (dir, store) = fixture("roundtrip");
        let (first, w) = store.load();
        assert!(w.is_empty());
        assert!(store.path().exists());
        let (second, w) = store.load();
        assert_eq!(first, second);
        assert!(w.is_empty());
        cleanup(dir);
    }

    /// MP-10: a newer or unreadable file is not a first run, and nothing touches it until the
    /// user resets, which keeps the old bytes.
    #[test]
    fn load_health_separates_first_run_from_unknown_intent() {
        let (dir, store) = fixture("health");
        assert_eq!(store.load_checked().health, LoadHealth::Good, "first run");

        let newer = "version = 99\n[general]\nenabled = false\n";
        write_raw(&store, newer);
        let loaded = store.load_checked();
        assert_eq!(loaded.health, LoadHealth::Newer);
        assert!(!loaded.health.intent_known());
        assert_eq!(fs::read_to_string(store.path()).unwrap(), newer);

        store.reset().unwrap();
        assert_eq!(fs::read_to_string(bad_path(&store)).unwrap(), newer);
        assert_eq!(store.load_checked().health, LoadHealth::Good);

        // A directory in the file's place is a portable read error.
        fs::remove_file(store.path()).unwrap();
        fs::create_dir(store.path()).unwrap();
        assert_eq!(store.load_checked().health, LoadHealth::Unreadable);
        cleanup(dir);
    }

    /// MP-24: the tool reader normalizes like the agent and never writes.
    #[test]
    fn read_settings_normalizes_and_leaves_the_file_alone() {
        let (dir, store) = fixture("readonly");
        assert!(read_settings(store.path()).is_err(), "missing is an error");
        assert!(!store.path().exists());

        let text =
            "[dragging]\nstyle = \"three_finger\"\n[gestures]\nmission_control = \"three\"\n";
        write_raw(&store, text);
        let (s, w) = read_settings(store.path()).unwrap();
        assert_eq!(s.gestures.mission_control, FingerChoice::Four);
        assert_eq!(w.len(), 1);
        assert_eq!(fs::read_to_string(store.path()).unwrap(), text);

        write_raw(&store, "version = 99\n");
        assert!(read_settings(store.path()).unwrap_err().contains("99"));
        write_raw(&store, "broken = [");
        assert!(read_settings(store.path()).is_err());
        assert!(!bad_path(&store).exists(), "nothing is moved aside");
        cleanup(dir);
    }

    #[test]
    fn saving_unchanged_settings_does_not_rewrite_the_file() {
        let (dir, store) = fixture("unchanged");
        let (s, _) = store.load();
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(store.path())
            .unwrap()
            .set_modified(old)
            .unwrap();
        store.save(&s).unwrap();
        assert_eq!(fs::metadata(store.path()).unwrap().modified().unwrap(), old);
        cleanup(dir);
    }

    #[test]
    fn missing_file_is_created_with_defaults_and_creates_the_folder() {
        let (dir, store) = fixture("missing");
        assert!(!dir.exists());
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        assert!(w.is_empty());
        let on_disk = crate::disk::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(on_disk, Settings::default());
        cleanup(dir);
    }

    #[test]
    fn partial_file_fills_defaults() {
        let (dir, store) = fixture("partial");
        write_raw(&store, "version = 1\n[dragging]\nrelease_delay_ms = 0\n");
        let (s, w) = store.load();
        assert_eq!(s.dragging.release_delay_ms, 0);
        assert_eq!(s.point_click, Settings::default().point_click);
        assert!(w.is_empty());
        cleanup(dir);
    }

    #[test]
    fn empty_file_is_a_valid_all_defaults_file() {
        let (dir, store) = fixture("empty");
        write_raw(&store, "");
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        assert!(w.is_empty());
        assert!(!bad_path(&store).exists());
        cleanup(dir);
    }

    #[test]
    fn file_without_version_loads_and_is_not_rewritten() {
        let (dir, store) = fixture("noversion");
        let raw = "[general]\nenabled = false\n";
        write_raw(&store, raw);
        let (s, w) = store.load();
        assert!(!s.general.enabled);
        assert!(w.is_empty());
        assert_eq!(
            fs::read_to_string(store.path()).unwrap(),
            raw,
            "a current-version file is left byte-for-byte"
        );
        cleanup(dir);
    }

    #[test]
    fn utf8_byte_order_mark_is_accepted() {
        let (dir, store) = fixture("bom");
        fs::create_dir_all(&dir).unwrap();
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"[general]\nenabled = false\n");
        fs::write(store.path(), bytes).unwrap();
        let (s, w) = store.load();
        assert!(!s.general.enabled);
        assert!(w.is_empty());
        cleanup(dir);
    }

    #[test]
    fn out_of_range_values_on_disk_are_clamped_in_memory_only() {
        let (dir, store) = fixture("clampload");
        let raw = "[point_click]\ntracking_speed = 7.0\n";
        write_raw(&store, raw);
        let (s, _) = store.load();
        assert_eq!(s.point_click.tracking_speed, 1.0);
        assert_eq!(
            fs::read_to_string(store.path()).unwrap(),
            raw,
            "clamping alone does not rewrite the file"
        );
        cleanup(dir);
    }

    #[test]
    fn finger_settle_zero_on_disk_loads_as_the_minimum_and_keeps_other_keys_on_save() {
        // A file written before the lower bound existed: 0 is clamped in memory, and the next
        // save writes the clamped value while keeping every other known and unknown key.
        let (dir, store) = fixture("settlemin");
        write_raw(
            &store,
            "version = 1\nfuture_top = 1\n[general]\nenabled = false\n[point_click]\ntracking_speed = 0.25\n[advanced]\nfinger_settle_ms = 0\n",
        );
        let (s, w) = store.load();
        assert_eq!(s.advanced.finger_settle_ms, 20);
        assert!(!s.general.enabled);
        assert!(w.is_empty(), "{w:?}");
        store.save(&s).unwrap();
        let (back, w) = store.load();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(back.advanced.finger_settle_ms, 20);
        assert!(!back.general.enabled);
        assert_eq!(back.point_click.tracking_speed, 0.25);
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("future_top = 1"), "{text}");
        assert!(text.contains("finger_settle_ms = 20"), "{text}");
        cleanup(dir);
    }

    #[test]
    fn conflicts_on_disk_are_resolved_and_reported() {
        let (dir, store) = fixture("conflict");
        // Drag off, so rule 1 (three-finger drag) does not run first and hide rule 2.
        write_raw(&store, "[dragging]\nstyle = \"off\"\n[gestures]\nswipe_between_desktops = \"three\"\nswipe_between_pages = \"three\"\n");
        let (s, w) = store.load();
        assert_eq!(s.gestures.swipe_between_pages, PageSwipe::TwoFingerScroll);
        assert!(has(&w, "warn-pages-conflict-desktops"));
        cleanup(dir);
    }

    // ───────────── load: corrupt content ─────────────

    #[test]
    fn corrupt_file_is_backed_up_and_defaults_are_written() {
        let (dir, store) = fixture("corrupt");
        write_raw(&store, "this is = = not toml");
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        assert!(has(&w, WARN_RESET));
        assert_eq!(
            fs::read_to_string(bad_path(&store)).unwrap(),
            "this is = = not toml"
        );
        let on_disk = crate::disk::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(
            on_disk,
            Settings::default(),
            "defaults replace the corrupt file"
        );
        cleanup(dir);
    }

    #[test]
    fn second_corrupt_file_does_not_overwrite_the_first_backup() {
        let (dir, store) = fixture("corrupt2");
        write_raw(&store, "first = = bad");
        store.load();
        write_raw(&store, "second = = bad");
        let (_, w) = store.load();
        assert!(has(&w, WARN_RESET));
        assert_eq!(
            fs::read_to_string(bad_path(&store)).unwrap(),
            "first = = bad"
        );
        assert_eq!(
            fs::read_to_string(store.path().with_file_name("settings.toml.bad.1")).unwrap(),
            "second = = bad"
        );
        cleanup(dir);
    }

    #[test]
    fn non_utf8_file_is_treated_as_corrupt() {
        let (dir, store) = fixture("latin1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(store.path(), [0x5b, 0x67, 0xff, 0xfe, 0x5d]).unwrap();
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        assert!(has(&w, WARN_RESET));
        cleanup(dir);
    }

    #[test]
    fn schema_type_error_is_treated_as_corrupt() {
        let (dir, store) = fixture("typeerr");
        write_raw(&store, "[point_click]\ntap_to_click = \"yes\"\n");
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        assert!(has(&w, WARN_RESET));
        cleanup(dir);
    }

    #[test]
    fn unknown_enum_value_is_treated_as_corrupt() {
        let (dir, store) = fixture("badenum");
        write_raw(&store, "[scroll_zoom]\nmomentum = \"medium\"\n");
        let (_, w) = store.load();
        assert!(has(&w, WARN_RESET));
        cleanup(dir);
    }

    #[test]
    fn invalid_version_type_is_treated_as_corrupt() {
        for text in ["version = \"1\"\n", "version = 0\n", "version = 1.5\n"] {
            let (dir, store) = fixture("badver");
            write_raw(&store, text);
            let (s, w) = store.load();
            assert_eq!(s, Settings::default(), "{text:?}");
            assert!(has(&w, WARN_RESET), "{text:?}");
            cleanup(dir);
        }
    }

    #[test]
    fn corrupt_file_that_cannot_be_backed_up_is_kept_and_not_overwritten() {
        // Every backup name is occupied by a directory, so the rename must fail.
        let (dir, store) = fixture("corruptkeep");
        write_raw(&store, "broken = = ");
        fs::create_dir_all(dir.join("settings.toml.bad")).unwrap();
        for n in 1..100 {
            fs::create_dir_all(dir.join(format!("settings.toml.bad.{n}"))).unwrap();
        }
        let loaded = store.load_checked();
        assert_eq!(loaded.settings, Settings::default());
        assert_eq!(loaded.health, LoadHealth::Damaged);
        assert!(!has(&loaded.warnings, WARN_RESET), "nothing was reset");
        assert_eq!(
            fs::read_to_string(store.path()).unwrap(),
            "broken = = ",
            "nothing may be lost"
        );
        cleanup(dir);
    }

    #[test]
    fn last_free_backup_slot_is_checked_and_earlier_backups_survive() {
        // Every name up to .bad.99 holds an earlier backup file; none may be overwritten.
        let (dir, store) = fixture("corruptlast");
        write_raw(&store, "fresh = = bad");
        fs::write(bad_path(&store), "backup 0").unwrap();
        for n in 1..=MAX_BACKUPS {
            fs::write(
                store
                    .path()
                    .with_file_name(format!("settings.toml.bad.{n}")),
                format!("backup {n}"),
            )
            .unwrap();
        }
        // MP-10: the file was not reset, so nobody is told that it was, and the defaults count
        // as a stand-in.
        for _ in 0..2 {
            let loaded = store.load_checked();
            assert_eq!(loaded.settings, Settings::default());
            assert_eq!(loaded.health, LoadHealth::Damaged);
            assert!(!loaded.health.intent_known());
            assert!(has(&loaded.warnings, WARN_DAMAGED) && !has(&loaded.warnings, WARN_RESET));
        }
        for n in 1..=MAX_BACKUPS {
            assert_eq!(
                fs::read_to_string(store.backup_name(n)).unwrap(),
                format!("backup {n}")
            );
        }
        assert!(store.reset().is_err(), "starting over needs a backup too");
        assert_eq!(
            fs::read_to_string(store.path().with_file_name("settings.toml.bad.99")).unwrap(),
            "backup 99",
            "the last numbered backup must not be overwritten"
        );
        assert_eq!(
            fs::read_to_string(store.path()).unwrap(),
            "fresh = = bad",
            "with no free name the corrupt file stays where it is"
        );

        // The user frees one name: the next try backs up, resets and says so.
        fs::remove_file(store.backup_name(7)).unwrap();
        let loaded = store.load_checked();
        assert_eq!(loaded.health, LoadHealth::Good);
        assert!(has(&loaded.warnings, WARN_RESET));
        assert_eq!(
            fs::read_to_string(store.backup_name(7)).unwrap(),
            "fresh = = bad"
        );
        assert!(store.load_checked().warnings.is_empty());
        cleanup(dir);
    }

    /// MP-10: the damaged file is moved aside, but no new one can be written. That is neither a
    /// reset nor, on the next start, a first run.
    #[test]
    fn a_reset_that_could_not_be_written_is_not_a_first_run() {
        let (dir, _) = fixture("movedonly");
        // Room for `.bad` within the 255 characters of a file name, but not for a temp file's
        // suffix: the backup works and every write fails, on every platform and for every user.
        let store = SettingsStore::new(dir.join("s".repeat(248)));
        write_raw(&store, "broken = = ");
        for start in 0..2 {
            let loaded = store.load_checked();
            assert_eq!(loaded.health, LoadHealth::Damaged, "start {start}");
            assert!(has(&loaded.warnings, WARN_MOVED), "{:?}", loaded.warnings);
            assert_eq!(loaded.warnings.len(), 1);
        }
        assert_eq!(
            fs::read_to_string(store.backup_name(0)).unwrap(),
            "broken = = "
        );
        // Without a backup it is a first run in a folder that cannot be written.
        fs::remove_file(store.backup_name(0)).unwrap();
        let loaded = store.load_checked();
        assert_eq!(loaded.health, LoadHealth::Good);
        assert!(has(&loaded.warnings, WARN_UNWRITABLE));
        cleanup(dir);
    }

    #[test]
    fn legacy_left_and_right_drag_button_spellings_still_load() {
        let (dir, store) = fixture("legacybutton");
        for (text, want) in [
            ("primary", MouseButton::Left),
            ("left", MouseButton::Left),
            ("secondary", MouseButton::Right),
            ("right", MouseButton::Right),
            ("middle", MouseButton::Middle),
        ] {
            write_raw(&store, &format!("[dragging]\nbutton = \"{text}\"\n"));
            let (s, w) = store.load();
            assert_eq!(s.dragging.button, want, "{text}");
            assert!(w.is_empty(), "{text}: {w:?}");
        }
        cleanup(dir);
    }

    // ───────────── load: newer / unreadable / unwritable ─────────────

    #[test]
    fn newer_version_runs_on_defaults_and_leaves_the_file_untouched() {
        let (dir, store) = fixture("newer");
        let raw = "version = 99\n[general]\nenabled = false\nfuture_setting = \"x\"\n";
        write_raw(&store, raw);
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        assert!(has(&w, WARN_NEWER));
        assert!(!has(&w, WARN_RESET));
        assert_eq!(fs::read_to_string(store.path()).unwrap(), raw);
        assert!(
            !bad_path(&store).exists(),
            "a newer file is not a corrupt file"
        );
        cleanup(dir);
    }

    #[test]
    fn newer_file_this_build_cannot_parse_is_left_in_place_not_backed_up() {
        // The TOML is broken for this build, but the version line says the file is newer.
        let (dir, store) = fixture("newerbroken");
        let raw = "version = 99\n[general\nenabled = = \n";
        write_raw(&store, raw);
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        assert!(has(&w, WARN_NEWER));
        assert!(!has(&w, WARN_RESET));
        assert_eq!(fs::read_to_string(store.path()).unwrap(), raw);
        assert!(
            !bad_path(&store).exists(),
            "a newer file is never moved aside"
        );
        assert!(matches!(
            store.save(&s),
            Err(StoreError::NewerVersion { found: 99, .. })
        ));
        assert_eq!(fs::read_to_string(store.path()).unwrap(), raw);
        cleanup(dir);
    }

    #[test]
    fn version_peek_only_reports_newer_positive_integers() {
        let cases = [
            ("version = 2\n[general\n", Some(2)),
            ("version=99 # later build\n[x", Some(99)),
            ("  version = 3  \n= = bad", Some(3)),
            ("version = 1\n[x\n", None),
            ("version = 0\n", None),
            ("version = -4\n", None),
            ("version = \"9\"\n", None),
            ("version = 9.5\n", None),
            ("version = 9x\n", None),
            ("[general]\nversion = 9\n", None),
            ("versions = 9\n", None),
            ("name = 1\n", None),
            ("", None),
        ];
        for (text, want) in cases {
            assert_eq!(peek_newer_version(text), want, "{text:?}");
        }
    }

    #[test]
    fn step_missing_for_a_bump_fails_loudly_and_leaves_the_file_alone() {
        // Pretend the schema bumped to 2 without a step: the store must not stamp or rewrite.
        fn no_step(t: &mut Table) -> Result<bool, MigrateError> {
            crate::migrate::migrate_with(t, &[], 2)
        }
        let (dir, store) = fixture("nostep");
        let raw = "version = 1\n[dragging]\nrelease_ms = 3\n";
        write_raw(&store, raw);
        let (s, w) = store.load_with(no_step);
        assert_eq!(s, Settings::default());
        assert!(has(&w, WARN_UNREADABLE));
        assert_eq!(fs::read_to_string(store.path()).unwrap(), raw);
        assert!(!bad_path(&store).exists());
        cleanup(dir);
    }

    #[test]
    fn save_refuses_to_overwrite_a_newer_file() {
        let (dir, store) = fixture("newersave");
        let raw = "version = 99\n[general]\nenabled = false\n";
        write_raw(&store, raw);
        let (s, _) = store.load();
        let mut changed = s.clone();
        changed.general.enabled = true;
        match store.save(&changed) {
            Err(StoreError::NewerVersion { found, .. }) => assert_eq!(found, 99),
            other => panic!("expected NewerVersion, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(store.path()).unwrap(), raw);
        cleanup(dir);
    }

    #[test]
    fn unreadable_path_runs_on_defaults_and_save_does_not_clobber_it() {
        // A directory at the settings path is "unreadable as a file" on every platform.
        let (dir, store) = fixture("unreadable");
        fs::create_dir_all(store.path()).unwrap();
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        assert!(has(&w, WARN_UNREADABLE));
        assert!(
            store.path().is_dir(),
            "the unreadable entry is left in place"
        );
        assert!(matches!(store.save(&s), Err(StoreError::Io { .. })));
        assert!(store.path().is_dir());
        cleanup(dir);
    }

    #[test]
    fn parent_that_is_a_file_runs_on_defaults_without_failing() {
        // The folder cannot exist, so the file cannot be read or written.
        let (dir, _) = fixture("parentfile");
        fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("not-a-dir");
        fs::write(&blocker, b"x").unwrap();
        let store = SettingsStore::new(blocker.join("settings.toml"));
        let (s, w) = store.load();
        assert_eq!(s, Settings::default());
        // Unix reports "not a directory" (unreadable). Windows reports "not found", which
        // load treats as a missing file, so the write fails and the warning is unwritable.
        let expected = if cfg!(windows) {
            WARN_UNWRITABLE
        } else {
            WARN_UNREADABLE
        };
        assert!(has(&w, expected), "{w:?}");
        assert!(matches!(store.save(&s), Err(StoreError::Io { .. })));
        cleanup(dir);
    }

    #[test]
    fn failed_write_becomes_an_unwritable_warning_not_an_error() {
        // A directory at the settings path makes the final rename fail on every platform.
        let (dir, store) = fixture("writefail");
        fs::create_dir_all(store.path()).unwrap();
        let mut w = Vec::new();
        store.write_or_warn(&Settings::default(), None, &mut w);
        assert!(has(&w, WARN_UNWRITABLE));
        assert!(store.path().is_dir());
        cleanup(dir);
    }

    // ───────────── save ─────────────

    #[test]
    fn save_then_load_returns_the_same_settings() {
        let (dir, store) = fixture("savecycle");
        let mut s = Settings::default();
        s.point_click.tracking_speed = 0.8;
        s.scroll_zoom.momentum = crate::schema::Momentum::Long;
        s.general.pause_hotkey = Some(KeyChord::new("Ctrl+Shift+P"));
        store.save(&s).unwrap();
        let (back, w) = store.load();
        assert_eq!(back, s);
        assert!(w.is_empty());
        cleanup(dir);
    }

    #[test]
    fn save_creates_missing_folder_and_leaves_no_temp_files() {
        let (dir, store) = fixture("savefolder");
        store.save(&Settings::default()).unwrap();
        store.save(&Settings::default()).unwrap();
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["settings.toml".to_string()]);
        cleanup(dir);
    }

    #[test]
    fn save_clamps_and_resolves_before_writing() {
        let (dir, store) = fixture("savenormal");
        let mut s = Settings::default();
        s.point_click.tracking_speed = 9.0;
        s.dragging.release_delay_ms = 99_999;
        s.gestures.swipe_between_desktops = FingerChoice::Three;
        s.gestures.swipe_between_pages = PageSwipe::Three;
        store.save(&s).unwrap();
        let (back, _) = store.load();
        assert_eq!(back.point_click.tracking_speed, 1.0);
        assert_eq!(back.dragging.release_delay_ms, 2000);
        assert_eq!(
            back.gestures.swipe_between_pages,
            PageSwipe::TwoFingerScroll
        );
        cleanup(dir);
    }

    #[test]
    fn save_over_corrupt_file_backs_it_up_first() {
        let (dir, store) = fixture("savecorrupt");
        write_raw(&store, "garbage = = ");
        let mut s = Settings::default();
        s.general.enabled = false;
        store.save(&s).unwrap();
        assert_eq!(
            fs::read_to_string(bad_path(&store)).unwrap(),
            "garbage = = "
        );
        assert!(!store.load().0.general.enabled);
        cleanup(dir);
    }

    #[test]
    fn save_always_writes_the_current_version() {
        // `version` is public and arrives from IPC JSON, so the in-memory value is not trusted: a
        // higher one would make the next load refuse saves, a zero one would back the file up.
        let (dir, store) = fixture("version-stamp");
        for in_memory in [0, 2, 7] {
            let s = Settings {
                version: in_memory,
                ..Settings::default()
            };
            store.save(&s).unwrap();
            let raw: Table = fs::read_to_string(store.path()).unwrap().parse().unwrap();
            assert_eq!(
                raw["version"].as_integer(),
                Some(i64::from(CURRENT_VERSION)),
                "in-memory version {in_memory}"
            );
            // Saving over an existing file takes the same path.
            assert!(store.load().1.is_empty(), "in-memory version {in_memory}");
        }
        cleanup(dir);
    }

    #[test]
    fn load_sweeps_stale_temp_files_of_other_processes() {
        // A crashed save strands `settings.toml.<pid>.<n>.tmp`. Load must clear it once it is old
        // enough. Removing the sweep call in `load_with` makes this test fail.
        let (dir, store) = fixture("sweep");
        write_raw(&store, &format!("version = {CURRENT_VERSION}\n"));
        let stale = store.path().with_file_name(format!(
            "settings.toml.{}.0.tmp",
            std::process::id().wrapping_add(1)
        ));
        fs::write(&stale, "partial write").unwrap();
        let an_hour_ago = SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(an_hour_ago)
            .unwrap();
        store.load();
        assert!(
            !stale.exists(),
            "stale temp file survived load: {}",
            stale.display()
        );
        cleanup(dir);
    }

    #[test]
    fn save_writes_the_spec_spelling_for_drag_button() {
        let (dir, store) = fixture("dragspell");
        let mut s = Settings::default();
        s.dragging.button = MouseButton::Right;
        store.save(&s).unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("button = \"secondary\""), "{text}");
        assert_eq!(store.load().0.dragging.button, MouseButton::Right);
        cleanup(dir);
    }

    #[test]
    fn pause_hotkey_none_survives_a_save() {
        let (dir, store) = fixture("hotkeynone");
        let mut s = Settings::default();
        s.general.pause_hotkey = None;
        store.save(&s).unwrap();
        assert!(fs::read_to_string(store.path())
            .unwrap()
            .contains("pause_hotkey = \"none\""));
        assert_eq!(store.load().0.general.pause_hotkey, None);
        cleanup(dir);
    }

    #[test]
    fn pause_hotkey_absent_from_file_keeps_the_default_chord() {
        let (dir, store) = fixture("hotkeyabsent");
        write_raw(&store, "[general]\nenabled = true\n");
        assert_eq!(
            store.load().0.general.pause_hotkey,
            Some(KeyChord::new("Ctrl+Alt+Shift+T"))
        );
        cleanup(dir);
    }

    #[test]
    fn devices_and_app_rules_roundtrip() {
        let (dir, store) = fixture("devrules");
        let mut s = Settings::default();
        let key = DeviceKey::new(0x046d, 0xc52b, "\\\\?\\HID#VID_046D");
        s.devices.insert(
            key.clone(),
            DeviceOverrides {
                name: Some("Mouse pad".into()),
                enabled: false,
                tracking_speed: Some(0.9),
                dragging_cursor_speed: None,
                dragging_cursor_acceleration: Some(0.25),
                three_finger_drag: false,
            },
        );
        let mut rule = AppRule {
            process: "photoshop.exe".into(),
            disable_all: false,
            ..AppRule::default()
        };
        rule.bindings.insert(
            "look_up".into(),
            Action::Keys {
                chord: KeyChord::new("Ctrl+Shift+Esc"),
            },
        );
        rule.bindings.insert(
            "launchpad".into(),
            Action::Launch {
                path: "C:\\x.exe".into(),
                args: vec!["-a".into()],
            },
        );
        s.app_rules.push(rule);
        s.bindings.tap_three = Action::Mouse {
            button: MouseButton::X1,
            kind: MouseClickKind::DoubleClick,
        };
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        s.dragging.style = DragStyle::DoubleTapLock;
        store.save(&s).unwrap();
        let (back, _) = store.load();
        assert_eq!(back.devices.get(&key), s.devices.get(&key));
        assert_eq!(back.app_rules, s.app_rules);
        assert_eq!(back.bindings.tap_three, s.bindings.tap_three);
        assert_eq!(back, s);
        cleanup(dir);
    }

    #[test]
    fn every_system_action_survives_a_save() {
        let (dir, store) = fixture("sysactions");
        let mut s = Settings::default();
        s.bindings.tap_four = Action::None;
        for (i, action) in SystemAction::ALL.iter().enumerate() {
            let slot = match i % 3 {
                0 => &mut s.bindings.swipe_up_four,
                1 => &mut s.bindings.swipe_down_four,
                _ => &mut s.bindings.swipe_left_four,
            };
            *slot = Action::system(*action);
        }
        store.save(&s).unwrap();
        assert_eq!(store.load().0, s);
        cleanup(dir);
    }

    // ───────────── migration and unknown keys ─────────────

    /// Test migration: pretend the schema is at version 2 and rename `dragging.release_ms`.
    fn migrate_v1_to_v2(t: &mut Table) -> Result<bool, MigrateError> {
        fn step(t: &mut Table) {
            if let Some(Value::Table(d)) = t.get_mut("dragging") {
                if let Some(v) = d.remove("release_ms") {
                    d.insert("release_delay_ms".into(), v);
                }
            }
        }
        crate::migrate::migrate_with(t, &[step], 2)
    }

    #[test]
    fn unknown_app_rule_keys_survive_an_unrelated_edit() {
        // Review CFG-02: a known rule with an unknown nested key and an unknown binding key.
        let (dir, store) = fixture("rulekeep");
        write_raw(
            &store,
            "[[app_rules]]\nprocess = \"Photoshop.exe\"\ndisable_all = false\n\
             future_flag = 7\n[app_rules.bindings]\nfuture_gesture = { type = \"none\" }\n\
             [[app_rules]]\nprocess = \"other.exe\"\ndisable_all = true\n",
        );
        let (mut s, _) = store.load();
        assert_eq!(s.app_rules.len(), 2);
        assert!(
            s.app_rules[0].bindings.is_empty(),
            "unknown binding not in memory"
        );
        s.general.enabled = false;
        // Reordered and renamed with different case: identity is the process name.
        s.app_rules.swap(0, 1);
        s.app_rules[1].process = "photoshop.EXE".into();
        store.save(&s).unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        let raw: Table = text.parse().unwrap();
        let Some(Value::Array(rules)) = raw.get("app_rules") else {
            panic!("{text}");
        };
        let ps = rules[1].as_table().unwrap();
        assert_eq!(ps["future_flag"].as_integer(), Some(7), "{text}");
        assert!(ps["bindings"]
            .as_table()
            .unwrap()
            .contains_key("future_gesture"));
        let other = rules[0].as_table().unwrap();
        assert!(
            !other.contains_key("future_flag"),
            "extras stay with their rule"
        );
        // A deleted rule takes its extras with it.
        s.app_rules.truncate(1);
        store.save(&s).unwrap();
        assert!(!fs::read_to_string(store.path()).unwrap().contains("future"));
        cleanup(dir);
    }

    #[test]
    fn many_app_rules_each_keep_their_own_extras_in_order() {
        // Extras are matched to rules by process name. With many rules each one must still get
        // its own extras back, in the file's order (the match is a lookup, not a scan).
        const RULES: usize = 2000;
        let (dir, store) = fixture("manyrules");
        let mut raw = String::new();
        for i in 0..RULES {
            raw += &format!("[[app_rules]]\nprocess = \"app{i}.exe\"\nextra_{i} = {i}\n");
        }
        write_raw(&store, &raw);
        let (mut s, _) = store.load();
        assert_eq!(s.app_rules.len(), RULES);
        s.general.enabled = false;
        store.save(&s).unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        let back: Table = text.parse().unwrap();
        let Some(Value::Array(rules)) = back.get("app_rules") else {
            panic!("app_rules missing");
        };
        assert_eq!(rules.len(), RULES);
        for (i, rule) in rules.iter().enumerate() {
            let rule = rule.as_table().unwrap();
            assert_eq!(
                rule["process"].as_str(),
                Some(format!("app{i}.exe").as_str())
            );
            assert_eq!(rule[&format!("extra_{i}")].as_integer(), Some(i as i64));
        }
        cleanup(dir);
    }

    #[test]
    fn migration_rewrite_stamps_the_current_version_and_drops_the_old_key() {
        let (dir, store) = fixture("migrate");
        write_raw(&store, "version = 1\n[dragging]\nrelease_ms = 123\n");
        let (s, w) = store.load_with(migrate_v1_to_v2);
        assert_eq!(s.dragging.release_delay_ms, 123);
        assert!(w.is_empty());
        // The rewrite carries the version this build writes, not the fixture's step target.
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(
            text.contains(&format!("version = {CURRENT_VERSION}")),
            "{text}"
        );
        assert!(
            !text.contains("release_ms"),
            "the migrated-away key is not resurrected: {text}"
        );
        cleanup(dir);
    }

    #[test]
    fn migration_is_not_repeated_after_the_rewrite() {
        let (dir, store) = fixture("migrateonce");
        write_raw(&store, "version = 1\n[dragging]\nrelease_ms = 5\n");
        store.load_with(migrate_v1_to_v2);
        let first = fs::read_to_string(store.path()).unwrap();
        store.load_with(migrate_v1_to_v2);
        assert_eq!(fs::read_to_string(store.path()).unwrap(), first);
        cleanup(dir);
    }

    #[test]
    fn unknown_keys_are_ignored_on_load_and_kept_on_save() {
        let (dir, store) = fixture("unknownkeep");
        write_raw(
            &store,
            "version = 1\nfuture_top = 1\n[general]\nenabled = false\nfuture_flag = true\n[bindings.look_up]\ntype = \"none\"\nextra = \"x\"\n[future_section]\nvalue = 3\n",
        );
        let (mut s, w) = store.load();
        assert!(!s.general.enabled);
        assert!(w.is_empty());
        s.general.enabled = true;
        store.save(&s).unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("future_top = 1"), "{text}");
        assert!(text.contains("future_flag = true"), "{text}");
        assert!(text.contains("extra = \"x\""), "{text}");
        assert!(text.contains("[future_section]"), "{text}");
        assert!(text.contains("enabled = true"), "{text}");
        cleanup(dir);
    }

    #[test]
    fn unknown_keys_are_not_duplicated_on_repeated_saves() {
        let (dir, store) = fixture("unknownonce");
        write_raw(&store, "[future]\nkeep = 1\n");
        let (s, _) = store.load();
        store.save(&s).unwrap();
        store.save(&s).unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        assert_eq!(text.matches("keep = 1").count(), 1, "{text}");
        cleanup(dir);
    }

    #[test]
    fn schema_value_overrides_a_stale_copy_of_a_known_key() {
        let (dir, store) = fixture("known");
        write_raw(&store, "[general]\nenabled = false\n");
        let (mut s, _) = store.load();
        s.general.enabled = true;
        store.save(&s).unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("enabled = true"));
        assert!(!text.contains("enabled = false"));
        cleanup(dir);
    }

    #[test]
    fn nan_device_override_is_not_resurrected_from_unknown_keys() {
        // NaN is clamped to "inherit" (None). That key is known to the schema, so it must not
        // come back as an unknown key on save.
        let (dir, store) = fixture("nanresurrect");
        write_raw(
            &store,
            "[devices.\"046d:c52b:0000000000000001\"]\ntracking_speed = nan\n",
        );
        let (s, _) = store.load();
        store.save(&s).unwrap();
        let on_disk: Table = fs::read_to_string(store.path()).unwrap().parse().unwrap();
        let device = on_disk["devices"]["046d:c52b:0000000000000001"]
            .as_table()
            .unwrap();
        assert!(!device.contains_key("tracking_speed"), "{device:?}");
        cleanup(dir);
    }

    #[test]
    fn unknown_key_helper_reports_only_schema_gaps() {
        let known: Table = "[a]\nx = 1\n".parse().unwrap();
        let raw: Table = "[a]\nx = 1\ny = 2\n[b]\nz = 3\n".parse().unwrap();
        let got = unknown_keys(&known, &raw);
        assert_eq!(key_paths(&got), vec!["a.y".to_string(), "b.z".to_string()]);
    }

    #[test]
    fn merge_missing_keeps_schema_values_and_fills_gaps() {
        let mut table: Table = "[a]\nx = 1\n".parse().unwrap();
        let extra: Table = "[a]\nx = 99\ny = 2\n[c]\nz = 3\n".parse().unwrap();
        merge_missing(&mut table, &extra);
        assert_eq!(table["a"]["x"].as_integer(), Some(1));
        assert_eq!(table["a"]["y"].as_integer(), Some(2));
        assert_eq!(table["c"]["z"].as_integer(), Some(3));
    }

    // ───────────── concurrency ─────────────

    #[test]
    fn concurrent_saves_leave_one_complete_valid_file() {
        let (dir, store) = fixture("concurrent");
        store.save(&Settings::default()).unwrap();
        let store = std::sync::Arc::new(store);
        let mut handles = Vec::new();
        for i in 0..4 {
            let store = store.clone();
            handles.push(std::thread::spawn(move || {
                for j in 0..10 {
                    let mut s = Settings::default();
                    s.point_click.tracking_speed = (i as f32 * 0.1) + (j as f32 * 0.01);
                    let _ = store.save(&s);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let (s, w) = store.load();
        assert!(w.is_empty(), "{w:?}");
        assert!((0.0..=1.0).contains(&s.point_click.tracking_speed));
        cleanup(dir);
    }

    // ───────────── helpers ─────────────

    #[test]
    fn decode_strips_bom_and_rejects_invalid_utf8() {
        assert_eq!(decode(b"\xEF\xBB\xBFa=1").unwrap(), "a=1");
        assert_eq!(decode(b"a=1").unwrap(), "a=1");
        assert!(decode(&[0xff]).is_err());
    }

    #[test]
    fn back_up_moves_the_file_and_reports_its_new_name() {
        let (dir, store) = fixture("backupname");
        write_raw(&store, "x");
        let moved = store.back_up().unwrap();
        assert_eq!(moved, bad_path(&store));
        assert!(!store.path().exists());
        cleanup(dir);
    }

    #[test]
    fn store_error_messages_name_the_file() {
        let e = StoreError::NewerVersion {
            path: PathBuf::from("/x/settings.toml"),
            found: 7,
        };
        let msg = e.to_string();
        assert!(
            msg.contains("/x/settings.toml") && msg.contains('7'),
            "{msg}"
        );
    }
}
