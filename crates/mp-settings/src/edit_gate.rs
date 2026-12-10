//! When the settings window may send a settings edit, and whether an agent reply may replace what
//! the window shows (UI_DESIGN.md §7). Plain state with no UI, so the rules are unit-tested here.
//!
//! The agent answers every `SetSettings` with one `SettingsApplied`, in the order it processed
//! them, and broadcasts each reply to every client. Each edit carries a `seq` that the reply
//! echoes as `reply_to`, so a window can tell its own replies from the replies to other windows'
//! edits. Only the reply to its own newest edit may show a state while it has edits in flight.

use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};

/// Edit gate for one window's connection to the agent.
#[derive(Debug, PartialEq, Eq)]
pub struct EditGate {
    /// The agent's settings arrived (`Welcome`) on this connection.
    loaded: bool,
    /// Base of every `seq` this window sends. Random per window: windows are separate processes,
    /// and two windows must never send the same `seq`, or one would show the other's replies.
    nonce: u64,
    /// Number of edits this window has issued. Kept across connections, so `seq` is never reused.
    issued: u64,
    /// `seq`s of this window's edits whose reply has not arrived, oldest first.
    in_flight: VecDeque<u64>,
}

/// What a `SettingsApplied` reply means for the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// The reply is the state to show.
    Show,
    /// Keep the values on screen. The state is not shown yet: another edit of this window is
    /// pending and its reply, which the agent sends later, is the one to show.
    Hold,
}

impl Default for EditGate {
    fn default() -> Self {
        // `RandomState` is seeded per process, so this differs between windows.
        Self::with_nonce(RandomState::new().hash_one(0u8))
    }
}

impl EditGate {
    fn with_nonce(nonce: u64) -> Self {
        Self {
            loaded: false,
            nonce,
            issued: 0,
            in_flight: VecDeque::new(),
        }
    }

    /// A connection opened or closed. Nothing is loaded and no reply is awaited. Edits queued on
    /// the old connection are discarded by the IPC client, so they are not counted here either.
    pub fn reset(&mut self) {
        self.loaded = false;
        self.in_flight.clear();
    }

    /// The agent's settings were received, so the window may edit them.
    pub fn welcomed(&mut self) {
        self.loaded = true;
    }

    /// Whether the agent's settings are loaded on this connection.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// Accounts for one edit that is about to be sent, and returns the `seq` to send it with.
    /// Returns `None`, and the caller must send nothing, until the agent's settings are loaded:
    /// the window must never send settings it was not given by the agent (a disconnected window
    /// would otherwise overwrite the user's file).
    pub fn begin_edit(&mut self) -> Option<u64> {
        if !self.loaded {
            return None;
        }
        self.issued = self.issued.wrapping_add(1);
        let seq = self.nonce.wrapping_add(self.issued);
        self.in_flight.push_back(seq);
        Some(seq)
    }

