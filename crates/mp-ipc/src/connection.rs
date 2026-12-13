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
//! - **Within a frame** a peer has [`FRAME_DEADLINE`] from the frame's first byte to its last.
//!
//! [`read_loop`] runs that policy over a reader; [`Watchdog`] enforces the handshake deadline and
//! [`FrameDeadline`] the frame deadline on a blocking read, by calling a shutdown function. So a
//! peer that never handshakes, sends garbage forever, or stops halfway through a frame holds a
//! connection slot and a thread for a bounded time only.

use std::io::Read;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;

use crate::framing::{read_message, DecodeErrorPolicy, FrameError, ReadAction, HEADER_LEN};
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

/// Time a peer has to finish a frame once its first byte has arrived.
///
/// A 1 MiB frame crosses a local pipe in milliseconds, so only a stalled or hostile peer comes
/// close. Idle time between frames is not limited: a settings window may sit open for hours.
pub const FRAME_DEADLINE: Duration = Duration::from_secs(5);

/// A reader that ends the connection when a frame starts but does not finish in time.
///
/// [`Watchdog`] bounds the handshake only. After it, a peer that sends a header (or part of one)
/// and then goes silent would block [`read_loop`] forever and hold a connection slot. This
/// adapter follows the frame layout (`u32` little-endian length, then that many body bytes) in
/// the bytes passing through it. When a frame's first byte arrives it starts a timer, and when the
/// frame's last byte arrives it stops it. If the timer runs out first, a helper thread calls
/// `shutdown`, which must make the blocked read return, exactly as for [`Watchdog`].
///
/// It does not validate anything: an oversized length is rejected by
/// [`read_message`] without reading the body, and the connection then ends anyway. Dropping the
/// reader stops the helper thread.
#[derive(Debug)]
pub struct FrameDeadline<R> {
    inner: R,
    events: Sender<FrameEvent>,
    /// Header bytes seen for the current frame (0 between frames).
    header: [u8; HEADER_LEN],
    header_len: usize,
    /// Body bytes still to come once the header is complete.
    body_left: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameEvent {
    Started,
    Finished,
}

impl<R: Read> FrameDeadline<R> {
    /// Wraps `inner` and starts the helper thread.
    pub fn new(
        inner: R,
        limit: Duration,
        shutdown: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<FrameEvent>();
        std::thread::Builder::new()
            .name("ipc-frame-deadline".into())
            .spawn(move || {
                // Between frames: wait as long as it takes. In a frame: wait until the deadline.
                while let Ok(event) = rx.recv() {
                    if event != FrameEvent::Started {
                        continue;
                    }
                    let deadline = Instant::now() + limit;
                    loop {
                        let left = deadline.saturating_duration_since(Instant::now());
                        match rx.recv_timeout(left) {
                            Ok(FrameEvent::Finished) => break,
                            Ok(FrameEvent::Started) => {}
                            Err(RecvTimeoutError::Timeout) => {
                                shutdown();
                                return;
                            }
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
            })?;
        Ok(FrameDeadline {
            inner,
            events: tx,
            header: [0; HEADER_LEN],
            header_len: 0,
            body_left: 0,
        })
    }

    /// The wrapped reader.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// Advances the frame tracker over bytes that were just read.
    fn track(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.header_len < HEADER_LEN {
                if self.header_len == 0 {
                    let _ = self.events.send(FrameEvent::Started);
                }
                let take = (HEADER_LEN - self.header_len).min(bytes.len());
                self.header[self.header_len..self.header_len + take]
                    .copy_from_slice(&bytes[..take]);
                self.header_len += take;
                bytes = &bytes[take..];
                if self.header_len == HEADER_LEN {
                    self.body_left = u64::from(u32::from_le_bytes(self.header));
                }
            } else {
                // `body_left` fits in a u32, so the cast cannot truncate a usize-sized slice.
                let take = (self.body_left.min(bytes.len() as u64)) as usize;
                self.body_left -= take as u64;
                bytes = &bytes[take..];
            }
            if self.header_len == HEADER_LEN && self.body_left == 0 {
                self.header_len = 0;
                let _ = self.events.send(FrameEvent::Finished);
            }
        }
    }
}

impl<R: Read> Read for FrameDeadline<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.track(&buf[..n]);
        Ok(n)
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

    /// A `FrameDeadline` over `data` whose shutdown sends on the returned channel.
    fn deadline_over(
        data: Vec<u8>,
        limit: Duration,
    ) -> (FrameDeadline<Cursor<Vec<u8>>>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let r = FrameDeadline::new(Cursor::new(data), limit, move || {
            let _ = tx.send(());
        })
        .unwrap();
        (r, rx)
    }

    #[test]
    fn a_frame_left_unfinished_fires_the_frame_deadline() {
        let full = stream(&[Some(hello())]).into_inner();
        // Part of the header; the header and part of the body; all but the last byte.
        for cut in [2, HEADER_LEN + 3, full.len() - 1] {
            let (mut r, fired) = deadline_over(full[..cut].to_vec(), Duration::from_millis(20));
            let start = Instant::now();
            let mut buf = vec![0; full.len()];
            assert_eq!(r.read(&mut buf).unwrap(), cut);
            fired.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(start.elapsed() >= Duration::from_millis(20), "cut {cut}");
        }
    }

    #[test]
    fn whole_frames_and_idle_time_between_them_never_fire() {
        let mut data = stream(&[Some(hello()), None, Some(paused())]).into_inner();
        data.extend_from_slice(&0u32.to_le_bytes()); // an empty frame: header only
        for chunk in [1, 3, 7, data.len()] {
            let (mut r, fired) = deadline_over(data.clone(), Duration::from_millis(20));
            let mut buf = vec![0; chunk];
            let mut read = 0;
            loop {
                let n = r.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                read += n;
            }
            assert_eq!(read, data.len());
            assert!(
                fired.recv_timeout(Duration::from_millis(100)).is_err(),
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn messages_read_through_the_frame_deadline_are_unchanged() {
        let data = stream(&[Some(hello()), Some(paused())]).into_inner();
        let (mut r, _fired) = deadline_over(data, FRAME_DEADLINE);
        assert_eq!(read_message::<UiToAgent>(&mut r).unwrap(), Some(hello()));
        assert_eq!(read_message::<UiToAgent>(&mut r).unwrap(), Some(paused()));
        assert_eq!(read_message::<UiToAgent>(&mut r).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_peer_that_stalls_mid_frame_is_disconnected() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;

        let (mut peer, ours) = UnixStream::pair().unwrap();
        let shutter = ours.try_clone().unwrap();
        let mut reader = FrameDeadline::new(ours, Duration::from_millis(50), move || {
            let _ = shutter.shutdown(std::net::Shutdown::Both);
        })
        .unwrap();
        let mut frames = stream(&[Some(hello())]).into_inner();
        frames.extend_from_slice(&stream(&[Some(paused())]).into_inner()[..HEADER_LEN + 1]);
        peer.write_all(&frames).unwrap();

        let mut got = Vec::new();
        let start = Instant::now();
        let reason = read_loop::<UiToAgent>(
            &mut reader,
            |m| {
                got.push(m);
                true
            },
            || {},
            |_, _| {},
        );
        assert_eq!(got, vec![hello()]);
        assert_eq!(reason, Reason::Fatal);
        assert!(start.elapsed() >= Duration::from_millis(50));
        drop(peer);
    }
}
