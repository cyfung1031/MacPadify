//! Windows touchpad settings with originals bookkeeping (WINDOWS_INTEGRATION.md §4).
//! Before MacPadify first changes a key, its value is saved in `windows-originals.toml` (data
//! folder), or the fact that the key had no value. Restoring puts those back and deletes the
//! file. The file outlives crashes, so `macpadify --restore-windows` can always undo MacPadify.
//!
//! Fail closed: a damaged file is moved aside, and no Windows setting changes until the moved
//! file is removed by hand. Guessing the originals would make MacPadify's own values permanent.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use mp_config::{atomic_write, Paths, SystemPlan, SystemTouchpadKey};
use mp_platform::{Error, SystemTouchpad};
use serde::{Deserialize, Serialize};

/// Format version written by this build. Files without a `version` key are version 1: a bare
/// table of `key = value`, which recorded only keys that had a value. They still load.
const FORMAT_VERSION: u32 = 2;
/// Where a damaged originals file is moved. While it exists, MacPadify stays fail-closed.
const QUARANTINE_FILE: &str = "windows-originals.corrupt.toml";

/// Format version 2 on disk.
#[derive(Serialize, Deserialize)]
struct OriginalsFile {
    version: u32,
    /// Keys that had no value before MacPadify wrote them. Restore deletes them.
    #[serde(default)]
    absent: BTreeSet<SystemTouchpadKey>,
    #[serde(default)]
    values: BTreeMap<SystemTouchpadKey, u32>,
}

pub struct Originals {
    path: PathBuf,
    /// Per key MacPadify changed: the value it had before, or `None` when it had none.
    originals: BTreeMap<SystemTouchpadKey, Option<u32>>,
    /// Why no Windows setting may change: the originals file is damaged or unreadable.
    blocked: Option<String>,
}

impl Originals {
    /// Read once at startup; kept in memory afterwards. Never fails: a problem is reported by
    /// [`Originals::blocked`] and makes every change refuse.
    pub fn load(paths: &Paths) -> Self {
        let path = paths.windows_originals();
        let quarantine = path.with_file_name(QUARANTINE_FILE);
        let (originals, blocked) = if quarantine.exists() {
            (
                BTreeMap::new(),
                Some(format!(
                    "{} is in place, so no Windows touchpad setting is changed: check the \
                     Windows touchpad settings by hand, then delete that file",
                    quarantine.display()
                )),
            )
        } else {
            match std::fs::read_to_string(&path) {
                Ok(text) => match parse(&text) {
                    Ok(originals) => (originals, None),
                    Err(e) => {
                        // Moved, not deleted: the values it lists are the only record of what
                        // the user had before MacPadify.
                        let reason = match std::fs::rename(&path, &quarantine) {
                            Ok(()) => format!(
                                "{} is damaged ({e}) and was moved to {}, so no Windows touchpad \
                                 setting is changed: check the Windows touchpad settings by hand \
                                 (that file lists the values MacPadify had saved), then delete it",
                                path.display(),
                                quarantine.display()
                            ),
                            Err(r) => format!(
                                "{} is damaged ({e}) and could not be moved aside ({r}), so no \
                                 Windows touchpad setting is changed: fix or delete that file by hand",
                                path.display()
                            ),
                        };
                        (BTreeMap::new(), Some(reason))
                    }
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => (BTreeMap::new(), None),
                Err(e) => (
                    BTreeMap::new(),
                    Some(format!(
                        "{} cannot be read ({e}), so no Windows touchpad setting is changed: it \
                         is kept, and macpadify --restore-windows can run again once the cause \
                         is fixed",
                        path.display()
                    )),
                ),
            }
        };
        if let Some(reason) = &blocked {
            log::warn!("Windows touchpad settings will not be changed: {reason}");
        }
        Originals {
            path,
            originals,
            blocked,
        }
    }

    /// Why Windows settings are left alone, when the originals file is damaged.
    pub fn blocked(&self) -> Option<&str> {
        self.blocked.as_deref()
    }

    /// What to tell the user after a failed restore. Only a failed write keeps the file for a
    /// retry; a blocked file's reason already says what to do, and the file may have moved.
    pub fn restore_retry_hint(&self) -> Option<&'static str> {
        match self.blocked {
            None => Some(
                "windows-originals.toml is kept; run macpadify --restore-windows again once the \
                 cause is fixed.",
            ),
            Some(_) => None,
        }
    }

