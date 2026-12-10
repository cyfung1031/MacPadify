//! The agent's check that the connected settings window still answers (UI_DESIGN.md §7 "Frozen
//! window"). It runs only when the user asks for Settings while a window is connected: the agent
//! sends `Activate` and waits `ACTIVATE_WAIT` for the matching `Activated`. Nothing is checked
//! otherwise, so a window whose UI is busy in a modal move or size loop is never disturbed unless
//! the user clicks Open Settings during that loop.
//!
//! Pure: the caller passes the time in, and the app does the sending, dropping and relaunching.

use std::time::{Duration, Instant};

use crate::msg::ClientId;

/// How long a connected settings window has to answer `Activate`.
pub const ACTIVATE_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending {
    client: ClientId,
    token: u64,
    deadline: Instant,
}

/// At most one `Activate` is awaited at a time.
#[derive(Debug, Default)]
pub struct ActivateWait {
    pending: Option<Pending>,
    /// The last token handed out. Tokens are never reused within a run, so an answer to an earlier
    /// `Activate` cannot match a later one.
    last_token: u64,
}

impl ActivateWait {
    /// The time of the next check, while an answer is awaited.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending.map(|p| p.deadline)
    }

    /// The user asked for Settings while `client` is connected as the window. Returns the token to
    /// send in `Activate`, or `None` when an answer is already awaited: a second click while
    /// waiting does not send again and does not restart the wait.
    pub fn on_open(&mut self, client: ClientId, now: Instant) -> Option<u64> {
        if self.pending.is_some() {
            return None;
        }
        self.last_token += 1;
        let token = self.last_token;
        self.pending = Some(Pending {
            client,
            token,
            deadline: now + ACTIVATE_WAIT,
        });
        Some(token)
    }

    /// `client` answered `token`. Returns `true` when that is the answer awaited. Any other answer
    /// (stale token, or another client) leaves the wait running.
    pub fn on_activated(&mut self, client: ClientId, token: u64) -> bool {
        match self.pending {
            Some(p) if p.client == client && p.token == token => {
                self.pending = None;
                true
            }
            _ => false,
        }
    }

    /// `client` disconnected. A wait for it ends, so nothing is dropped later.
    pub fn on_client_gone(&mut self, client: ClientId) {
        if self.pending.is_some_and(|p| p.client == client) {
            self.pending = None;
        }
    }

    /// Time has passed. Returns the client to drop once its deadline has passed without an answer.
    /// The wait ends with it, so a window is dropped at most once per `Activate`.
    pub fn on_tick(&mut self, now: Instant) -> Option<ClientId> {
        match self.pending {
            Some(p) if now >= p.deadline => {
                self.pending = None;
                Some(p.client)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answered_activate_does_not_drop_the_window() {
        let t0 = Instant::now();
        let mut w = ActivateWait::default();
        let token = w.on_open(1, t0).expect("first open sends");
        assert!(w.on_activated(1, token));
        assert_eq!(
            w.on_tick(t0 + ACTIVATE_WAIT + Duration::from_secs(60)),
            None
        );
        assert_eq!(w.deadline(), None);
    }

    #[test]
    fn an_unanswered_activate_drops_the_window_once_at_the_deadline() {
        let t0 = Instant::now();
        let mut w = ActivateWait::default();
        w.on_open(1, t0);
        assert_eq!(
            w.on_tick(t0 + ACTIVATE_WAIT - Duration::from_millis(1)),
            None
        );
        assert_eq!(w.on_tick(t0 + ACTIVATE_WAIT), Some(1));
        assert_eq!(w.on_tick(t0 + ACTIVATE_WAIT * 2), None, "dropped only once");
    }

    #[test]
    fn a_stale_token_is_ignored() {
        let t0 = Instant::now();
        let mut w = ActivateWait::default();
        let token = w.on_open(1, t0).unwrap();
        assert!(!w.on_activated(1, token + 1));
        assert_eq!(w.on_tick(t0 + ACTIVATE_WAIT), Some(1), "still unanswered");
    }

    #[test]
    fn an_answer_from_another_client_is_ignored() {
        let t0 = Instant::now();
        let mut w = ActivateWait::default();
        let token = w.on_open(1, t0).unwrap();
        assert!(!w.on_activated(2, token));
        assert_eq!(w.on_tick(t0 + ACTIVATE_WAIT), Some(1));
    }

    #[test]
    fn an_answer_to_an_earlier_activate_does_not_match_a_later_one() {
        let t0 = Instant::now();
        let mut w = ActivateWait::default();
        let first = w.on_open(1, t0).unwrap();
        assert!(w.on_activated(1, first));
        let second = w.on_open(1, t0).unwrap();
        assert_ne!(first, second);
        assert!(!w.on_activated(1, first));
        assert_eq!(w.on_tick(t0 + ACTIVATE_WAIT), Some(1));
    }

    #[test]
    fn a_second_click_while_waiting_sends_nothing_and_keeps_the_deadline() {
        let t0 = Instant::now();
        let mut w = ActivateWait::default();
        assert!(w.on_open(1, t0).is_some());
        assert_eq!(w.on_open(1, t0 + Duration::from_secs(1)), None);
        assert_eq!(w.deadline(), Some(t0 + ACTIVATE_WAIT));
    }

    #[test]
    fn a_window_that_disconnects_while_awaited_is_not_dropped_later() {
        let t0 = Instant::now();
        let mut w = ActivateWait::default();
        w.on_open(1, t0);
        w.on_client_gone(1);
        assert_eq!(w.on_tick(t0 + ACTIVATE_WAIT * 2), None);
    }
}
