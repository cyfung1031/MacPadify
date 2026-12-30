//! Length-prefixed JSON frames: `u32 little-endian length` followed by that many bytes of UTF-8
//! JSON. Transport-agnostic: works on any `Read` / `Write` (named pipe, Unix socket, buffer).
//!
//! Stream rules (what callers may rely on):
//! - [`read_message`] returns `Ok(None)` only when the stream ends exactly on a frame boundary.
//!   EOF anywhere inside a header or body is [`FrameError::Truncated`].
//! - Length is checked before the body is read. A length above [`MAX_MESSAGE_BYTES`] is rejected
//!   without reading the body and without allocating for it; the body is then unread, so the
//!   stream is out of sync and the connection must be closed. A length of `0` is rejected too
//!   ([`FrameError::Empty`]), but it has no body, so the stream stays aligned and the next frame
//!   can be read.
//! - Writing never buffers more than [`MAX_MESSAGE_BYTES`] of body: serialization stops as soon
//!   as the limit is passed.
//! - The limit bounds one message, not a connection: a peer that sends a valid header and then
//!   stalls blocks the reader. [`crate::FrameDeadline`] bounds that wait; the handshake deadline is
//!   [`crate::Watchdog`]'s.
//! - The body buffer grows only with bytes actually received, never by the peer's claimed length.
//! - Partial reads and writes, and `ErrorKind::Interrupted`, are retried internally.
//! - `ErrorKind::WouldBlock` is not retried: it surfaces as [`FrameError::Io`]. A partly read
//!   frame cannot be resumed, so the stream must be blocking (or read with a timeout that is
//!   treated as fatal).
//! - [`FrameError::is_recoverable`] tells whether the next frame can still be read.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::Serialize;

/// Hard cap on a frame body, in bytes (1 MiB, ARCHITECTURE.md §8). A full `Settings` is a few KB;
/// frames and gesture entries are tiny.
pub const MAX_MESSAGE_BYTES: u32 = 1 << 20;

/// Size of the length prefix in bytes.
pub const HEADER_LEN: usize = 4;

/// Errors from reading or writing one frame.
///
/// Marked `#[non_exhaustive]`: match with a wildcard arm so new variants are not breaking.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FrameError {
    /// The underlying stream failed. Fatal: the stream position is unknown.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    /// The body was read in full but is not a valid message: malformed JSON, invalid UTF-8,
    /// trailing bytes, a wrong field type, or an unknown `type` tag (a newer peer).
    /// Recoverable: the next frame starts where this one ended.
    #[error("invalid message body: {0}")]
    Json(#[from] serde_json::Error),
    /// A frame with a zero length. JSON bodies are never empty. Recoverable: only the header
    /// was consumed.
    #[error("zero-length frame")]
    Empty,
    /// The declared (read) or serialized (write) body length exceeds [`MAX_MESSAGE_BYTES`].
    /// Fatal on read: the body was not consumed.
    #[error("message of {len} bytes exceeds the {limit}-byte limit")]
    TooLarge {
        /// Declared or serialized body length in bytes.
        len: usize,
        /// The limit, [`MAX_MESSAGE_BYTES`].
        limit: usize,
    },
    /// The stream ended after `received` bytes of a header or body that needed `expected`.
    /// Fatal.
    #[error("stream ended after {received} of {expected} bytes")]
    Truncated {
        /// Bytes the header or body required.
        expected: usize,
        /// Bytes actually received before EOF.
        received: usize,
    },
}

impl FrameError {
    /// `true` when the stream is still at a frame boundary, so the next
    /// [`read_message`] call can read the following frame. Only a body that was consumed in full
    /// and then rejected ([`Json`](Self::Json)) or a zero-length header ([`Empty`](Self::Empty))
    /// qualify. Callers should close the connection on any other error.
    ///
    /// Conservative for [`TooLarge`](Self::TooLarge) from [`write_message`]: nothing was written,
    /// so the stream is intact, but the variant is reported as fatal because it is also what a
    /// read returns for an oversized header. New variants default to fatal.
    pub fn is_recoverable(&self) -> bool {
        matches!(self, FrameError::Json(_) | FrameError::Empty)
    }
}

/// What a read loop does after a failed [`read_message`] call. Produced by
/// [`DecodeErrorPolicy::on_error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadAction {
    /// Recoverable: read the next frame. `Some(n)` means this error is the `n`-th of its kind on the
    /// connection and should be logged. `None` means the occurrence is rate-limited.
    Continue(Option<u64>),
    /// The stream is unusable or its position is unknown: end the connection.
    Stop,
}

/// Per-connection policy for failed reads. A recoverable error is counted per kind and logged at
/// occurrences 1, 2, 4, 8, ..., so a peer that keeps sending bad frames cannot flood the log. Every
/// fatal error stops the loop. Two counters, no allocation.
#[derive(Debug, Default)]
pub struct DecodeErrorPolicy {
    json: u64,
    empty: u64,
}

impl DecodeErrorPolicy {
    /// Decides what to do after `err`. Recoverable errors ([`FrameError::is_recoverable`]) continue,
    /// everything else stops. Counters saturate, so the policy never panics.
    pub fn on_error(&mut self, err: &FrameError) -> ReadAction {
        let count = match err {
            FrameError::Json(_) => &mut self.json,
            FrameError::Empty => &mut self.empty,
            _ => return ReadAction::Stop,
        };
        *count = count.saturating_add(1);
        ReadAction::Continue(count.is_power_of_two().then_some(*count))
    }
}

