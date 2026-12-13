//! Per-connection IPC session state (review IPC-03).
//!
//! A connection must complete a `Hello` with the exact protocol version before any command
//! that reads state or changes anything is accepted. The one exception is `OpenSettings`: the
//! one-shot launcher (`macpadify` started a second time) sends it alone. A mismatched `Hello`
//! leaves the session closed and is not a settings window.

use mp_ipc::{UiToAgent, PROTOCOL_VERSION};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    /// A `Hello` with the agent's protocol version was received.
    established: bool,
}

/// What the agent does with a message on this session.
#[derive(Debug, PartialEq, Eq)]
pub enum Gate {
    /// Process it.
    Accept,
    /// Refuse it: the session has no valid `Hello` yet.
    NeedsHello,
}

impl Session {
    /// Records a `Hello`. Returns whether its protocol version matched.
    pub fn hello(&mut self, protocol: u32) -> bool {
        // A later mismatched Hello closes an established session again.
        self.established = protocol == PROTOCOL_VERSION;
        self.established
    }

    /// A valid `Hello` was received: the connection may read state, including broadcasts.
    pub fn established(&self) -> bool {
        self.established
    }

    /// Whether `msg` may be processed now. `Hello` itself is always processed.
    pub fn admit(&self, msg: &UiToAgent) -> Gate {
        match msg {
            UiToAgent::Hello { .. } | UiToAgent::OpenSettings => Gate::Accept,
            _ if self.established => Gate::Accept,
            _ => Gate::NeedsHello,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mutating() -> Vec<UiToAgent> {
        vec![
            UiToAgent::SetSettings {
                settings: Box::default(),
                seq: None,
            },
            UiToAgent::SetPaused { paused: true },
            UiToAgent::SetWorkWithAdminApps { enabled: true },
            UiToAgent::SubscribeFrames { enabled: true },
            UiToAgent::Quit,
        ]
    }

    #[test]
    fn nothing_but_hello_and_open_settings_before_a_valid_hello() {
        let s = Session::default();
        for m in mutating() {
            assert_eq!(s.admit(&m), Gate::NeedsHello, "{m:?}");
        }
        assert_eq!(s.admit(&UiToAgent::OpenSettings), Gate::Accept);
    }

    #[test]
    fn mismatched_hello_does_not_open_the_session() {
        let mut s = Session::default();
        assert!(!s.hello(PROTOCOL_VERSION + 1));
        for m in mutating() {
            assert_eq!(s.admit(&m), Gate::NeedsHello, "{m:?}");
        }
    }

    #[test]
    fn valid_hello_opens_it_and_a_later_mismatch_closes_it() {
        let mut s = Session::default();
        assert!(s.hello(PROTOCOL_VERSION));
        for m in mutating() {
            assert_eq!(s.admit(&m), Gate::Accept, "{m:?}");
        }
        assert!(!s.hello(0));
        assert_eq!(s.admit(&UiToAgent::Quit), Gate::NeedsHello);
    }
}
