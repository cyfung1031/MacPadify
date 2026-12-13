//! Per-connection protocol state for both ends of the pipe (review IPC-04).
//!
//! [`DecodeErrorPolicy`] only knows whether the byte stream is still at a frame boundary. That is
//! codec state. This module adds session state on top of it:
//!
//! - **Before the handshake** (UI: a matching [`UiToAgent::Hello`]; agent's reply: a matching
//!   [`AgentToUi::Welcome`]) a peer gets [`HANDSHAKE_INVALID_BUDGET`] invalid frames or refused
//!   messages in total, and [`HANDSHAKE_DEADLINE`] to complete the handshake. The documented
//!   exceptions ([`UiToAgent::OpenSettings`] from the one-shot launcher, and the agent's
//!   [`AgentToUi::Error`] reply to a mismatched `Hello`) are delivered without using the budget.
//! - **After the handshake** recoverable decode errors are skipped, but at most
//!   [`MAX_CONSECUTIVE_ERRORS`] in a row; any valid message resets the count. A mismatched
//!   handshake message closes the session again.
//! - Every fatal stream error ends the connection.
//!
//! [`read_loop`] runs that policy over a reader; [`Watchdog`] enforces the deadline on a blocking
//! read by calling a shutdown function. Both ends use them, so a peer that never handshakes, or
//! that sends garbage forever, holds a connection slot and a thread for a bounded time only.

use std::io::Read;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::framing::{read_message, DecodeErrorPolicy, FrameError, ReadAction};
use crate::protocol::{AgentToUi, UiToAgent, PROTOCOL_VERSION};

/// Time a new connection has to complete the handshake.
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(5);

/// Invalid frames plus refused messages tolerated before the handshake. The next one ends the
/// connection.
pub const HANDSHAKE_INVALID_BUDGET: u32 = 3;

/// Recoverable decode errors tolerated in a row after the handshake. The next one ends the
/// connection. A valid message resets the count.
pub const MAX_CONSECUTIVE_ERRORS: u32 = 16;

/// What a received message means for the handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handshake {
    /// Completes the handshake: the exact protocol version.
    Complete,
    /// A handshake message with the wrong version. Delivered (so the receiver can answer it),
    /// counted against the budget, and closes an established session.
    Mismatch,
    /// Allowed before the handshake without using the budget (the documented exceptions).
    Exempt,
    /// Needs an established session. Before the handshake it is delivered (the receiver refuses
    /// it) and counted against the budget.
    Session,
}

/// Classifies messages for [`ConnectionPolicy`].
pub trait Classify {
    /// What this message means for the handshake.
    fn handshake(&self) -> Handshake;
}

impl Classify for UiToAgent {
    fn handshake(&self) -> Handshake {
        match self {
            UiToAgent::Hello { protocol, .. } if *protocol == PROTOCOL_VERSION => {
                Handshake::Complete
            }
            UiToAgent::Hello { .. } => Handshake::Mismatch,
            UiToAgent::OpenSettings => Handshake::Exempt,
            _ => Handshake::Session,
        }
    }
}

impl Classify for AgentToUi {
    fn handshake(&self) -> Handshake {
        match self {
            AgentToUi::Welcome { protocol, .. } if *protocol == PROTOCOL_VERSION => {
                Handshake::Complete
            }
            AgentToUi::Welcome { .. } => Handshake::Mismatch,
            // The agent's answer to a refused or mismatched Hello: the UI shows it.
            AgentToUi::Error { .. } => Handshake::Exempt,
            _ => Handshake::Session,
        }
    }
}

/// What the read loop does with one read result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Hand the message to the receiver.
    Deliver,
    /// Skip a recoverable decode error. `Some(n)`: log it, the `n`-th of its kind.
    Skip(Option<u64>),
    /// End the connection.
    Disconnect(Reason),
}

/// Why a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The peer closed the stream at a frame boundary.
    Closed,
    /// A fatal stream error (I/O, truncated, oversized).
    Fatal,
    /// Too many invalid frames or refused messages before the handshake.
    HandshakeBudget,
    /// Too many recoverable decode errors in a row after the handshake.
    ConsecutiveErrors,
    /// The receiver stopped taking messages.
    ReceiverGone,
}