    /// Decides what a `SettingsApplied` with this `reply_to` means for the window.
    ///
    /// - A reply to this window's newest edit is the state to show. The agent answers in order,
    ///   so every older edit of this window has been answered by then.
    /// - A reply to one of this window's older edits is held: a newer edit is still pending.
    /// - Any other reply (another window's edit, or no `seq` at all) is shown only if nothing of
    ///   this window's is pending. Otherwise it is held. It was processed before this window's
    ///   pending edits, so the reply to the newest of them, which comes later, supersedes it.
    pub fn replied(&mut self, reply_to: Option<u64>) -> Reply {
        if let Some(seq) = reply_to {
            if let Some(pos) = self.in_flight.iter().position(|&s| s == seq) {
                if pos + 1 == self.in_flight.len() {
                    self.in_flight.clear();
                    return Reply::Show;
                }
                self.in_flight.remove(pos);
                return Reply::Hold;
            }
        }
        if self.in_flight.is_empty() {
            Reply::Show
        } else {
            Reply::Hold
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window whose edits carry `seq`s from `nonce`, so two windows can be compared.
    fn window(nonce: u64) -> EditGate {
        let mut g = EditGate::with_nonce(nonce);
        g.welcomed();
        g
    }

    #[test]
    fn no_edit_is_sent_before_the_agent_settings_are_loaded() {
        let mut g = EditGate::default();
        assert!(!g.loaded());
        assert_eq!(g.begin_edit(), None);
        g.welcomed();
        g.reset();
        assert_eq!(g.begin_edit(), None, "a fresh connection is not loaded yet");
    }

    #[test]
    fn edits_are_sent_once_welcomed() {
        let mut g = EditGate::default();
        g.welcomed();
        assert!(g.loaded());
        assert!(g.begin_edit().is_some());
    }

    #[test]
    fn a_disconnect_closes_the_gate_and_forgets_in_flight_edits() {
        let mut g = EditGate::default();
        g.welcomed();
        assert!(g.begin_edit().is_some());
        assert!(g.begin_edit().is_some());

        g.reset();
        assert!(!g.loaded());
        assert_eq!(g.begin_edit(), None);

        g.welcomed();
        assert_eq!(
            g.replied(None),
            Reply::Show,
            "no edit of the old connection is awaited"
        );
    }

    #[test]
    fn only_the_reply_to_the_newest_edit_is_shown() {
        let mut g = window(0);
        let first = g.begin_edit().unwrap(); // slider at 5
        let second = g.begin_edit().unwrap(); // slider moved on to 6
        assert_eq!(
            g.replied(Some(first)),
            Reply::Hold,
            "the reply for 5 must not move the slider back"
        );
        assert_eq!(
            g.replied(Some(second)),
            Reply::Show,
            "the reply for 6 is the state to show"
        );
    }

    #[test]
    fn an_edit_made_after_a_reply_is_awaited_again() {
        let mut g = window(0);
        let first = g.begin_edit().unwrap();
        assert_eq!(g.replied(Some(first)), Reply::Show);
        let second = g.begin_edit().unwrap();
        assert_eq!(g.replied(Some(second)), Reply::Show);
    }

    #[test]
    fn an_unsolicited_reply_is_shown() {
        let mut g = window(0);
        assert_eq!(g.replied(None), Reply::Show);
        assert_eq!(g.replied(None), Reply::Show, "nothing is pending, again");
        assert_eq!(g.replied(Some(12345)), Reply::Show);
    }

    #[test]
    fn a_reply_without_seq_is_held_while_an_edit_is_in_flight() {
        let mut g = window(0);
        let mine = g.begin_edit().unwrap();
        assert_eq!(g.replied(None), Reply::Hold);
        assert_eq!(
            g.replied(Some(mine)),
            Reply::Show,
            "the held reply is superseded by ours"
        );
    }

    #[test]
    fn two_windows_do_not_show_each_others_replies_while_editing() {
        // The agent processes B's edit before A's, and broadcasts both replies to both windows.
        let mut a = window(1 << 40);
        let mut b = window(2 << 40);
        let a_seq = a.begin_edit().unwrap();
        let b_seq = b.begin_edit().unwrap();
        assert_ne!(a_seq, b_seq, "windows never send the same seq");

        // Replies arrive in the order the agent processed them: B's, then A's.
        assert_eq!(
            a.replied(Some(b_seq)),
            Reply::Hold,
            "B's reply must not revert A's control while A's edit is in flight"
        );
        assert_eq!(a.replied(Some(a_seq)), Reply::Show);

        assert_eq!(b.replied(Some(b_seq)), Reply::Show);
        assert_eq!(
            b.replied(Some(a_seq)),
            Reply::Show,
            "nothing of B's is pending: A's reply is the state"
        );
    }

    #[test]
    fn a_window_with_nothing_in_flight_shows_another_windows_reply() {
        let mut a = window(1 << 40);
        let mut b = window(2 << 40);
        let b_seq = b.begin_edit().unwrap();
        assert_eq!(a.replied(Some(b_seq)), Reply::Show);
    }

    #[test]
    fn a_window_keeps_its_own_seq_across_a_reconnect() {
        let mut g = window(0);
        let before = g.begin_edit().unwrap();
        g.reset();
        g.welcomed();
        let after = g.begin_edit().unwrap();
        assert_ne!(before, after, "a seq is never reused");
    }
}
