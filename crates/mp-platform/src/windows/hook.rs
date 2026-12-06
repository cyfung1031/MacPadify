//! `WH_MOUSE_LL` suppressor. WINDOWS_INTEGRATION.md §3. Own thread + message loop; callback
//! < 1 ms; ignores events with `LLMHF_INJECTED` or our `MACPADIFY_SIGNATURE`.

use crate::{Result, SuppressPolicy, Suppressor};

pub struct MouseHook {
    policy: SuppressPolicy,
}

impl Default for MouseHook {
    fn default() -> Self {
        Self::new()
    }
}

impl MouseHook {
    pub fn new() -> Self {
        MouseHook {
            policy: SuppressPolicy::default(),
        }
    }
}

impl Suppressor for MouseHook {
    fn set_policy(&mut self, policy: SuppressPolicy) -> Result<()> {
        if policy.is_empty() && self.policy.is_empty() {
            return Ok(());
        }
        let _ = policy;
        todo!(
            "[P5] MouseHook::set_policy — install/uninstall SetWindowsHookExW(WH_MOUSE_LL) thread"
        )
    }

    fn is_active(&self) -> bool {
        !self.policy.is_empty()
    }
}
