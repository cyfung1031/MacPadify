//! Single instance: `CreateMutexW("Local\\MacPadify.Agent.<SID>")`, ERROR_ALREADY_EXISTS ⇒ Secondary.
//! WINDOWS_INTEGRATION.md §7. `claim` is retried while an old agent exits (crash restart,
//! `--uninstall`): on Secondary close the handle at once, or this process itself keeps the
//! mutex object alive and every retry sees ERROR_ALREADY_EXISTS. On Primary keep the handle
//! until drop (the agent holds this object for its lifetime).

use std::ffi::c_void;

use windows::core::HSTRING;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE,
};
use windows::Win32::System::Threading::CreateMutexW;

use super::token::{os_error, user_sid};
use crate::{InstanceRole, Result, SingleInstance};

/// Single-instance guard backed by a named mutex in the session namespace.
pub struct NamedMutexInstance {
    /// The mutex while this process is the agent, as an address so the type stays `Send`.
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

/// The mutex name: per user (the SID) and, through the `Local\` namespace, per session.
pub fn mutex_name(sid: &str) -> String {
    format!("Local\\MacPadify.Agent.{sid}")
}

impl SingleInstance for NamedMutexInstance {
    fn claim(&mut self) -> Result<InstanceRole> {
        if self.handle.is_some() {
            return Ok(InstanceRole::Primary);
        }
        let name = HSTRING::from(mutex_name(user_sid()?));
        // SAFETY: default security, not initially owned, and a NUL-terminated name that
        // outlives the call. GetLastError is read straight after, before any other call.
        let (created, last) = unsafe {
            let created = CreateMutexW(None, false, &name);
            (created, GetLastError())
        };
        match created {
            Ok(handle) if last == ERROR_ALREADY_EXISTS => {
                // SAFETY: our own handle to the existing object, closed once (see module docs).
                let _ = unsafe { CloseHandle(handle) };
                Ok(InstanceRole::Secondary)
            }
            Ok(handle) => {
                self.handle = Some(handle.0 as isize);
                Ok(InstanceRole::Primary)
            }
            // An agent running elevated owns a mutex this process may not open: it exists.
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => Ok(InstanceRole::Secondary),
            Err(e) => Err(os_error("CreateMutexW", &e)),
        }
    }
}

impl Drop for NamedMutexInstance {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            // SAFETY: the handle came from CreateMutexW and is closed exactly once.
            let _ = unsafe { CloseHandle(HANDLE(h as *mut c_void)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // This claims the real agent mutex, so it fails while a MacPadify agent runs for the same
    // user (never the case on CI). The mutex is released when the guards drop.
    #[test]
    fn the_first_claim_is_primary_and_a_second_guard_is_secondary_until_it_drops() {
        let mut first = NamedMutexInstance::new();
        assert!(matches!(first.claim().unwrap(), InstanceRole::Primary));
        // Claiming again on the same guard keeps the role.
        assert!(matches!(first.claim().unwrap(), InstanceRole::Primary));
        let mut second = NamedMutexInstance::new();
        assert!(matches!(second.claim().unwrap(), InstanceRole::Secondary));
        // The secondary closed its handle at once, so after the primary drops it can claim.
        drop(first);
        assert!(matches!(second.claim().unwrap(), InstanceRole::Primary));
    }

    #[test]
    fn the_name_is_per_user_in_the_session_namespace() {
        assert_eq!(
            mutex_name("S-1-5-21-1"),
            "Local\\MacPadify.Agent.S-1-5-21-1"
        );
    }
}