/// Serializes `msg` as one frame and writes it with a single `write_all`, then flushes.
///
/// Nothing is written if the body exceeds [`MAX_MESSAGE_BYTES`], and serialization stops as soon
/// as it does, so a huge value costs at most the limit in memory (`TooLarge.len` is then the
/// limit + 1, not the full size). An I/O error may leave a partial frame on the stream, so the
/// connection must then be closed.
pub fn write_message<T: Serialize>(w: &mut impl Write, msg: &T) -> Result<(), FrameError> {
    // Reserve the header, serialize the body after it, then patch the length in place:
    // one allocation and one write call per message.
    let limit = MAX_MESSAGE_BYTES as usize;
    let mut buf = Vec::with_capacity(HEADER_LEN + 128);
    buf.extend_from_slice(&[0u8; HEADER_LEN]);
    let mut capped = Capped {
        buf: &mut buf,
        room: limit + 1,
    };
    if let Err(e) = serde_json::to_writer(&mut capped, msg) {
        if capped.room > 0 || !e.is_io() {
            return Err(e.into());
        }
    }
    let body_len = buf.len() - HEADER_LEN;
    if body_len > limit {
        return Err(FrameError::TooLarge {
            len: body_len,
            limit,
        });
    }
    // Checked above: body_len <= MAX_MESSAGE_BYTES, which fits in u32.
    let len = body_len as u32;
    buf[..HEADER_LEN].copy_from_slice(&len.to_le_bytes());
    w.write_all(&buf)?;
    w.flush()?;
    Ok(())
}

/// Appends to `buf` until `room` bytes have been taken, then fails: bounds serialization.
struct Capped<'a> {
    buf: &'a mut Vec<u8>,
    room: usize,
}

impl Write for Capped<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.room == 0 {
            return Err(io::Error::other("message exceeds the frame limit"));
        }
        let n = data.len().min(self.room);
        self.buf.extend_from_slice(&data[..n]);
        self.room -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads one frame and deserializes its body.
