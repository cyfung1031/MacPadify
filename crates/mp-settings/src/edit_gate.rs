//! When the settings window may send a settings edit, and whether an agent reply may replace what
//! the window shows (UI_DESIGN.md §7). Plain state with no UI, so the rules are unit-tested here.
//!
//! The agent answers every `SetSettings` with one `SettingsApplied` on the same connection, in
//! order. Replies to earlier edits must not move the controls back while newer edits are still
//! in flight, so they are counted.

/// Edit gate for one connection to the agent.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EditGate {
    /// The agent's settings arrived (`Welcome`) on this connection.
    loaded: bool,
    /// `SetSettings` sent on this connection whose `SettingsApplied` has not arrived yet.
    in_flight: usize,
}

/// What a `SettingsApplied` reply means for the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// No newer edit is pending: the reply is the state to show.
    Show,
    /// Newer edits are still in flight. Keep the values on screen; the last reply will follow.
    Hold,
}

impl EditGate {
    /// A connection opened or closed. Nothing is loaded and no reply is awaited. Edits queued on
    /// the old connection are discarded by the IPC client, so they are not counted here either.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The agent's settings were received, so the window may edit them.
    pub fn welcomed(&mut self) {
        self.loaded = true;
    }

    /// Whether the agent's settings are loaded on this connection.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// Accounts for one edit that is about to be sent. Returns `false`, and the caller must send
    /// nothing, until the agent's settings are loaded: the window must never send settings it was
    /// not given by the agent (a disconnected window would otherwise overwrite the user's file).
    pub fn begin_edit(&mut self) -> bool {
        if !self.loaded {
            return false;
        }
        self.in_flight += 1;
        true
    }

    /// Accounts for one `SettingsApplied` reply.
    pub fn replied(&mut self) -> Reply {
        self.in_flight = self.in_flight.saturating_sub(1);
        if self.in_flight == 0 {
            Reply::Show
        } else {
            Reply::Hold
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_edit_is_sent_before_the_agent_settings_are_loaded() {
        let mut g = EditGate::default();
        assert!(!g.loaded());
        assert!(!g.begin_edit());
        g.reset();
        assert!(!g.begin_edit(), "a fresh connection is not loaded yet");
    }

    #[test]
    fn edits_are_sent_once_welcomed() {
        let mut g = EditGate::default();
        g.welcomed();
        assert!(g.loaded());
        assert!(g.begin_edit());
    }

    #[test]
    fn a_disconnect_closes_the_gate_and_forgets_in_flight_edits() {
        let mut g = EditGate::default();
        g.welcomed();
        assert!(g.begin_edit());
        assert!(g.begin_edit());

        g.reset();
        assert!(!g.loaded());
        assert!(!g.begin_edit());

        g.welcomed();
        assert_eq!(
            g.replied(),
            Reply::Show,
            "no edit of the old connection is awaited"
        );
    }

    #[test]
    fn only_the_reply_to_the_newest_edit_is_shown() {
        let mut g = EditGate::default();
        g.welcomed();
        assert!(g.begin_edit()); // slider at 5
        assert!(g.begin_edit()); // slider moved on to 6
        assert_eq!(
            g.replied(),
            Reply::Hold,
            "the reply for 5 must not move the slider back"
        );
        assert_eq!(
            g.replied(),
            Reply::Show,
            "the reply for 6 is the state to show"
        );
    }

    #[test]
    fn an_edit_made_after_a_reply_is_awaited_again() {
        let mut g = EditGate::default();
        g.welcomed();
        assert!(g.begin_edit());
        assert_eq!(g.replied(), Reply::Show);
        assert!(g.begin_edit());
        assert_eq!(g.replied(), Reply::Show);
    }

    #[test]
    fn an_unsolicited_reply_is_shown() {
        let mut g = EditGate::default();
        g.welcomed();
        assert_eq!(g.replied(), Reply::Show);
        assert_eq!(g.replied(), Reply::Show, "the count never goes below zero");
    }
}
