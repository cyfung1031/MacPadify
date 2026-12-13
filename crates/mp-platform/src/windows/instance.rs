//! Single instance: `CreateMutexW("Local\\MacPadify.Agent.<SID>")`, ERROR_ALREADY_EXISTS ⇒ Secondary.
//! WINDOWS_INTEGRATION.md §7. `claim` is retried while an old agent exits (crash restart,
//! `--uninstall`): on Secondary close the handle at once, or this process itself keeps the
//! mutex object alive and every retry sees ERROR_ALREADY_EXISTS. On Primary keep the handle
//! until drop (the agent holds this object for its lifetime).

use crate::{InstanceRole, Result, SingleInstance};

/// Single-instance guard backed by a named mutex in the session namespace.
pub struct NamedMutexInstance {
    handle: Option<isize>,
}

impl NamedMutexInstance {
    // No `Default`: this type owns a kernel mutex handle, and an unclaimed instance from
    // `default()` would read as a ready single-instance guard. Construct it only via `new()`.
    /// Creates an unclaimed guard; the mutex is created by [`SingleInstance::claim`].
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        NamedMutexInstance { handle: None }
    }
}

impl SingleInstance for NamedMutexInstance {
    fn claim(&mut self) -> Result<InstanceRole> {
        let _ = &mut self.handle;
        todo!("[P2] named mutex")
    }
}