///
/// Returns `Ok(None)` on clean EOF at a frame boundary (the peer closed the connection). See the
/// module docs for the error rules.
pub fn read_message<T: DeserializeOwned>(r: &mut impl Read) -> Result<Option<T>, FrameError> {
    let mut header = [0u8; HEADER_LEN];
    match read_full(r, &mut header)? {
        0 => return Ok(None),
        HEADER_LEN => {}
        received => {
            return Err(FrameError::Truncated {
                expected: HEADER_LEN,
                received,
            })
        }
    }
    let len = u32::from_le_bytes(header);
    let limit = MAX_MESSAGE_BYTES as usize;
    if len == 0 {
        return Err(FrameError::Empty);
    }
    if len > MAX_MESSAGE_BYTES {
        return Err(FrameError::TooLarge {
            len: len as usize,
            limit,
        });
    }
    let body = read_body(r, len)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Reads exactly `len` body bytes, or reports `Truncated` if the stream ends first.
///
/// The buffer starts empty and grows only as bytes arrive, so a peer that claims a large length
/// and then sends little costs memory proportional to what it sent, not to what it claimed.
fn read_body(r: &mut impl Read, len: u32) -> Result<Vec<u8>, FrameError> {
    let expected = len as usize;
    let mut body = Vec::new();
    let received = r.by_ref().take(u64::from(len)).read_to_end(&mut body)?;
    if received != expected {
        return Err(FrameError::Truncated { expected, received });
    }
    Ok(body)
}

/// Fills `buf` as far as the stream allows. Returns the bytes read; short only at EOF.
/// Unlike `read_exact`, it reports how much arrived before EOF.
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::*;
    use serde_json::{json, Value};

    /// A reader that yields at most one byte per `read` call and can inject `Interrupted`.
    struct Trickle<'a> {
        data: &'a [u8],
        pos: usize,
        interrupt_every: usize,
        calls: usize,
    }

    impl<'a> Trickle<'a> {
        fn new(data: &'a [u8]) -> Self {
            Trickle {
                data,
                pos: 0,
                interrupt_every: 0,
                calls: 0,
            }
        }
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            if matches!(self.calls.checked_rem(self.interrupt_every), Some(0)) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if self.pos == self.data.len() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.data[self.pos];
            self.pos += 1;
            Ok(1)
        }
    }

    /// A writer that accepts at most one byte per call and records everything written.
    struct TrickleWriter {
        out: Vec<u8>,
        interrupt_every: usize,
        calls: usize,
    }

    impl Write for TrickleWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            if matches!(self.calls.checked_rem(self.interrupt_every), Some(0)) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if buf.is_empty() {
                return Ok(0);
            }
            self.out.push(buf[0]);
            Ok(1)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Deterministic xorshift64* PRNG. No external dependency; fixed seeds keep failures
    /// reproducible.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next_u64() % n as u64) as usize
        }

        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.next_u64() as u8).collect()
        }
    }

    fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
        let mut buf = Vec::new();
        write_message(&mut buf, msg).unwrap();
        buf
    }

    /// A frame with a raw body, bypassing `write_message`.
    fn raw_frame(body: &[u8]) -> Vec<u8> {
        let mut f = (body.len() as u32).to_le_bytes().to_vec();
        f.extend_from_slice(body);
        f
    }

    fn header(len: u32) -> [u8; 4] {
        len.to_le_bytes()
    }

    /// Every `UiToAgent` variant with non-default field values.
    fn all_ui_messages() -> Vec<UiToAgent> {
        let settings = mp_config::Settings::default();
        vec![
            UiToAgent::Hello {
                protocol: PROTOCOL_VERSION,
                window: true,
            },
            UiToAgent::Activated { token: 42 },
            UiToAgent::SetSettings {
                settings: Box::new(settings),
                seq: Some(42),
            },
            UiToAgent::SubscribeFrames { enabled: true },
            UiToAgent::SubscribeGestures { enabled: false },
            UiToAgent::SetSandbox {
                enabled: true,
                perform_system_actions: false,
            },
            UiToAgent::SetPaused { paused: true },
            UiToAgent::SetWorkWithAdminApps { enabled: true },
            UiToAgent::Record {
                enabled: true,
                note: "two fingers, \"quoted\"\nnewline ✓".into(),
                device: Some(mp_core::DeviceId(7)),
            },
            UiToAgent::ClaimAutostart { id: 3 },
            UiToAgent::RetrySettings,
            UiToAgent::ResetSettings,
            UiToAgent::ChooseSetup {
                preset: mp_config::Preset::DragOnly,
                mac_feel: true,
            },
            UiToAgent::OpenLogsFolder,
            UiToAgent::OpenSettings,
            UiToAgent::Quit,
        ]
    }

    /// Every `AgentToUi` variant with non-default field values.
    fn all_agent_messages() -> Vec<AgentToUi> {
        let device = mp_core::DeviceInfo::mock();
        let settings = mp_config::Settings::default();
        let frame = mp_core::Frame {
            device: mp_core::DeviceId(7),
            t: mp_core::Micros(123_456),
            contacts: mp_core::Contacts::new(),
            button: true,
        };
        let state = AgentState {
            settings: settings.clone(),
            warnings: vec![mp_config::Warning {
                key: "a.b".into(),
                message_id: "warn-x".into(),
            }],
            devices: vec![device.clone()],
            status: AgentStatus {
                paused: true,
                touchpad_present: true,
                elevated: false,
                hook_active: true,
                version: "0.1.0".into(),
                recording: true,
                recording_device: Some("Desk pad".into()),
                touchpad_unavailable: true,
                settings_held: true,
                setup_pending: true,
                startup_conflict: Some(StartupConflict {
                    id: 3,
                    entry: "Run entry: C:\\x.exe".into(),
                    action: Some(StartupAction::Remove),
                }),
            },
            capabilities: Capabilities {
                haptics: true,
                click_force: false,
                live_system_settings: true,
                record_device: true,
            },
        };
        vec![
            AgentToUi::Welcome {
                protocol: PROTOCOL_VERSION,
                state: Box::new(state),
            },
            AgentToUi::SettingsApplied {
                settings: Box::new(settings),
                warnings: vec![mp_config::Warning {
                    key: "k".into(),
                    message_id: "m".into(),
                }],
                reply_to: Some(42),
            },
            AgentToUi::Status {
                status: AgentStatus::default(),
            },
            AgentToUi::Devices {
                devices: vec![device],
            },
            AgentToUi::Capabilities {
                capabilities: Capabilities {
                    haptics: true,
                    ..Capabilities::default()
                },
            },
            AgentToUi::Frame { frame },
            AgentToUi::Gesture {
                entry: GestureLogEntry {
                    t_ms: u64::MAX,
                    gesture: "swipe:4:up".into(),
                    binding: Some("mission_control".into()),
                    action: None,
                    skipped_in_sandbox: true,
                },
            },
            AgentToUi::RecordingSaved {
                path: "C:\\logs\\run.mprec".into(),
                reports: Some(12),
                dropped: Some(3),
                disconnected: true,
            },
            AgentToUi::Error {
                message_id: "err-protocol-mismatch".into(),
                detail: "agent 1, ui 2".into(),
            },
            AgentToUi::Activate { token: 42 },
        ]
    }

    // ---- round trips -------------------------------------------------------------------------

    #[test]
    fn roundtrip_every_ui_to_agent_variant() {
        for msg in all_ui_messages() {
            let bytes = encode(&msg);
            let mut r = bytes.as_slice();
            assert_eq!(
                read_message::<UiToAgent>(&mut r).unwrap(),
                Some(msg.clone()),
                "{msg:?}"
            );
            assert_eq!(
                read_message::<UiToAgent>(&mut r).unwrap(),
                None,
                "{msg:?} left trailing bytes"
            );
        }
    }

    #[test]
    fn roundtrip_every_agent_to_ui_variant() {
        for msg in all_agent_messages() {
            let bytes = encode(&msg);
            let mut r = bytes.as_slice();
            assert_eq!(
                read_message::<AgentToUi>(&mut r).unwrap(),
                Some(msg.clone()),
                "{msg:?}"
            );
            assert_eq!(
                read_message::<AgentToUi>(&mut r).unwrap(),
                None,
                "{msg:?} left trailing bytes"
            );
        }
    }

    #[test]
    fn roundtrip_back_to_back_messages_in_one_buffer() {
        let mut buf = Vec::new();
        let ui = all_ui_messages();
        for m in &ui {
            write_message(&mut buf, m).unwrap();
        }
        let mut r = buf.as_slice();
        for m in &ui {
            assert_eq!(read_message::<UiToAgent>(&mut r).unwrap().as_ref(), Some(m));
        }
        assert_eq!(read_message::<UiToAgent>(&mut r).unwrap(), None);
    }

    #[test]
    fn header_is_little_endian_body_length() {
        let bytes = encode(&UiToAgent::Quit);
        let body = br#"{"type":"quit"}"#;
        assert_eq!(&bytes[..4], &(body.len() as u32).to_le_bytes());
        assert_eq!(&bytes[4..], body);
    }

    #[test]
    fn roundtrip_message_exactly_at_limit() {
        // Valid JSON padded with trailing whitespace to exactly MAX_MESSAGE_BYTES.
        let mut body = br#"{"type":"quit"}"#.to_vec();
        body.resize(MAX_MESSAGE_BYTES as usize, b' ');
        let frame = raw_frame(&body);
        let got: Option<UiToAgent> = read_message(&mut frame.as_slice()).unwrap();
        assert_eq!(got, Some(UiToAgent::Quit));
    }

    #[test]
    fn write_rejects_message_over_limit_and_writes_nothing() {
        let huge = Value::String("x".repeat(MAX_MESSAGE_BYTES as usize));
        let mut out = Vec::new();
        match write_message(&mut out, &huge) {
            Err(FrameError::TooLarge { len, limit }) => {
                assert!(len > limit);
                assert_eq!(limit, MAX_MESSAGE_BYTES as usize);
            }
            other => panic!("expected TooLarge, got {other:?}"),
        }
        assert!(
            out.is_empty(),
            "nothing may reach the stream for an oversized message"
        );
    }

    #[test]
    fn write_stops_serializing_at_the_limit() {
        // Review IPC-02: a value far larger than the limit is not serialized in full.
        let huge = Value::String("x".repeat(16 * MAX_MESSAGE_BYTES as usize));
        let mut out = Vec::new();
        match write_message(&mut out, &huge) {
            Err(FrameError::TooLarge { len, limit }) => {
                assert_eq!(limit, MAX_MESSAGE_BYTES as usize);
                assert_eq!(len, limit + 1, "stopped one byte past the limit");
            }
            other => panic!("expected TooLarge, got {other:?}"),
        }
        assert!(out.is_empty());
    }

    #[test]
    fn write_accepts_message_exactly_at_limit() {
        // A JSON string of N bytes encodes to N + 2 bytes (quotes).
        let s = "x".repeat(MAX_MESSAGE_BYTES as usize - 2);
        let mut out = Vec::new();
        write_message(&mut out, &Value::String(s)).unwrap();
        assert_eq!(out.len(), HEADER_LEN + MAX_MESSAGE_BYTES as usize);
        let back: Option<Value> = read_message(&mut out.as_slice()).unwrap();
        assert!(back.is_some());
    }

    // ---- partial reads and writes ------------------------------------------------------------

    #[test]
    fn one_byte_at_a_time_reader_decodes_every_message() {
        for msg in all_ui_messages() {
            let bytes = encode(&msg);
            let mut r = Trickle::new(&bytes);
            assert_eq!(
                read_message::<UiToAgent>(&mut r).unwrap(),
                Some(msg.clone())
            );
            assert_eq!(read_message::<UiToAgent>(&mut r).unwrap(), None);
        }
    }

    #[test]
    fn one_byte_reader_with_interrupts_still_decodes() {
        let msgs = all_agent_messages();
        let mut buf = Vec::new();
        for m in &msgs {
            write_message(&mut buf, m).unwrap();
        }
        for every in [2, 3, 5, 7] {
            let mut r = Trickle::new(&buf);
            r.interrupt_every = every;
            for m in &msgs {
                assert_eq!(
                    read_message::<AgentToUi>(&mut r).unwrap().as_ref(),
                    Some(m),
                    "interrupt_every={every}"
                );
            }
            assert_eq!(read_message::<AgentToUi>(&mut r).unwrap(), None);
        }
    }

    #[test]
    fn one_byte_writer_produces_identical_bytes() {
        for msg in all_ui_messages() {
            let expected = encode(&msg);
            let mut w = TrickleWriter {
                out: Vec::new(),
                interrupt_every: 0,
                calls: 0,
            };
            write_message(&mut w, &msg).unwrap();
            assert_eq!(w.out, expected);
        }
    }

    #[test]
    fn writer_interrupts_are_retried() {
        let msg = UiToAgent::SetPaused { paused: true };
        let mut w = TrickleWriter {
            out: Vec::new(),
            interrupt_every: 3,
            calls: 0,
        };
        write_message(&mut w, &msg).unwrap();
        assert_eq!(
            read_message::<UiToAgent>(&mut w.out.as_slice()).unwrap(),
            Some(msg)
        );
    }

    #[test]
    fn writer_io_error_is_surfaced_as_io() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe gone"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        match write_message(&mut Broken, &UiToAgent::Quit) {
            Err(FrameError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::BrokenPipe),
            other => panic!("expected Io(BrokenPipe), got {other:?}"),
        }
    }

    #[test]
    fn reader_io_error_mid_body_is_surfaced_as_io() {
        struct FailAfter(Vec<u8>);
        impl Read for FailAfter {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"));
                }
                let n = buf.len().min(self.0.len());
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0.drain(..n);
                Ok(n)
            }
        }
        let full = encode(&UiToAgent::Quit);
        let mut r = FailAfter(full[..full.len() - 3].to_vec());
        match read_message::<UiToAgent>(&mut r) {
            Err(FrameError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::ConnectionReset),
            other => panic!("expected Io(ConnectionReset), got {other:?}"),
        }
    }

    // ---- EOF and truncation ------------------------------------------------------------------

    #[test]
    fn clean_eof_on_empty_stream_is_none() {
        assert_eq!(read_message::<UiToAgent>(&mut &[0u8; 0][..]).unwrap(), None);
    }

    #[test]
    fn eof_after_a_frame_is_none_on_every_later_call() {
        let bytes = encode(&UiToAgent::Quit);
        let mut r = bytes.as_slice();
        assert_eq!(
            read_message::<UiToAgent>(&mut r).unwrap(),
            Some(UiToAgent::Quit)
        );
        for _ in 0..3 {
            assert_eq!(read_message::<UiToAgent>(&mut r).unwrap(), None);
        }
    }

    #[test]
    fn every_proper_prefix_of_a_frame_is_truncated_or_clean_eof() {
        // Cutting a frame at any byte must never decode a message or panic. Cutting at byte 0 is
        // a clean boundary. Any other cut is Truncated, either in the header or in the body.
        for msg in all_agent_messages() {
            let bytes = encode(&msg);
            for cut in 0..bytes.len() {
                let mut r = &bytes[..cut];
                let res = read_message::<AgentToUi>(&mut r);
                if cut == 0 {
                    assert!(matches!(res, Ok(None)), "cut 0: {res:?}");
                    continue;
                }
                match res {
                    Err(FrameError::Truncated { expected, received }) => {
                        assert!(received < expected, "cut {cut}: {received} of {expected}");
                        if cut < HEADER_LEN {
                            assert_eq!((expected, received), (HEADER_LEN, cut));
                        } else {
                            assert_eq!(received, cut - HEADER_LEN);
                            assert_eq!(expected, bytes.len() - HEADER_LEN);
                        }
                    }
                    other => panic!("cut {cut} of {msg:?}: expected Truncated, got {other:?}"),
                }
            }
        }
    }

    #[test]
    fn truncated_header_reports_bytes_received() {
        for n in 1..HEADER_LEN {
            let res = read_message::<UiToAgent>(&mut &vec![0x10u8; n][..]);
            assert!(
                matches!(res, Err(FrameError::Truncated { expected: 4, received }) if received == n),
                "n={n}: {res:?}"
            );
        }
    }

    #[test]
    fn truncated_body_after_one_byte_reader_is_truncated() {
        let bytes = encode(&UiToAgent::Quit);
        let mut r = Trickle::new(&bytes[..bytes.len() - 1]);
        assert!(matches!(
            read_message::<UiToAgent>(&mut r),
            Err(FrameError::Truncated { .. })
        ));
    }

    #[test]
    fn eof_right_after_length_prefix_is_truncated_not_none() {
        let res = read_message::<UiToAgent>(&mut &header(15)[..]);
        assert!(
            matches!(
                res,
                Err(FrameError::Truncated {
                    expected: 15,
                    received: 0
                })
            ),
            "{res:?}"
        );
    }

    // ---- length limits -----------------------------------------------------------------------

    #[test]
    fn oversized_length_rejected_without_reading_body() {
        // Only the header is provided. The reader must not be asked for a body (no allocation,
        // no blocking). A reader that would panic on a body read proves this.
        struct HeaderOnly(bool);
        impl Read for HeaderOnly {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0 {
                    panic!("body read attempted for an oversized frame");
                }
                self.0 = true;
                let h = header(MAX_MESSAGE_BYTES + 1);
                buf[..4].copy_from_slice(&h);
                Ok(4)
            }
        }
        let res = read_message::<UiToAgent>(&mut HeaderOnly(false));
        assert!(
            matches!(res, Err(FrameError::TooLarge { len, limit }) if len == MAX_MESSAGE_BYTES as usize + 1 && limit == MAX_MESSAGE_BYTES as usize),
            "{res:?}"
        );
    }

    #[test]
    fn u32_max_length_rejected_as_too_large() {
        let res = read_message::<UiToAgent>(&mut &header(u32::MAX)[..]);
        assert!(
            matches!(res, Err(FrameError::TooLarge { len, .. }) if len == u32::MAX as usize),
            "{res:?}"
        );
    }

    #[test]
    fn length_one_over_limit_rejected_even_with_full_body_available() {
        let mut bytes = header(MAX_MESSAGE_BYTES + 1).to_vec();
        bytes.extend(std::iter::repeat_n(b' ', MAX_MESSAGE_BYTES as usize + 1));
        let res = read_message::<UiToAgent>(&mut bytes.as_slice());
        assert!(matches!(res, Err(FrameError::TooLarge { .. })), "{res:?}");
    }

    #[test]
    fn oversized_frame_is_not_recoverable() {
        let err = read_message::<UiToAgent>(&mut &header(MAX_MESSAGE_BYTES + 1)[..]).unwrap_err();
        assert!(!err.is_recoverable());
    }

    #[test]
    fn lying_length_with_short_body_allocates_only_received_bytes() {
        // Claims just under the limit, sends 10 bytes, then EOF. Must report Truncated quickly.
        let mut bytes = header(MAX_MESSAGE_BYTES - 1).to_vec();
        bytes.extend_from_slice(b"0123456789");
        let res = read_message::<UiToAgent>(&mut bytes.as_slice());
        assert!(
            matches!(res, Err(FrameError::Truncated { expected, received }) if expected == MAX_MESSAGE_BYTES as usize - 1 && received == 10),
            "{res:?}"
        );
    }

    #[test]
    fn body_buffer_capacity_tracks_received_bytes_not_claimed_length() {
        // A peer claiming the full 1 MiB and sending 10 bytes must not make us reserve 1 MiB.
        let mut r: &[u8] = b"0123456789";
        let res = read_body(&mut r, MAX_MESSAGE_BYTES);
        assert!(matches!(
            res,
            Err(FrameError::Truncated { expected, received: 10 }) if expected == MAX_MESSAGE_BYTES as usize
        ));
        // Successful reads of a small body also stay near their size.
        let mut r: &[u8] = b"0123456789";
        let body = read_body(&mut r, 10).unwrap();
        assert_eq!(body, b"0123456789");
        assert!(body.capacity() < 4096, "capacity {}", body.capacity());
    }

    #[test]
    fn would_block_is_fatal_io_not_retried() {
        // Non-blocking streams are out of contract: a retry would have to keep the partial
        // frame, which this decoder does not do. WouldBlock must surface as a fatal Io error
        // rather than being spun on or silently dropping bytes.
        struct WouldBlockAfterHeader(Vec<u8>);
        impl Read for WouldBlockAfterHeader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Err(io::Error::from(io::ErrorKind::WouldBlock));
                }
                let n = buf.len().min(self.0.len());
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0.drain(..n);
                Ok(n)
            }
        }
        let full = encode(&UiToAgent::Quit);
        let mut r = WouldBlockAfterHeader(full[..full.len() - 2].to_vec());
        match read_message::<UiToAgent>(&mut r) {
            Err(e @ FrameError::Io(_)) => {
                assert!(!e.is_recoverable());
                assert!(
                    matches!(e, FrameError::Io(ref io) if io.kind() == io::ErrorKind::WouldBlock)
                );
            }
            other => panic!("expected Io(WouldBlock), got {other:?}"),
        }
    }

    // ---- zero-length and malformed bodies ----------------------------------------------------

    #[test]
    fn zero_length_frame_is_empty_error_and_recoverable() {
        let mut bytes = header(0).to_vec();
        bytes.extend_from_slice(&encode(&UiToAgent::Quit));
        let mut r = bytes.as_slice();
        let err = read_message::<UiToAgent>(&mut r).unwrap_err();
        assert!(matches!(err, FrameError::Empty));
        assert!(err.is_recoverable());
        // The following real frame is still readable.
        assert_eq!(
            read_message::<UiToAgent>(&mut r).unwrap(),
            Some(UiToAgent::Quit)
        );
    }

    #[test]
    fn zero_length_frame_then_eof_is_empty_not_none() {
        assert!(matches!(
            read_message::<UiToAgent>(&mut &header(0)[..]),
            Err(FrameError::Empty)
        ));
    }

    #[test]
    fn malformed_bodies_are_json_errors_and_stream_stays_in_sync() {
        let bad: Vec<&[u8]> = vec![
            b"not json",
            b"{",
            br#"{"type":"quit""#,
            br#"{"type":"quit"}xyz"#,
            br#"{"type":"quit"} {"type":"quit"}"#,
            br#"{"type":"hello","protocol":"one"}"#,
            br#"{"type":"hello","protocol":-1}"#,
            br#"{"type":"hello","protocol":4294967296}"#,
            br#"{"type":"hello"}"#,
            br#"{"protocol":1}"#,
            br#"{"type":null}"#,
            br#"{"type":"quit", "type":"quit"}"#,
            b"[]",
            b"null",
            b"42",
            b"\"quit\"",
            b"\xff\xfe{}",
            br#"{"type":"record","enabled":true,"note":"\ud800"}"#,
            b"\0\0\0",
        ];
        for body in bad {
            let mut bytes = raw_frame(body);
            bytes.extend_from_slice(&encode(&UiToAgent::Quit));
            let mut r = bytes.as_slice();
            let err = read_message::<UiToAgent>(&mut r).expect_err(&format!(
                "body {:?} must not decode",
                String::from_utf8_lossy(body)
            ));
            assert!(matches!(err, FrameError::Json(_)), "{err:?}");
            assert!(err.is_recoverable());
            assert_eq!(
                read_message::<UiToAgent>(&mut r).unwrap(),
                Some(UiToAgent::Quit),
                "body {:?}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn unknown_message_type_is_json_error_and_stream_stays_in_sync() {
        let mut bytes = raw_frame(br#"{"type":"future_feature","x":1}"#);
        bytes.extend_from_slice(&encode(&UiToAgent::OpenLogsFolder));
        let mut r = bytes.as_slice();
        assert!(matches!(
            read_message::<UiToAgent>(&mut r),
            Err(FrameError::Json(_))
        ));
        assert_eq!(
            read_message::<UiToAgent>(&mut r).unwrap(),
            Some(UiToAgent::OpenLogsFolder)
        );
    }

    #[test]
    fn unknown_message_type_names_the_variant_in_the_error() {
        let err =
            read_message::<UiToAgent>(&mut raw_frame(br#"{"type":"future_feature"}"#).as_slice())
                .unwrap_err();
        assert!(err.to_string().contains("future_feature"), "{err}");
    }

    #[test]
    fn unknown_fields_on_known_variant_are_ignored() {
        // Additive changes by a newer peer must not break an older reader.
        let body = br#"{"type":"set_paused","paused":true,"added_later":{"nested":[1,2]}}"#;
        let got: Option<UiToAgent> = read_message(&mut raw_frame(body).as_slice()).unwrap();
        assert_eq!(got, Some(UiToAgent::SetPaused { paused: true }));
    }

    #[test]
    fn invalid_utf8_in_string_value_is_json_error() {
        let body = b"{\"type\":\"record\",\"enabled\":true,\"note\":\"\xc3\x28\"}";
        let err = read_message::<UiToAgent>(&mut raw_frame(body).as_slice()).unwrap_err();
        assert!(matches!(err, FrameError::Json(_)));
    }

    #[test]
    fn deeply_nested_json_is_rejected_not_overflowed() {
        // serde_json enforces a recursion limit; this must be an error, not a stack overflow.
        let depth = 100_000;
        let mut body = vec![b'['; depth];
        body.extend(std::iter::repeat_n(b']', depth));
        let err = read_message::<Value>(&mut raw_frame(&body).as_slice()).unwrap_err();
        assert!(matches!(err, FrameError::Json(_)));
    }

    #[test]
    fn stream_position_after_json_error_is_frame_boundary_even_with_one_byte_reader() {
        let mut bytes = raw_frame(b"{garbage}");
        bytes.extend_from_slice(&encode(&UiToAgent::Quit));
        let mut r = Trickle::new(&bytes);
        assert!(matches!(
            read_message::<UiToAgent>(&mut r),
            Err(FrameError::Json(_))
        ));
        assert_eq!(
            read_message::<UiToAgent>(&mut r).unwrap(),
            Some(UiToAgent::Quit)
        );
    }

    // ---- wire format pinning -----------------------------------------------------------------

    #[test]
    fn every_ui_to_agent_tag_is_pinned() {
        let expected = [
            ("hello", "Hello"),
            ("activated", "Activated"),
            ("set_settings", "SetSettings"),
            ("subscribe_frames", "SubscribeFrames"),
            ("subscribe_gestures", "SubscribeGestures"),
            ("set_sandbox", "SetSandbox"),
            ("set_paused", "SetPaused"),
            ("set_work_with_admin_apps", "SetWorkWithAdminApps"),
            ("record", "Record"),
            ("claim_autostart", "ClaimAutostart"),
            ("retry_settings", "RetrySettings"),
            ("reset_settings", "ResetSettings"),
            ("choose_setup", "ChooseSetup"),
            ("open_logs_folder", "OpenLogsFolder"),
            ("open_settings", "OpenSettings"),
            ("quit", "Quit"),
        ];
        let msgs = all_ui_messages();
        assert_eq!(
            msgs.len(),
            expected.len(),
            "a variant is missing from all_ui_messages"
        );
        for (msg, (tag, name)) in msgs.iter().zip(expected) {
            let v = serde_json::to_value(msg).unwrap();
            assert_eq!(v["type"], json!(tag), "{name}");
        }
    }

    #[test]
    fn every_agent_to_ui_tag_is_pinned() {
        let expected = [
            "welcome",
            "settings_applied",
            "status",
            "devices",
            "capabilities",
            "frame",
            "gesture",
            "recording_saved",
            "error",
            "activate",
        ];
        let msgs = all_agent_messages();
        assert_eq!(
            msgs.len(),
            expected.len(),
            "a variant is missing from all_agent_messages"
        );
        for (msg, tag) in msgs.iter().zip(expected) {
            assert_eq!(serde_json::to_value(msg).unwrap()["type"], json!(tag));
        }
    }

    /// The fields added within protocol 2 are optional, so peers of either age understand each
    /// other (and `--uninstall` of a new build can still stop an older agent).
    #[test]
    fn fields_added_to_protocol_2_default_when_missing() {
        let record: UiToAgent =
            serde_json::from_slice(br#"{"type":"record","enabled":true,"note":""}"#).unwrap();
        assert!(matches!(record, UiToAgent::Record { device: None, .. }));
        let saved: AgentToUi =
            serde_json::from_slice(br#"{"type":"recording_saved","path":"p"}"#).unwrap();
        assert_eq!(
            saved,
            AgentToUi::RecordingSaved {
                path: "p".into(),
                reports: None,
                dropped: None,
                disconnected: false,
            }
        );
        let status = json!({
            "paused": false, "touchpad_present": true, "elevated": false,
            "hook_active": false, "version": "0.1.0",
        });
        let status: AgentStatus = serde_json::from_value(status).unwrap();
        assert!(!status.settings_held && !status.touchpad_unavailable && !status.setup_pending);
        assert_eq!(status.startup_conflict, None);
        let caps = json!({"haptics": true, "click_force": true, "live_system_settings": true});
        let caps: Capabilities = serde_json::from_value(caps).unwrap();
        assert!(!caps.record_device, "an older agent cannot pick");
        // An older window reads plain numbers.
        let saved = AgentToUi::RecordingSaved {
            path: "p".into(),
            reports: Some(0),
            dropped: Some(3),
            disconnected: true,
        };
        let v = serde_json::to_value(saved).unwrap();
        assert_eq!((&v["reports"], &v["dropped"]), (&json!(0), &json!(3)));
    }

    #[test]
    fn hello_wire_shape_is_stable() {
        let v = serde_json::to_value(UiToAgent::Hello {
            protocol: 2,
            window: true,
        })
        .unwrap();
        assert_eq!(v, json!({"type": "hello", "protocol": 2, "window": true}));
    }

    #[test]
    fn hello_without_window_flag_does_not_decode() {
        // `window` is required: a peer that omits it is a decode error, never a launcher
        // (fail closed; UI_DESIGN.md §7 "One settings window").
        for body in [
            br#"{"type":"hello","protocol":2}"#.as_slice(),
            br#"{"type":"hello","protocol":2,"window":null}"#.as_slice(),
        ] {
            let parsed: Result<UiToAgent, _> = serde_json::from_slice(body);
            assert!(
                parsed.is_err(),
                "decoded {:?}",
                String::from_utf8_lossy(body)
            );
        }
        let ok: UiToAgent =
            serde_json::from_slice(br#"{"type":"hello","protocol":2,"window":false}"#).unwrap();
        assert_eq!(
            ok,
            UiToAgent::Hello {
                protocol: 2,
                window: false
            }
        );
    }

    #[test]
    fn activate_and_activated_wire_shapes_are_stable() {
        assert_eq!(
            serde_json::to_value(AgentToUi::Activate { token: 7 }).unwrap(),
            json!({"type": "activate", "token": 7})
        );
        assert_eq!(
            serde_json::to_value(UiToAgent::Activated { token: 7 }).unwrap(),
            json!({"type": "activated", "token": 7})
        );
    }

    // ---- fuzz-style robustness (deterministic) -----------------------------------------------

    #[test]
    fn random_bytes_never_panic_on_any_reader_type() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for _ in 0..20_000 {
            let len = rng.below(96);
            let data = rng.bytes(len);
            // Feed the same bytes to the whole-slice and one-byte readers. Keep decoding until the
            // stream ends or errors, so every frame boundary is exercised.
            for one_byte in [false, true] {
                let mut slice = data.as_slice();
                let mut trickle = Trickle::new(&data);
                loop {
                    let res = if one_byte {
                        read_message::<UiToAgent>(&mut trickle).map(|m| m.is_some())
                    } else {
                        read_message::<UiToAgent>(&mut slice).map(|m| m.is_some())
                    };
                    match res {
                        Ok(true) => continue,
                        Ok(false) | Err(_) => break,
                    }
                }
            }
        }
    }

    #[test]
    fn random_headers_with_random_bodies_never_panic_and_bodies_stay_bounded() {
        let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
        for _ in 0..20_000 {
            // Mostly small lengths so the body is actually read, plus rare boundary lengths.
            let claimed = match rng.below(8) {
                0 => MAX_MESSAGE_BYTES,
                1 => MAX_MESSAGE_BYTES + 1,
                2 => u32::MAX,
                3 => 0,
                _ => rng.below(64) as u32,
            };
            let mut data = header(claimed).to_vec();
            let extra = rng.below(80);
            data.extend(rng.bytes(extra));
            let res = read_message::<AgentToUi>(&mut data.as_slice());
            if claimed > MAX_MESSAGE_BYTES {
                assert!(matches!(res, Err(FrameError::TooLarge { .. })));
            }
            if claimed == 0 {
                assert!(matches!(res, Err(FrameError::Empty)));
            }
        }
    }

    #[test]
    fn random_json_like_bodies_never_panic() {
        // Bodies that look like messages: random alphabet of JSON punctuation and tag fragments.
        const ALPHABET: &[u8] = br#"{}[]:,"\ 0123456789.-+eEtrufalsnbhellquitsettype"#;
        let mut rng = Rng(0x0123_4567_89AB_CDEF);
        for _ in 0..20_000 {
            let len = rng.below(120);
            let body: Vec<u8> = (0..len)
                .map(|_| ALPHABET[rng.below(ALPHABET.len())])
                .collect();
            let _ = read_message::<UiToAgent>(&mut raw_frame(&body).as_slice());
            let _ = read_message::<AgentToUi>(&mut raw_frame(&body).as_slice());
        }
    }

    #[test]
    fn bit_flipped_valid_frames_never_panic() {
        let mut rng = Rng(0xFEED_FACE_0BAD_F00D);
        let frames: Vec<Vec<u8>> = all_agent_messages().iter().map(encode).collect();
        for _ in 0..5_000 {
            let mut bytes = frames[rng.below(frames.len())].clone();
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(bytes.len());
                bytes[i] ^= 1 << rng.below(8);
            }
            let mut r = bytes.as_slice();
            // Decode until error or EOF; a flipped length may leave trailing bytes.
            while let Ok(Some(_)) = read_message::<AgentToUi>(&mut r) {}
        }
    }

    #[test]
    fn io_error_is_not_recoverable() {
        let e = FrameError::Io(io::Error::other("x"));
        assert!(!e.is_recoverable());
        assert!(!FrameError::Truncated {
            expected: 4,
            received: 1
        }
        .is_recoverable());
        assert!(!FrameError::TooLarge { len: 2, limit: 1 }.is_recoverable());
    }

    #[test]
    fn error_messages_carry_context() {
        let big = FrameError::TooLarge {
            len: 2_000_000,
            limit: 1_048_576,
        }
        .to_string();
        assert!(big.contains("2000000") && big.contains("1048576"), "{big}");
        let short = FrameError::Truncated {
            expected: 100,
            received: 7,
        }
        .to_string();
        assert!(short.contains('7') && short.contains("100"), "{short}");
    }

    // ---- read-loop policy -----------------------------------------------------------------------

    fn json_error() -> FrameError {
        FrameError::Json(serde_json::from_str::<u8>("x").unwrap_err())
    }

    #[test]
    fn policy_matches_is_recoverable_for_every_error_kind() {
        let errors = [
            json_error(),
            FrameError::Empty,
            FrameError::TooLarge {
                len: MAX_MESSAGE_BYTES as usize + 1,
                limit: MAX_MESSAGE_BYTES as usize,
            },
            FrameError::Truncated {
                expected: 8,
                received: 3,
            },
            FrameError::Io(io::Error::other("boom")),
        ];
        for err in &errors {
            let action = DecodeErrorPolicy::default().on_error(err);
            assert_eq!(
                action == ReadAction::Stop,
                !err.is_recoverable(),
                "{err:?} -> {action:?}"
            );
        }
    }

    #[test]
    fn policy_logs_first_and_power_of_two_occurrences_per_kind() {
        let mut policy = DecodeErrorPolicy::default();
        let logged: Vec<Option<u64>> = (0..9)
            .map(|_| match policy.on_error(&json_error()) {
                ReadAction::Continue(n) => n,
                ReadAction::Stop => panic!("recoverable error must continue"),
            })
            .collect();
        assert_eq!(
            logged,
            [
                Some(1),
                Some(2),
                None,
                Some(4),
                None,
                None,
                None,
                Some(8),
                None
            ]
        );
    }

    #[test]
    fn policy_counts_json_and_empty_errors_separately() {
        let mut policy = DecodeErrorPolicy::default();
        assert_eq!(
            policy.on_error(&json_error()),
            ReadAction::Continue(Some(1))
        );
        assert_eq!(
            policy.on_error(&FrameError::Empty),
            ReadAction::Continue(Some(1))
        );
        assert_eq!(
            policy.on_error(&json_error()),
            ReadAction::Continue(Some(2))
        );
        assert_eq!(
            policy.on_error(&FrameError::Empty),
            ReadAction::Continue(Some(2))
        );
        assert_eq!(
            policy.on_error(&json_error()),
            ReadAction::Continue(None),
            "third json is rate-limited"
        );
    }

    #[test]
    fn policy_stops_on_fatal_error_without_touching_the_counters() {
        let mut policy = DecodeErrorPolicy::default();
        let fatal = FrameError::Truncated {
            expected: 8,
            received: 3,
        };
        assert_eq!(policy.on_error(&fatal), ReadAction::Stop);
        assert_eq!(
            policy.on_error(&json_error()),
            ReadAction::Continue(Some(1))
        );
    }

    #[test]
    fn recoverable_frames_keep_the_loop_reading_the_next_frame() {
        // A bad body, a zero-length header, then a good frame: the loop reads all three.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(b"{x}");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        let mut good = Vec::new();
        write_message(
            &mut good,
            &UiToAgent::Hello {
                protocol: 2,
                window: false,
            },
        )
        .unwrap();
        bytes.extend_from_slice(&good);
        let mut r = bytes.as_slice();
        let mut policy = DecodeErrorPolicy::default();
        let mut decoded = None;
        for _ in 0..4 {
            match read_message::<UiToAgent>(&mut r) {
                Ok(Some(msg)) => {
                    decoded = Some(msg);
                    break;
                }
                Ok(None) => panic!("unexpected EOF"),
                Err(e) => assert!(matches!(policy.on_error(&e), ReadAction::Continue(_))),
            }
        }
        assert_eq!(
            decoded,
            Some(UiToAgent::Hello {
                protocol: 2,
                window: false
            })
        );
    }
}
