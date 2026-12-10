//! Windows touchpad settings with originals bookkeeping (WINDOWS_INTEGRATION.md §4).
//! Before MacPadify first changes a key, its current value is saved in
//! `windows-originals.toml` (data folder). `restore` writes them back and deletes the file.
//! The file outlives crashes, so `macpadify --restore-windows` can always undo MacPadify.

use std::path::PathBuf;

use mp_config::{atomic_write, Paths, SystemPlan};
use mp_platform::SystemTouchpad;

pub struct Originals {
    path: PathBuf,
    plan: SystemPlan,
}

impl Originals {
    /// Read once at startup; kept in memory afterwards.
    pub fn load(paths: &Paths) -> Self {
        let path = paths.windows_originals();
        let plan = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default();
        Originals { path, plan }
    }

    /// Apply `plan`, first recording (durably) the originals of keys MacPadify has never touched.
    pub fn apply_plan(
        &mut self,
        touchpad: &mut dyn SystemTouchpad,
        plan: &SystemPlan,
    ) -> mp_platform::Result<()> {
        let mut changed = false;
        for key in plan.0.keys() {
            if !self.plan.0.contains_key(key) {
                if let Some(v) = touchpad.read(*key)? {
                    self.plan.0.insert(*key, v);
                    changed = true;
                }
            }
        }
        if changed {
            // Never change a Windows setting whose original we could not store.
            let text = toml::to_string(&self.plan).map_err(|e| mp_platform::Error::Os {
                api: "toml",
                detail: e.to_string(),
            })?;
            atomic_write(&self.path, text.as_bytes()).map_err(|e| mp_platform::Error::Os {
                api: "write windows-originals.toml",
                detail: e.to_string(),
            })?;
        }
        let needs_signout = touchpad.apply(plan)?;
        if !needs_signout.is_empty() {
            log::info!("these Windows settings apply after sign-out: {needs_signout:?}");
        }
        Ok(())
    }

    pub fn restore(&mut self, touchpad: &mut dyn SystemTouchpad) {
        if self.plan.0.is_empty() {
            return;
        }
        match touchpad.apply(&self.plan) {
            Ok(_) => {
                self.plan.0.clear();
                let _ = std::fs::remove_file(&self.path);
            }
            Err(e) => log::warn!("restoring Windows touchpad settings failed: {e}"),
        }
    }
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
    use mp_platform::mock::{MemorySystemTouchpad, TouchpadState};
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

    #[test]
    fn absent_key_is_removed_on_restore() {
        let paths = scratch_paths("absent");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        originals
            .apply_plan(
                &mut mock,
                &plan(&[(K::TapEnabled, 1), (K::ThreeFingerSlideEnabled, 0)]),
            )
            .unwrap();
        assert_eq!(
            state.lock().unwrap().values.get(&K::ThreeFingerSlideEnabled),
            Some(&0)
        );

        originals.restore(&mut mock);

        let values = state.lock().unwrap().values.clone();
        assert_eq!(values.get(&K::TapEnabled), Some(&0));
        assert_eq!(
            values.get(&K::ThreeFingerSlideEnabled),
            None,
            "absent before, absent after"
        );
        assert!(!paths.windows_originals().exists());
    }

    #[test]
    fn corrupt_originals_fail_closed() {
        let paths = scratch_paths("corrupt");
        std::fs::create_dir_all(&paths.root).unwrap();
        // MacPadify's own leftover value must never be recorded as an original.
        std::fs::write(paths.windows_originals(), "TapEnabled = [ broken").unwrap();
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 1)]);
        let wanted = plan(&[(K::TapEnabled, 0)]);

        let mut originals = Originals::load(&paths);
        assert!(originals.apply_plan(&mut mock, &wanted).is_err());
        assert_eq!(state.lock().unwrap().values.get(&K::TapEnabled), Some(&1));
        assert!(!paths.windows_originals().exists());
        assert!(paths.root.join("windows-originals.corrupt.toml").exists());

        // Still closed on the next start, when the damaged file is no longer in place.
        let mut again = Originals::load(&paths);
        assert!(again.apply_plan(&mut mock, &wanted).is_err());
        assert_eq!(state.lock().unwrap().values.get(&K::TapEnabled), Some(&1));
    }
}