/// Session state of one connection. No allocation.
#[derive(Debug, Default)]
pub struct ConnectionPolicy {
    established: bool,
    invalid_before_handshake: u32,
    consecutive_errors: u32,
    decode: DecodeErrorPolicy,
}

impl ConnectionPolicy {
    /// Whether the handshake has completed (and not been closed by a mismatch since).
    pub fn established(&self) -> bool {
        self.established
    }

    /// Decides what to do with a valid message classified as `kind`.
    pub fn on_message(&mut self, kind: Handshake) -> Verdict {
        self.consecutive_errors = 0;
        match kind {
            Handshake::Complete => {
                self.established = true;
                Verdict::Deliver
            }
            Handshake::Exempt => Verdict::Deliver,
            Handshake::Session if self.established => Verdict::Deliver,
            Handshake::Mismatch | Handshake::Session => {
                self.established = false;
                self.spend().map_or(Verdict::Deliver, Verdict::Disconnect)
            }
        }
    }

    /// Decides what to do after a failed read.
    pub fn on_error(&mut self, err: &FrameError) -> Verdict {
        let log = match self.decode.on_error(err) {
            ReadAction::Stop => return Verdict::Disconnect(Reason::Fatal),
            ReadAction::Continue(log) => log,
        };
        if !self.established {
            return self.spend().map_or(Verdict::Skip(log), Verdict::Disconnect);
        }
        self.consecutive_errors = self.consecutive_errors.saturating_add(1);
        if self.consecutive_errors > MAX_CONSECUTIVE_ERRORS {
            return Verdict::Disconnect(Reason::ConsecutiveErrors);
        }
        Verdict::Skip(log)
    }

    /// Uses one unit of the pre-handshake budget; `Some` when it is exhausted.
    fn spend(&mut self) -> Option<Reason> {
        self.invalid_before_handshake = self.invalid_before_handshake.saturating_add(1);
        (self.invalid_before_handshake > HANDSHAKE_INVALID_BUDGET)
            .then_some(Reason::HandshakeBudget)
    }
}

/// Reads messages until the connection should end, and says why.
///
/// `deliver` receives each message the policy delivers; returning `false` stops the loop
/// ([`Reason::ReceiverGone`]). `on_handshake` runs once, when the handshake first completes (to
/// stop a [`Watchdog`]). `on_skip` receives skipped decode errors that should be logged.
pub fn read_loop<T: DeserializeOwned + Classify>(
    r: &mut impl Read,
    mut deliver: impl FnMut(T) -> bool,
    mut on_handshake: impl FnMut(),
    mut on_skip: impl FnMut(&FrameError, u64),
) -> Reason {
    let mut policy = ConnectionPolicy::default();
    let mut handshaken = false;
    loop {
        let verdict = match read_message::<T>(r) {
            Ok(None) => return Reason::Closed,
            Ok(Some(msg)) => match policy.on_message(msg.handshake()) {
                Verdict::Deliver => {
                    if policy.established() && !handshaken {
                        handshaken = true;
                        on_handshake();
                    }
                    if !deliver(msg) {
                        return Reason::ReceiverGone;
                    }
                    continue;
                }
                v => v,
            },
            Err(e) => match policy.on_error(&e) {
                Verdict::Skip(Some(n)) => {
                    on_skip(&e, n);
                    continue;
                }
                v => v,
            },
        };
        match verdict {
            Verdict::Disconnect(reason) => return reason,
            Verdict::Deliver | Verdict::Skip(_) => {}
        }
    }
}

/// Ends a connection that has not completed its handshake within a deadline.
///
/// Reads block, so the loop cannot check a clock itself. The watchdog thread waits for the
/// deadline and then calls `shutdown`, which must make the blocked read return (a Unix socket's
/// `shutdown`, a named pipe's `CancelSynchronousIo`/`DisconnectNamedPipe`). Calling
/// [`Watchdog::disarm`] or dropping the watchdog before the deadline cancels it.
#[derive(Debug)]
pub struct Watchdog {
    disarm: Sender<()>,
}

impl Watchdog {
    /// Starts the watchdog thread.
    pub fn arm(
        deadline: Duration,
        shutdown: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("ipc-handshake-watchdog".into())
            .spawn(move || {
                if rx.recv_timeout(deadline) == Err(RecvTimeoutError::Timeout) {
                    shutdown();
                }
            })?;
        Ok(Watchdog { disarm: tx })
    }