    /// Apply `plan`. A key the plan newly touches has its original written durably first, so a
    /// failure after that still leaves a way back. With `restore_removed`, keys the plan no
    /// longer mentions go back to their originals and leave the file (quit or disable).
    pub fn apply_plan(
        &mut self,
        touchpad: &mut dyn SystemTouchpad,
        plan: &SystemPlan,
        restore_removed: bool,
    ) -> mp_platform::Result<()> {
        self.check_open()?;
        // Read every new key before writing anything, so a failed read changes nothing.
        let mut recorded = BTreeMap::new();
        for key in plan.0.keys().filter(|k| !self.originals.contains_key(*k)) {
            recorded.insert(*key, touchpad.read(*key)?);
        }
        if !recorded.is_empty() {
            let mut next = self.originals.clone();
            next.extend(recorded);
            self.store(next)?;
        }
        if restore_removed {
            let leaving: Vec<SystemTouchpadKey> = self
                .originals
                .keys()
                .filter(|k| !plan.0.contains_key(*k))
                .copied()
                .collect();
            if !leaving.is_empty() {
                self.restore_keys(touchpad, &leaving)?;
                let mut next = self.originals.clone();
                for key in &leaving {
                    next.remove(key);
                }
                self.store(next)?;
            }
        }
        let needs_signout = touchpad.apply(plan)?;
        if !needs_signout.is_empty() {
            log::info!("these Windows settings apply after sign-out: {needs_signout:?}");
        }
        Ok(())
    }

    /// Put every original back and delete the file. On failure the file stays, so a later
    /// restore (`--restore-windows`, or the next quit) can finish the job.
    pub fn restore(&mut self, touchpad: &mut dyn SystemTouchpad) -> mp_platform::Result<()> {
        self.check_open()?;
        if self.originals.is_empty() {
            return Ok(());
        }
        let keys: Vec<SystemTouchpadKey> = self.originals.keys().copied().collect();
        self.restore_keys(touchpad, &keys)?;
        self.store(BTreeMap::new())
    }

    fn check_open(&self) -> mp_platform::Result<()> {
        match &self.blocked {
            None => Ok(()),
            Some(reason) => Err(os_error("windows-originals.toml", reason)),
        }
    }

    /// Write back the original of each key, deleting the keys that had none.
    fn restore_keys(
        &self,
        touchpad: &mut dyn SystemTouchpad,
        keys: &[SystemTouchpadKey],
    ) -> mp_platform::Result<()> {
        let mut values = SystemPlan::default();
        let mut absent = Vec::new();
        for key in keys {
            match self.originals[key] {
                Some(v) => {
                    values.0.insert(*key, v);
                }
                None => absent.push(*key),
            }
        }
        if !values.0.is_empty() {
            touchpad.apply(&values)?;
        }
        if !absent.is_empty() {
            touchpad.remove(&absent)?;
        }
        Ok(())
    }

    /// Make `next` the file's content, deleting the file when nothing is recorded, then keep it.
    fn store(&mut self, next: BTreeMap<SystemTouchpadKey, Option<u32>>) -> mp_platform::Result<()> {
        if next.is_empty() {
            match std::fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(os_error("delete windows-originals.toml", e)),
            }
        } else {
            let text = serialize(&next).map_err(|e| os_error("serialize windows-originals", e))?;
            atomic_write(&self.path, text.as_bytes())
                .map_err(|e| os_error("write windows-originals.toml", e))?;
        }
        self.originals = next;
        Ok(())
    }
}

fn os_error(api: &'static str, detail: impl std::fmt::Display) -> Error {
    Error::Os {
        api,
        detail: detail.to_string(),
    }
}

/// Read either format. One bad entry makes the whole file unusable: nothing is trusted partly.
fn parse(text: &str) -> Result<BTreeMap<SystemTouchpadKey, Option<u32>>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    if !table.contains_key("version") {
        let values: BTreeMap<SystemTouchpadKey, u32> =
            toml::from_str(text).map_err(|e| e.to_string())?;
        return Ok(values.into_iter().map(|(k, v)| (k, Some(v))).collect());
    }
    let file: OriginalsFile = toml::from_str(text).map_err(|e| e.to_string())?;
    if file.version != FORMAT_VERSION {
        return Err(format!("format version {} is not supported", file.version));
    }
    let mut originals: BTreeMap<SystemTouchpadKey, Option<u32>> =
        file.values.into_iter().map(|(k, v)| (k, Some(v))).collect();
    for key in file.absent {
        if originals.insert(key, None).is_some() {
            return Err(format!("{key:?} is recorded both with and without a value"));
        }
    }
    Ok(originals)
}

