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