    /// Cancels the deadline.
    pub fn disarm(&self) {
        let _ = self.disarm.send(());
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;
    use crate::framing::write_message;

    fn hello() -> UiToAgent {
        UiToAgent::Hello {
            protocol: PROTOCOL_VERSION,
            window: true,
        }
    }

    fn bad_hello() -> UiToAgent {
        UiToAgent::Hello {
            protocol: PROTOCOL_VERSION + 1,
            window: true,
        }
    }

    fn paused() -> UiToAgent {
        UiToAgent::SetPaused { paused: true }
    }

    /// A stream of frames: `Some(msg)` a message, `None` an invalid JSON body.
    fn stream(frames: &[Option<UiToAgent>]) -> Cursor<Vec<u8>> {
        let mut buf = Vec::new();
        for f in frames {
            match f {
                Some(m) => write_message(&mut buf, m).unwrap(),
                None => {
                    buf.extend_from_slice(&5u32.to_le_bytes());
                    buf.extend_from_slice(b"{bad}");
                }
            }
        }
        Cursor::new(buf)
    }

    /// Runs the loop; returns the delivered messages, the handshake count and the reason.
    fn run(frames: &[Option<UiToAgent>]) -> (Vec<UiToAgent>, u32, Reason) {
        let mut got = Vec::new();
        let mut handshakes = 0;
        let reason = read_loop::<UiToAgent>(
            &mut stream(frames),
            |m| {
                got.push(m);
                true
            },
            || handshakes += 1,
            |_, _| {},
        );
        (got, handshakes, reason)
    }

    #[test]
    fn a_session_delivers_everything_and_ends_when_the_peer_closes() {
        let (got, handshakes, reason) =
            run(&[Some(hello()), Some(paused()), Some(UiToAgent::Quit)]);
        assert_eq!(got, vec![hello(), paused(), UiToAgent::Quit]);
        assert_eq!(handshakes, 1);
        assert_eq!(reason, Reason::Closed);
    }

    #[test]
    fn garbage_before_the_handshake_is_cut_off_after_the_budget() {
        let frames = vec![None; HANDSHAKE_INVALID_BUDGET as usize + 1];
        let mut frames = frames;
        frames.push(Some(hello()));
        let (got, handshakes, reason) = run(&frames);
        assert!(got.is_empty(), "the late Hello is never read");
        assert_eq!(handshakes, 0);
        assert_eq!(reason, Reason::HandshakeBudget);
    }

    #[test]
    fn invalid_frames_within_the_budget_still_allow_a_handshake() {
        let mut frames = vec![None; HANDSHAKE_INVALID_BUDGET as usize];
        frames.push(Some(hello()));
        frames.push(Some(paused()));
        let (got, handshakes, reason) = run(&frames);
        assert_eq!(got, vec![hello(), paused()]);
        assert_eq!(handshakes, 1);
        assert_eq!(reason, Reason::Closed);
    }

    #[test]
    fn commands_and_mismatched_hellos_before_the_handshake_use_the_budget() {
        // Delivered so the agent can refuse them with an error, but the connection ends once the
        // budget is spent: a mismatched client cannot keep sending commands forever.
        let frames: Vec<_> = (0..10)
            .map(|k| Some(if k % 2 == 0 { bad_hello() } else { paused() }))
            .collect();
        let (got, handshakes, reason) = run(&frames);
        assert_eq!(got.len(), HANDSHAKE_INVALID_BUDGET as usize);
        assert_eq!(handshakes, 0);
        assert_eq!(reason, Reason::HandshakeBudget);
    }

    #[test]
    fn the_one_shot_launcher_exception_does_not_use_the_budget() {
        let frames = vec![Some(UiToAgent::OpenSettings); 10];
        let (got, handshakes, reason) = run(&frames);
        assert_eq!(got.len(), 10);
        assert_eq!(handshakes, 0);
        assert_eq!(reason, Reason::Closed);
    }

    #[test]
    fn consecutive_errors_after_the_handshake_are_bounded() {
        let mut frames = vec![Some(hello())];
        frames.extend(vec![None; MAX_CONSECUTIVE_ERRORS as usize + 1]);
        frames.push(Some(paused()));
        let (got, _, reason) = run(&frames);
        assert_eq!(got, vec![hello()]);
        assert_eq!(reason, Reason::ConsecutiveErrors);
    }

    #[test]
    fn a_valid_message_resets_the_consecutive_error_count() {
        let mut frames = vec![Some(hello())];
        for _ in 0..5 {
            frames.extend(vec![None; MAX_CONSECUTIVE_ERRORS as usize]);
            frames.push(Some(paused()));
        }
        let (got, _, reason) = run(&frames);
        assert_eq!(got.len(), 6);
        assert_eq!(reason, Reason::Closed);
    }

    #[test]
    fn a_mismatched_hello_closes_an_established_session_again() {
        let mut frames = vec![Some(hello()), Some(bad_hello())];
        frames.extend(vec![Some(paused()); HANDSHAKE_INVALID_BUDGET as usize + 1]);
        let (got, handshakes, reason) = run(&frames);
        // Hello, the bad Hello and paused up to the budget (the bad Hello used one unit).
        assert_eq!(got.len(), 2 + HANDSHAKE_INVALID_BUDGET as usize - 1);
        assert_eq!(handshakes, 1);
        assert_eq!(reason, Reason::HandshakeBudget);
    }

    #[test]
    fn a_fatal_error_ends_the_connection() {
        let mut s = stream(&[Some(hello())]).into_inner();
        s.extend_from_slice(&3u32.to_le_bytes());
        s.push(b'{');
        let reason = read_loop::<UiToAgent>(&mut Cursor::new(s), |_| true, || {}, |_, _| {});
        assert_eq!(reason, Reason::Fatal);
    }

    #[test]
    fn the_loop_stops_when_the_receiver_is_gone() {
        let reason = read_loop::<UiToAgent>(
            &mut stream(&[Some(hello()), Some(paused())]),
            |_| false,
            || {},
            |_, _| {},
        );
        assert_eq!(reason, Reason::ReceiverGone);
    }

    #[test]
    fn skipped_errors_are_logged_at_powers_of_two() {
        let mut frames = vec![Some(hello())];
        frames.extend(vec![None; 8]);
        let mut logged = Vec::new();
        read_loop::<UiToAgent>(&mut stream(&frames), |_| true, || {}, |_, n| logged.push(n));
        assert_eq!(logged, vec![1, 2, 4, 8]);
    }

    #[test]
    fn the_agent_reply_side_classifies_welcome_and_error() {
        let state = Box::new(crate::protocol::AgentState {
            settings: mp_config::Settings::default(),
            warnings: Vec::new(),
            devices: Vec::new(),
            status: crate::protocol::AgentStatus::default(),
            capabilities: crate::protocol::Capabilities::default(),
        });
        let ok = AgentToUi::Welcome {
            protocol: PROTOCOL_VERSION,
            state: state.clone(),
        };
        let bad = AgentToUi::Welcome {
            protocol: PROTOCOL_VERSION + 1,
            state,
        };
        let err = AgentToUi::Error {
            message_id: "err-protocol-mismatch".into(),
            detail: String::new(),
        };
        assert_eq!(ok.handshake(), Handshake::Complete);
        assert_eq!(bad.handshake(), Handshake::Mismatch);
        assert_eq!(err.handshake(), Handshake::Exempt);
    }

    #[test]
    fn the_watchdog_fires_after_the_deadline() {
        let fired = Arc::new(AtomicBool::new(false));
        let f = fired.clone();
        let (tx, rx) = mpsc::channel();
        let start = Instant::now();
        let _w = Watchdog::arm(Duration::from_millis(20), move || {
            f.store(true, Ordering::SeqCst);
            tx.send(()).unwrap();
        })
        .unwrap();
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(fired.load(Ordering::SeqCst));
        assert!(start.elapsed() >= Duration::from_millis(20));
    }

    #[test]
    fn a_disarmed_or_dropped_watchdog_never_fires() {
        for drop_it in [false, true] {
            let (tx, rx) = mpsc::channel::<()>();
            let w = Watchdog::arm(Duration::from_millis(50), move || tx.send(()).unwrap()).unwrap();
            if drop_it {
                drop(w);
            } else {
                w.disarm();
            }
            assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        }
    }
}