fn serialize(
    originals: &BTreeMap<SystemTouchpadKey, Option<u32>>,
) -> Result<String, toml::ser::Error> {
    toml::to_string(&OriginalsFile {
        version: FORMAT_VERSION,
        absent: originals
            .iter()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| *k)
            .collect(),
        values: originals
            .iter()
            .filter_map(|(k, v)| v.map(|v| (*k, v)))
            .collect(),
    })
}

/// A fresh data folder for one test (`Paths` with no file in it yet).
#[cfg(test)]
pub(crate) fn scratch_paths(name: &str) -> Paths {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "macpadify-agent-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    Paths {
        root,
        portable: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_config::SystemTouchpadKey as K;
    use mp_platform::mock::{MemorySystemTouchpad, TouchpadCall, TouchpadState};
    use mp_platform::SystemCapabilities;
    use std::sync::{Arc, Mutex};

    fn plan(pairs: &[(K, u32)]) -> SystemPlan {
        SystemPlan(pairs.iter().copied().collect())
    }

    /// A touchpad mock holding `values`, plus the handle that inspects and injects failures.
    fn touchpad(values: &[(K, u32)]) -> (MemorySystemTouchpad, Arc<Mutex<TouchpadState>>) {
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state.lock().unwrap().values = values.iter().copied().collect();
        (mock, state)
    }

    fn value(state: &Arc<Mutex<TouchpadState>>, key: K) -> Option<u32> {
        state.lock().unwrap().values.get(&key).copied()
    }

    fn write_file(paths: &Paths, text: &str) {
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.windows_originals(), text).unwrap();
    }

    /// The touchpad mock, plus a record of what the originals file held on disk at each write.
    struct CheckingTouchpad {
        inner: MemorySystemTouchpad,
        file: PathBuf,
        on_disk_before_write: Vec<Option<BTreeMap<K, Option<u32>>>>,
    }

    impl CheckingTouchpad {
        fn snapshot(&mut self) {
            let text = std::fs::read_to_string(&self.file).ok();
            self.on_disk_before_write
                .push(text.and_then(|t| parse(&t).ok()));
        }
    }

    impl SystemTouchpad for CheckingTouchpad {
        fn capabilities(&self) -> mp_platform::Result<SystemCapabilities> {
            self.inner.capabilities()
        }
        fn read(&self, key: K) -> mp_platform::Result<Option<u32>> {
            self.inner.read(key)
        }
        fn apply(&mut self, plan: &SystemPlan) -> mp_platform::Result<Vec<K>> {
            self.snapshot();
            self.inner.apply(plan)
        }
        fn remove(&mut self, keys: &[K]) -> mp_platform::Result<()> {
            self.snapshot();
            self.inner.remove(keys)
        }
    }

    #[test]
    fn absent_key_is_removed_on_restore() {
        let paths = scratch_paths("absent");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        originals
            .apply_plan(
                &mut mock,
                &plan(&[(K::TapEnabled, 1), (K::ThreeFingerSlideEnabled, 0)]),
                true,
            )
            .unwrap();
        assert_eq!(value(&state, K::ThreeFingerSlideEnabled), Some(0));

        originals.restore(&mut mock).unwrap();

        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert_eq!(
            value(&state, K::ThreeFingerSlideEnabled),
            None,
            "absent before, absent after"
        );
        assert!(!paths.windows_originals().exists());
    }

    #[test]
    fn corrupt_originals_fail_closed() {
        let paths = scratch_paths("corrupt");
        // MacPadify's own leftover value must never be recorded as an original.
        write_file(&paths, "TapEnabled = [ broken");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 1)]);
        let wanted = plan(&[(K::TapEnabled, 0)]);

        let mut originals = Originals::load(&paths);
        assert!(originals.blocked().is_some());
        assert!(originals.apply_plan(&mut mock, &wanted, true).is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(1));
        assert!(!paths.windows_originals().exists());
        assert!(paths.root.join("windows-originals.corrupt.toml").exists());

        // Still closed on the next start, when the damaged file is no longer in place.
        let mut again = Originals::load(&paths);
        assert!(again.blocked().is_some());
        assert!(again.apply_plan(&mut mock, &wanted, true).is_err());
        assert!(
            again.restore(&mut mock).is_err(),
            "restore cannot know the originals"
        );
        assert_eq!(value(&state, K::TapEnabled), Some(1));
    }

    #[test]
    fn damaged_file_error_names_the_quarantine_file() {
        let paths = scratch_paths("damaged-message");
        write_file(&paths, "TapEnabled = [ broken");
        let (mut mock, _state) = touchpad(&[(K::TapEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        let quarantine = paths.root.join("windows-originals.corrupt.toml");

        let err = originals.restore(&mut mock).unwrap_err().to_string();

        assert!(err.contains(&quarantine.display().to_string()), "{err}");
        assert_eq!(
            originals.restore_retry_hint(),
            None,
            "moved aside, not kept"
        );
    }

    #[test]
    fn original_is_on_disk_before_the_first_write() {
        let paths = scratch_paths("durable-first");
        let (mock, state) = touchpad(&[(K::TapEnabled, 1)]);
        let mut probe = CheckingTouchpad {
            inner: mock,
            file: paths.windows_originals(),
            on_disk_before_write: Vec::new(),
        };
        let mut originals = Originals::load(&paths);

        originals
            .apply_plan(&mut probe, &plan(&[(K::TapEnabled, 0)]), true)
            .unwrap();

        let first = probe
            .on_disk_before_write
            .first()
            .cloned()
            .flatten()
            .expect("the original is on disk before the first write");
        assert_eq!(first.get(&K::TapEnabled), Some(&Some(1)));
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert_eq!(
            state.lock().unwrap().calls,
            vec![
                TouchpadCall::Read(K::TapEnabled),
                TouchpadCall::Apply(vec![K::TapEnabled]),
            ],
            "the original is read before the write it guards"
        );
    }

    #[test]
    fn unknown_format_version_fails_closed() {
        let paths = scratch_paths("version");
        write_file(&paths, "version = 9\n");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        assert!(originals
            .apply_plan(&mut mock, &plan(&[(K::TapEnabled, 0)]), true)
            .is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(1));
    }

    #[test]
    fn version_one_file_loads_and_is_rewritten_in_the_current_format() {
        let paths = scratch_paths("legacy");
        write_file(&paths, "tap_enabled = 0\n");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 1), (K::ThreeFingerSlideEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        assert!(originals.blocked().is_none());

        originals
            .apply_plan(
                &mut mock,
                &plan(&[(K::TapEnabled, 1), (K::ThreeFingerSlideEnabled, 0)]),
                true,
            )
            .unwrap();
        let text = std::fs::read_to_string(paths.windows_originals()).unwrap();
        assert!(text.contains("version = 2"), "{text}");

        originals.restore(&mut mock).unwrap();
        assert_eq!(
            value(&state, K::TapEnabled),
            Some(0),
            "the version 1 original"
        );
        assert_eq!(value(&state, K::ThreeFingerSlideEnabled), Some(1));
    }

    #[test]
    fn keys_leaving_the_plan_are_restored_only_when_asked() {
        let paths = scratch_paths("leaving");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0), (K::PanEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        originals
            .apply_plan(
                &mut mock,
                &plan(&[(K::TapEnabled, 1), (K::PanEnabled, 0)]),
                true,
            )
            .unwrap();

        originals
            .apply_plan(&mut mock, &plan(&[(K::TapEnabled, 1)]), true)
            .unwrap();
        assert_eq!(
            value(&state, K::PanEnabled),
            Some(1),
            "left the plan: restored"
        );
        assert_eq!(value(&state, K::TapEnabled), Some(1), "still managed");

        let mut kept = Originals::load(&paths);
        kept.apply_plan(&mut mock, &plan(&[]), false).unwrap();
        assert_eq!(
            value(&state, K::TapEnabled),
            Some(1),
            "not restored when not asked"
        );
        kept.restore(&mut mock).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(0));
    }

    #[test]
    fn failed_restore_keeps_the_file_for_the_next_attempt() {
        let paths = scratch_paths("restore-fails");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        originals
            .apply_plan(&mut mock, &plan(&[(K::TapEnabled, 1)]), true)
            .unwrap();
        state.lock().unwrap().fail_applies = 1;

        assert!(originals.restore(&mut mock).is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(1));
        assert!(paths.windows_originals().exists());

        originals.restore(&mut mock).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert!(!paths.windows_originals().exists());
    }

    #[test]
    fn failed_read_changes_nothing() {
        let paths = scratch_paths("read-fails");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        state.lock().unwrap().fail_reads = 1;
        let mut originals = Originals::load(&paths);

        assert!(originals
            .apply_plan(&mut mock, &plan(&[(K::TapEnabled, 1)]), true)
            .is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert!(!paths.windows_originals().exists());
    }

    #[test]
    fn failed_write_keeps_the_original_for_the_retry() {
        let paths = scratch_paths("write-fails");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        state.lock().unwrap().fail_applies = 1;
        let wanted = plan(&[(K::TapEnabled, 1)]);

        assert!(originals.apply_plan(&mut mock, &wanted, true).is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(1));

        originals.restore(&mut mock).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(0));
    }
}
