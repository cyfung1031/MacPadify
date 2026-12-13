//! "Record a gesture": raw touchpad reports to a `.mprec` file (docs/TESTING.md §2) for bug
//! reports and replay tests. The engine thread hands each report of the recorded device to a
//! bounded queue ([`RecordTap`]); a writer thread encodes and writes it, so recording never
//! blocks or slows gesture processing. A full queue drops reports (counted, and logged at the end).

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{bounded, Sender, TrySendError};
use mp_core::record::{write_header, write_report, RecordHeader, FORMAT_VERSION};
use mp_core::{DeviceId, DeviceInfo, RawReport};

/// A recording stops by itself after this long, so a forgotten one cannot fill the disk
/// (a touchpad sends at most a few hundred reports a second; five minutes is a few MB).
pub const MAX_RECORDING: Duration = Duration::from_secs(5 * 60);

/// Reports queued between the engine thread and the writer.
const QUEUE: usize = 4096;

/// The engine thread's end of a recording: reports of `device` go to the writer.
pub struct RecordTap {
    device: DeviceId,
    tx: Sender<RawReport>,
    dropped: u64,
}

impl RecordTap {
    /// Queues `report` when it comes from the recorded device. Never blocks.
    pub fn offer(&mut self, report: &RawReport) {
        if report.device != self.device {
            return;
        }
        if let Err(TrySendError::Full(_)) = self.tx.try_send(report.clone()) {
            self.dropped += 1;
        }
    }
}

impl Drop for RecordTap {
    fn drop(&mut self) {
        if self.dropped > 0 {
            log::warn!(
                "recording: {} reports dropped (the writer fell behind)",
                self.dropped
            );
        }
    }
}

/// A recording in progress; [`Recorder::finish`] waits for the file to be complete.
pub struct Recorder {
    path: PathBuf,
    started: Instant,
    writer: JoinHandle<Result<u64, String>>,
}

impl Recorder {
    /// Creates a new `.mprec` file in `dir` for `device` and starts its writer. Send the returned
    /// tap to the engine thread; the file is complete once the tap is dropped and
    /// [`Recorder::finish`] returns.
    pub fn start(
        dir: &Path,
        device: &DeviceInfo,
        note: String,
    ) -> Result<(Recorder, RecordTap), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let (path, file) = create_unique(dir, &file_stem(secs))?;
        let header = RecordHeader {
            mprec: FORMAT_VERSION,
            device: device.clone(),
            created: mp_core::record::utc_timestamp(secs),
            note,
        };
        let mut out = BufWriter::new(file);
        write_header(&mut out, &header).map_err(|e| e.to_string())?;
        let (tx, rx) = bounded::<RawReport>(QUEUE);
        let shown = path.display().to_string();
        let writer = std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || {
                let mut n = 0u64;
                for report in rx {
                    write_report(&mut out, &report).map_err(|e| format!("{shown}: {e}"))?;
                    n += 1;
                }
                out.flush().map_err(|e| format!("{shown}: {e}"))?;
                Ok(n)
            })
            .map_err(|e| e.to_string())?;
        log::info!("recording {} to {}", device.display_name, path.display());
        Ok((
            Recorder {
                path,
                started: Instant::now(),
                writer,
            },
            RecordTap {
                device: device.id,
                tx,
                dropped: 0,
            },
        ))
    }

    /// When the recording started.
    pub fn started(&self) -> Instant {
        self.started
    }

    /// Whether the recording has reached [`MAX_RECORDING`].
    pub fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= MAX_RECORDING
    }

    /// Waits for the writer (the tap must be dropped first) and returns the file and its number
    /// of reports.
    pub fn finish(self) -> Result<(PathBuf, u64), String> {
        match self.writer.join() {
            Ok(Ok(n)) => {
                log::info!("recording saved: {} ({n} reports)", self.path.display());
                Ok((self.path, n))
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err("the recording writer stopped unexpectedly".into()),
        }
    }
}

/// `recording-YYYYMMDD-HHMMSS` (UTC).
fn file_stem(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = mp_core::record::utc_civil(secs);
    format!("recording-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// Creates `<stem>.mprec`, or `<stem>-2.mprec` … when it exists; never overwrites.
fn create_unique(dir: &Path, stem: &str) -> Result<(PathBuf, File), String> {
    for i in 1..100 {
        let name = if i == 1 {
            format!("{stem}.mprec")
        } else {
            format!("{stem}-{i}.mprec")
        };
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Err(format!(
        "{}: too many recordings named {stem}",
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_core::Micros;

    fn report(device: u64, t: u64) -> RawReport {
        RawReport {
            device: DeviceId(device),
            t: Micros(t),
            scan_time: Some(1),
            contact_count: Some(0),
            contacts: Default::default(),
            button: false,
        }
    }

    #[test]
    fn file_names_carry_the_utc_time() {
        assert_eq!(file_stem(0), "recording-19700101-000000");
        assert_eq!(file_stem(951_782_400), "recording-20000229-000000");
    }

    #[test]
    fn a_recording_holds_the_header_and_only_the_recorded_devices_reports() {
        let dir = std::env::temp_dir().join(format!("mp-recorder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let device = DeviceInfo {
            id: DeviceId(1),
            ..DeviceInfo::mock()
        };
        let (rec, mut tap) = Recorder::start(&dir, &device, "three-finger drag".into()).unwrap();
        tap.offer(&report(1, 10));
        tap.offer(&report(2, 11)); // another touchpad: not recorded
        tap.offer(&report(1, 12));
        drop(tap);
        let (path, n) = rec.finish().unwrap();
        assert_eq!(n, 2);
        let read =
            mp_core::record::read(std::io::BufReader::new(File::open(&path).unwrap())).unwrap();
        assert_eq!(read.header.note, "three-finger drag");
        assert_eq!(read.header.device, device);
        assert_eq!(read.reports.len(), 2);
        assert_eq!(read.reports[1].t, Micros(12));

        // A second recording in the same second gets its own file.
        let (again, tap) = Recorder::start(&dir, &device, String::new()).unwrap();
        drop(tap);
        let (second, _) = again.finish().unwrap();
        assert_ne!(second, path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
