//! The capture loop of `macpadify-replay record`. Portable: the input source is a channel plus
//! whatever stops it.

use std::io::Write;
use std::time::Instant;

use crossbeam_channel::{Receiver, RecvTimeoutError};
use mp_core::record::write_report;
use mp_core::DeviceId;
use mp_platform::InputEvent;

/// An input source and its queue. Dropping it drops the queue first: the source's thread may be
/// blocked sending into a full queue, and stopping the source waits for that thread.
pub struct Source<H> {
    /// What the source delivers.
    pub events: Receiver<InputEvent>,
    /// Stops the source when dropped. Declared after `events` on purpose.
    pub handle: H,
}

/// What a capture got.
#[derive(Debug, PartialEq, Eq)]
pub struct Captured {
    /// Reports written.
    pub reports: u64,
    /// It ended early because the touchpad or the source went away.
    pub cut_short: bool,
}

/// Writes the reports of `device` until `end`. The time is checked before every event, so a
/// source that never pauses cannot extend the capture.
pub fn capture(
    events: &Receiver<InputEvent>,
    device: DeviceId,
    end: Instant,
    out: &mut impl Write,
) -> Result<Captured, String> {
    let mut reports = 0;
    let mut cut_short = false;
    while Instant::now() < end {
        match events.recv_deadline(end) {
            Ok(InputEvent::Report(r)) if r.device == device => {
                write_report(out, &r).map_err(|e| e.to_string())?;
                reports += 1;
            }
            Ok(InputEvent::DeviceRemoved(id)) if id == device => {
                cut_short = true;
                break;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                cut_short = true;
                break;
            }
        }
    }
    out.flush().map_err(|e| e.to_string())?;
    Ok(Captured { reports, cut_short })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::bounded;
    use mp_core::{Micros, RawReport};
    use std::thread::JoinHandle;
    use std::time::Duration;

    fn report(t: u64) -> InputEvent {
        InputEvent::Report(RawReport {
            device: DeviceId(1),
            t: Micros(t),
            scan_time: None,
            contact_count: Some(0),
            contacts: Default::default(),
            button: false,
        })
    }

    /// Joins the producer when dropped, like the Raw Input handle.
    struct JoinOnDrop(Option<JoinHandle<()>>);

    impl Drop for JoinOnDrop {
        fn drop(&mut self) {
            self.0.take().unwrap().join().unwrap();
        }
    }

    /// A source that sends as fast as it can until nobody listens.
    fn flood() -> Source<JoinOnDrop> {
        let (tx, events) = bounded(4);
        let producer = std::thread::spawn(move || {
            let mut t = 0;
            while tx.send(report(t)).is_ok() {
                t += 1;
            }
        });
        Source {
            events,
            handle: JoinOnDrop(Some(producer)),
        }
    }

    /// Runs `f` on its own thread; panics instead of hanging the test run.
    fn within<T: Send + 'static>(limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = bounded(1);
        std::thread::spawn(move || tx.send(f()));
        rx.recv_timeout(limit).expect("finished in time")
    }

    /// MP-25: the queue is never empty, and the capture still ends on time.
    #[test]
    fn a_source_that_never_pauses_cannot_extend_the_capture() {
        let got = within(Duration::from_secs(10), || {
            let source = flood();
            let end = Instant::now() + Duration::from_millis(100);
            capture(&source.events, DeviceId(1), end, &mut std::io::sink())
        });
        let got = got.unwrap();
        assert!(got.reports > 0 && !got.cut_short);
    }

    /// MP-25: a write error with a full queue ends the source instead of waiting for it forever.
    #[test]
    fn a_write_error_ends_a_blocked_source() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("disk full"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let err = within(Duration::from_secs(10), || {
            let source = flood();
            let end = Instant::now() + Duration::from_secs(60);
            let result = capture(&source.events, DeviceId(1), end, &mut Full);
            drop(source);
            result
        });
        assert!(err.unwrap_err().contains("disk full"));
    }

    #[test]
    fn an_unplugged_touchpad_cuts_the_capture_short() {
        let (tx, rx) = bounded(4);
        tx.send(report(1)).unwrap();
        tx.send(InputEvent::DeviceRemoved(DeviceId(2))).unwrap();
        tx.send(InputEvent::DeviceRemoved(DeviceId(1))).unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        let got = capture(&rx, DeviceId(1), end, &mut Vec::new());
        let want = Captured {
            reports: 1,
            cut_short: true,
        };
        assert_eq!(got, Ok(want));
    }
}
