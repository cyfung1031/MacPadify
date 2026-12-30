//! `.mprec` recordings: JSON Lines, header + one `RawReport` per line. Spec: docs/TESTING.md §2.
//!
//! Reading streams line by line through [`RecordReader`] (one reused line buffer, no whole-file
//! buffering). [`read`] collects everything into a [`Recording`] for convenience.

use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};

use crate::device::DeviceInfo;
use crate::frame::RawReport;

/// The only `.mprec` version this build reads and writes.
pub const FORMAT_VERSION: u32 = 1;

/// Longest line the reader accepts, in bytes (line ending included). A report holds at most
/// `MAX_CONTACTS` contacts (well under 2 KiB of JSON); the rest is room for a header with a long
/// note. A longer line is corrupt and fails with [`RecordError::LineTooLong`] before more than
/// this much of it is buffered.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// First line of a recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordHeader {
    /// Format version; must equal [`FORMAT_VERSION`].
    pub mprec: u32,
    /// The device the reports were captured from.
    pub device: DeviceInfo,
    /// Creation time, free text (ISO 8601 by convention).
    pub created: String,
    #[serde(default)]
    /// Free-text description of what was recorded.
    pub note: String,
}

/// Errors reading or writing a recording. Read errors carry the 1-based line number.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    /// Writer I/O failure.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// The input could not be read at `line` (for example, invalid UTF-8).
    #[error("line {line}: read failed: {source}")]
    Read {
        /// 1-based line number.
        line: usize,
        /// The I/O error.
        source: std::io::Error,
    },
    /// A report line is not valid JSON or not a valid report.
    #[error("line {line}: {source}")]
    Json {
        /// 1-based line number.
        line: usize,
        /// The parse error.
        source: serde_json::Error,
    },
    /// The first non-blank line is not a valid header.
    #[error("line {line}: invalid header: {source}")]
    Header {
        /// 1-based line number.
        line: usize,
        /// The parse error.
        source: serde_json::Error,
    },
    /// A report or header could not be serialized.
    #[error("encode failed: {0}")]
    Encode(serde_json::Error),
    /// The header line would be longer than the reader accepts.
    #[error("the header is {bytes} bytes long, more than the {MAX_LINE_BYTES} a recording allows: shorten the note")]
    HeaderTooLong {
        /// Its encoded length, line ending included.
        bytes: usize,
    },
    /// The input has no non-blank line, so there is no header.
    #[error("empty recording: no header line")]
    Empty,
    /// The header declares a format version this build does not read.
    #[error("unsupported mprec version {found} (this build reads version {expected})")]
    Version {
        /// The version in the header.
        found: u32,
        /// [`FORMAT_VERSION`].
        expected: u32,
    },
    /// A line is longer than [`MAX_LINE_BYTES`].
    #[error("line {line}: longer than {MAX_LINE_BYTES} bytes")]
    LineTooLong {
        /// 1-based line number.
        line: usize,
    },
}

/// A whole recording held in memory. Prefer [`RecordReader`] for large files.
pub struct Recording {
    /// The header line.
    pub header: RecordHeader,
    /// Every report line, in file order.
    pub reports: Vec<RawReport>,
}

/// A header's `created` value: `YYYY-MM-DDTHH:MM:SSZ` for a Unix time in seconds.
pub fn utc_timestamp(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = utc_civil(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// `(year, month, day, hour, minute, second)` in UTC of a Unix time in seconds (Howard Hinnant's days-to-civil algorithm).
pub fn utc_civil(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The header line, line ending included. Fails with [`RecordError::HeaderTooLong`] when
/// [`RecordReader`] would refuse it (a long note, counted as encoded UTF-8 with its escapes).
/// Encode it before creating the file, so a bad note leaves no file behind.
pub fn encode_header(header: &RecordHeader) -> Result<Vec<u8>, RecordError> {
    let mut line = serde_json::to_vec(header).map_err(RecordError::Encode)?;
    line.push(b'\n');
    if line.len() > MAX_LINE_BYTES {
        return Err(RecordError::HeaderTooLong { bytes: line.len() });
    }
    Ok(line)
}

/// Writes the header line. Call once, before any report. Nothing is written when the header is
/// too long (see [`encode_header`]).
///
/// Neither writer flushes `w`: wrap a file in a `BufWriter` for speed and flush it when the
/// recording ends. An unflushed tail is lost on a crash, and the reader then reports it as a
/// truncated line.
pub fn write_header(w: &mut impl Write, header: &RecordHeader) -> Result<(), RecordError> {
    w.write_all(&encode_header(header)?)?;
    Ok(())
}

/// Writes one report line. A report holds at most `MAX_CONTACTS` contacts, far below
/// [`MAX_LINE_BYTES`]. Does not flush; see [`write_header`].
pub fn write_report(w: &mut impl Write, report: &RawReport) -> Result<(), RecordError> {
    serde_json::to_writer(&mut *w, report).map_err(RecordError::Encode)?;
    w.write_all(b"\n")?;
    Ok(())
}

/// Streaming reader: validates the header in [`RecordReader::new`], then yields one report per
/// call. Blank lines are skipped; CRLF line endings are accepted.
///
/// Every error carries the 1-based line number it occurred on. After the first error the
/// iterator is finished (it yields `None`), because later lines of a damaged file cannot be
/// trusted to be in sync.
pub struct RecordReader<R: BufRead> {
    input: R,
    header: RecordHeader,
    /// Number of the last line read (1-based).
    line: usize,
    buf: String,
    finished: bool,
}

impl<R: BufRead> RecordReader<R> {
    /// Reads and validates the header. Fails with [`RecordError::Empty`] when the input has no
    /// non-blank line, [`RecordError::Header`] when the first line is not a header, and
    /// [`RecordError::Version`] when its version is not [`FORMAT_VERSION`].
    pub fn new(mut input: R) -> Result<Self, RecordError> {
        let mut buf = String::new();
        let mut line = 0;
        let header = loop {
            buf.clear();
            let n = read_line(&mut input, &mut buf, line + 1)?;
            if n == 0 {
                return Err(RecordError::Empty);
            }
            line += 1;
            let text = buf.trim();
            if text.is_empty() {
                continue;
            }
            break parse_header(text, line)?;
        };
        Ok(RecordReader {
            input,
            header,
            line,
            buf,
            finished: false,
        })
    }

    /// The validated header.
    pub fn header(&self) -> &RecordHeader {
        &self.header
    }

    /// Consumes the reader and returns the header, discarding the rest of the input.
    pub fn into_header(self) -> RecordHeader {
        self.header
    }

    /// Next report, or `Ok(None)` at the end of the input.
    pub fn next_report(&mut self) -> Result<Option<RawReport>, RecordError> {
        if self.finished {
            return Ok(None);
        }
        let result = self.read_report();
        if !matches!(result, Ok(Some(_))) {
            self.finished = true;
        }
        result
    }

    fn read_report(&mut self) -> Result<Option<RawReport>, RecordError> {
        loop {
            self.buf.clear();
            let n = read_line(&mut self.input, &mut self.buf, self.line + 1)?;
            if n == 0 {
                return Ok(None);
            }
            self.line += 1;
            let text = self.buf.trim();
            if text.is_empty() {
                continue;
            }
            return serde_json::from_str(text)
                .map(Some)
                .map_err(|source| RecordError::Json {
                    line: self.line,
                    source,
                });
        }
    }
}

impl<R: BufRead> Iterator for RecordReader<R> {
    type Item = Result<RawReport, RecordError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_report().transpose()
    }
}

/// Reads a whole recording into memory. For large files use [`RecordReader`].
pub fn read(r: impl BufRead) -> Result<Recording, RecordError> {
    let mut reader = RecordReader::new(r)?;
    let mut reports = Vec::new();
    while let Some(report) = reader.next_report()? {
        reports.push(report);
    }
    Ok(Recording {
        header: reader.into_header(),
        reports,
    })
}

/// Reads one line into `buf` (which must be empty). Returns the bytes read; 0 at end of input.
/// Buffers at most [`MAX_LINE_BYTES`] + 1 bytes of a line: a longer line is an error.
fn read_line(
    input: &mut impl BufRead,
    buf: &mut String,
    line: usize,
) -> Result<usize, RecordError> {
    use std::io::Read;
    let n = input
        .by_ref()
        .take(MAX_LINE_BYTES as u64 + 1)
        .read_line(buf)
        .map_err(|source| RecordError::Read { line, source })?;
    if n > MAX_LINE_BYTES {
        return Err(RecordError::LineTooLong { line });
    }
    Ok(n)
}

/// Version is checked before the rest of the header is parsed, so a future format reports its
/// version rather than a missing-field error.
fn parse_header(text: &str, line: usize) -> Result<RecordHeader, RecordError> {
    #[derive(Deserialize)]
    struct Probe {
        mprec: Option<u32>,
    }
    let probe: Probe =
        serde_json::from_str(text).map_err(|source| RecordError::Header { line, source })?;
    match probe.mprec {
        None => Err(RecordError::Header {
            line,
            source: serde::de::Error::custom("missing field `mprec`: not a .mprec header"),
        }),
        Some(v) if v != FORMAT_VERSION => Err(RecordError::Version {
            found: v,
            expected: FORMAT_VERSION,
        }),
        Some(_) => {
            serde_json::from_str(text).map_err(|source| RecordError::Header { line, source })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn timestamps_are_utc_iso_8601() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_timestamp(1_796_000_000), "2026-11-30T00:53:20Z");
    }
    use crate::{DeviceId, Micros, RawContact};

    fn header() -> RecordHeader {
        RecordHeader {
            mprec: FORMAT_VERSION,
            device: DeviceInfo::mock(),
            created: "now".into(),
            note: String::new(),
        }
    }

    /// MP-28: every accepted header opens again; one byte more is refused with nothing written.
    #[test]
    fn headers_are_accepted_exactly_up_to_the_readers_line_limit() {
        for unit in ["x", "\"", "é", "\n", "\u{1}"] {
            let mut h = header();
            let base = encode_header(&h).unwrap().len();
            h.note = unit.into();
            let per = encode_header(&h).unwrap().len() - base;
            h.note = unit.repeat((MAX_LINE_BYTES - base) / per);
            let used = encode_header(&h).unwrap().len();
            h.note.push_str(&"x".repeat(MAX_LINE_BYTES - used));

            let mut out = Vec::new();
            write_header(&mut out, &h).unwrap();
            assert_eq!(out.len(), MAX_LINE_BYTES, "{unit:?}");
            let opened = RecordReader::new(Cursor::new(out)).unwrap();
            assert_eq!(*opened.header(), h);

            h.note.push('x');
            let mut out = Vec::new();
            assert!(matches!(
                write_header(&mut out, &h),
                Err(RecordError::HeaderTooLong { bytes }) if bytes == MAX_LINE_BYTES + 1
            ));
            assert!(out.is_empty());
        }
    }

    fn contact(id: u32) -> RawContact {
        RawContact {
            id,
            x: 1,
            y: 2,
            tip: true,
            confidence: true,
            width: None,
            height: None,
            pressure: None,
        }
    }

    fn report(t: u64, contacts: &[RawContact]) -> RawReport {
        RawReport {
            device: DeviceId(1),
            t: Micros(t),
            scan_time: Some(7),
            contact_count: Some(contacts.len() as u32),
            contacts: contacts.iter().copied().collect(),
            button: false,
        }
    }

    /// Serialises a header and reports the way a recorder would.
    fn file(reports: &[RawReport]) -> Vec<u8> {
        let mut buf = Vec::new();
        write_header(&mut buf, &header()).unwrap();
        for r in reports {
            write_report(&mut buf, r).unwrap();
        }
        buf
    }

    #[test]
    fn roundtrip() {
        let header = RecordHeader {
            mprec: FORMAT_VERSION,
            device: DeviceInfo::mock(),
            created: "now".into(),
            note: String::new(),
        };
        let report = RawReport {
            device: DeviceId(1),
            t: Micros(5),
            scan_time: Some(7),
            contact_count: Some(1),
            contacts: [RawContact {
                id: 0,
                x: 1,
                y: 2,
                tip: true,
                confidence: true,
                width: None,
                height: None,
                pressure: None,
            }]
            .into_iter()
            .collect(),
            button: false,
        };
        let mut buf = Vec::new();
        write_header(&mut buf, &header).unwrap();
        write_report(&mut buf, &report).unwrap();
        let rec = read(buf.as_slice()).unwrap();
        assert_eq!(rec.reports, vec![report]);
        assert_eq!(rec.header.device, DeviceInfo::mock());
    }

    #[test]
    fn roundtrip_preserves_header_and_every_report_field() {
        let reports = vec![
            RawReport {
                button: true,
                scan_time: None,
                contact_count: None,
                ..report(1, &[contact(0)])
            },
            report(
                2,
                &[
                    contact(1),
                    RawContact {
                        width: Some(3),
                        height: Some(4),
                        pressure: None,
                        confidence: false,
                        tip: false,
                        ..contact(2)
                    },
                ],
            ),
            report(3, &[]),
        ];
        let rec = read(Cursor::new(file(&reports))).unwrap();
        assert_eq!(rec.reports, reports);
        assert_eq!(
            rec.header,
            RecordHeader {
                note: String::new(),
                ..header()
            }
        );
    }

    #[test]
    fn header_note_roundtrips_with_special_characters() {
        let h = RecordHeader {
            note: "line one\nline \"two\"\t\\".into(),
            ..header()
        };
        let mut buf = Vec::new();
        write_header(&mut buf, &h).unwrap();
        assert_eq!(
            buf.iter().filter(|&&b| b == b'\n').count(),
            1,
            "note newlines are escaped"
        );
        assert_eq!(read(buf.as_slice()).unwrap().header.note, h.note);
    }

    #[test]
    fn missing_note_defaults_to_empty() {
        let text = format!(
            "{}\n",
            serde_json::to_string(&serde_json::json!({
                "mprec": 1, "device": DeviceInfo::mock(), "created": "x"
            }))
            .unwrap()
        );
        assert_eq!(read(text.as_bytes()).unwrap().header.note, "");
    }

    #[test]
    fn streaming_reader_yields_reports_one_by_one() {
        let reports: Vec<RawReport> = (0..5).map(|i| report(i, &[contact(i as u32)])).collect();
        let data = file(&reports);
        let got: Vec<RawReport> = RecordReader::new(data.as_slice())
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(got, reports);
    }

    #[test]
    fn streaming_reader_does_not_read_past_the_report_it_returns() {
        let reports: Vec<RawReport> = (0..200).map(|i| report(i, &[contact(0)])).collect();
        let data = file(&reports);
        let total = data.len() as u64;
        let mut cursor = Cursor::new(data);
        let mut reader = RecordReader::new(&mut cursor).unwrap();
        assert_eq!(reader.next_report().unwrap().unwrap(), reports[0]);
        drop(reader);
        assert!(
            cursor.position() < total / 10,
            "only the header and first line are consumed"
        );
    }

    #[test]
    fn header_is_available_before_any_report() {
        let data = file(&[]);
        let reader = RecordReader::new(data.as_slice()).unwrap();
        assert_eq!(reader.header().device, DeviceInfo::mock());
        assert_eq!(reader.into_header().created, "now");
    }

    #[test]
    fn header_only_recording_has_no_reports() {
        let rec = read(file(&[]).as_slice()).unwrap();
        assert!(rec.reports.is_empty());
    }

    #[test]
    fn blank_lines_are_skipped_and_line_numbers_still_count_them() {
        let mut data = b"\n   \n".to_vec();
        data.extend(file(&[report(1, &[contact(0)])]));
        data.extend(b"\n\t\n");
        data.extend(serde_json::to_string(&report(2, &[])).unwrap().as_bytes());
        data.extend(b"\n");
        let rec = read(data.as_slice()).unwrap();
        assert_eq!(rec.reports.len(), 2);
    }

    #[test]
    fn crlf_line_endings_are_accepted() {
        let data = file(&[report(1, &[contact(0)]), report(2, &[])]);
        let crlf: Vec<u8> = data
            .iter()
            .flat_map(|&b| {
                if b == b'\n' {
                    vec![b'\r', b'\n']
                } else {
                    vec![b]
                }
            })
            .collect();
        assert_eq!(read(crlf.as_slice()).unwrap().reports.len(), 2);
    }

    #[test]
    fn missing_final_newline_is_accepted() {
        let mut data = file(&[report(1, &[contact(0)])]);
        data.pop();
        assert_eq!(read(data.as_slice()).unwrap().reports.len(), 1);
    }

    #[test]
    fn empty_input_is_an_empty_recording_error() {
        assert!(matches!(read(&b""[..]), Err(RecordError::Empty)));
    }

    #[test]
    fn whitespace_only_input_is_an_empty_recording_error() {
        assert!(matches!(read(&b"\n  \n\t\n"[..]), Err(RecordError::Empty)));
    }

    #[test]
    fn report_as_first_line_is_a_header_error_on_line_one() {
        let data = serde_json::to_string(&report(1, &[])).unwrap() + "\n";
        match read(data.as_bytes()) {
            Err(RecordError::Header { line: 1, source }) => {
                assert!(source.to_string().contains("mprec"))
            }
            other => panic!(
                "expected header error, got {other:?}",
                other = other.map(|_| ())
            ),
        }
    }

    #[test]
    fn header_after_blank_lines_reports_its_real_line_number() {
        let data = b"\n\nnot json\n";
        match read(&data[..]) {
            Err(RecordError::Header { line: 3, .. }) => {}
            other => panic!(
                "expected header error on line 3, got {:?}",
                other.map(|_| ())
            ),
        }
    }

    #[test]
    fn version_mismatch_is_reported_with_both_versions() {
        let data = b"{\"mprec\":2,\"device\":{},\"created\":\"x\"}\n";
        match read(&data[..]) {
            Err(
                e @ RecordError::Version {
                    found: 2,
                    expected: FORMAT_VERSION,
                },
            ) => {
                assert!(e.to_string().contains("version 2"));
            }
            other => panic!("expected version error, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn version_zero_is_rejected() {
        let mut text = serde_json::to_string(&RecordHeader {
            mprec: 0,
            ..header()
        })
        .unwrap();
        text.push('\n');
        assert!(matches!(
            read(text.as_bytes()),
            Err(RecordError::Version { found: 0, .. })
        ));
    }

    #[test]
    fn future_version_is_reported_even_with_unknown_header_fields() {
        let data = b"{\"mprec\":9,\"unknown\":[1,2,3]}\n";
        assert!(matches!(
            read(&data[..]),
            Err(RecordError::Version { found: 9, .. })
        ));
    }

    #[test]
    fn header_with_missing_fields_is_a_header_error() {
        let data = b"{\"mprec\":1}\n";
        assert!(matches!(
            read(&data[..]),
            Err(RecordError::Header { line: 1, .. })
        ));
    }

    #[test]
    fn corrupt_report_error_names_its_line() {
        let mut data = file(&[report(1, &[contact(0)]), report(2, &[contact(1)])]);
        // Break line 3 (header is line 1) by replacing its value with garbage.
        let text = String::from_utf8(data.clone()).unwrap();
        let broken: String = text
            .lines()
            .enumerate()
            .map(|(i, l)| {
                if i == 2 {
                    "{\"device\":1,oops}".to_string()
                } else {
                    l.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        data = broken.into_bytes();
        match read(data.as_slice()) {
            Err(RecordError::Json { line: 3, .. }) => {}
            other => panic!("expected json error on line 3, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn truncated_last_line_is_an_error_on_that_line() {
        let mut data = file(&[report(1, &[contact(0)]), report(2, &[contact(1)])]);
        data.truncate(data.len() - 15);
        match read(data.as_slice()) {
            Err(RecordError::Json { line: 3, .. }) => {}
            other => panic!(
                "expected truncation error on line 3, got {:?}",
                other.map(|_| ())
            ),
        }
    }

    #[test]
    fn too_many_contacts_on_a_line_is_an_error_not_a_panic() {
        // Built as JSON: a RawReport with 11 contacts cannot exist in memory.
        let contacts: Vec<serde_json::Value> = (0..11)
            .map(|id| serde_json::json!({"id": id, "x": 1, "y": 2, "tip": true, "confidence": true, "width": null, "height": null}))
            .collect();
        let line = serde_json::json!({"device": 1, "t": 1, "scan_time": null, "contact_count": 11, "contacts": contacts, "button": false});
        let mut data = file(&[]);
        data.extend(line.to_string().as_bytes());
        data.push(b'\n');
        match read(data.as_slice()) {
            Err(RecordError::Json { line: 2, .. }) => {}
            other => panic!(
                "expected capacity error on line 2, got {:?}",
                other.map(|_| ())
            ),
        }
    }

    #[test]
    fn invalid_utf8_is_a_read_error_with_line_number() {
        let mut data = file(&[]);
        data.extend(b"\xff\xfe\n");
        match read(data.as_slice()) {
            Err(RecordError::Read { line: 2, .. }) => {}
            other => panic!("expected read error on line 2, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn iterator_finishes_after_the_first_error() {
        let mut data = file(&[report(1, &[]), report(2, &[])]);
        data.extend(b"garbage\n");
        data.extend(serde_json::to_string(&report(3, &[])).unwrap().as_bytes());
        data.push(b'\n');
        let mut reader = RecordReader::new(data.as_slice()).unwrap();
        assert!(reader.next().unwrap().is_ok());
        assert!(reader.next().unwrap().is_ok());
        assert!(matches!(
            reader.next(),
            Some(Err(RecordError::Json { line: 4, .. }))
        ));
        assert!(
            reader.next().is_none(),
            "no resynchronisation after a corrupt line"
        );
        assert!(reader.next().is_none());
    }

    #[test]
    fn write_then_read_many_reports_keeps_order() {
        let reports: Vec<RawReport> = (0..1000)
            .map(|i| report(i, &[contact((i % 10) as u32)]))
            .collect();
        let rec = read(file(&reports).as_slice()).unwrap();
        assert_eq!(rec.reports.len(), 1000);
        assert_eq!(rec.reports, reports);
    }

    #[test]
    fn written_report_is_one_json_object_per_line() {
        let data = file(&[report(1, &[contact(0), contact(1)])]);
        let text = String::from_utf8(data).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.lines().all(|l| l.starts_with('{') && l.ends_with('}')));
    }

    #[test]
    fn line_longer_than_the_cap_is_rejected_with_its_number() {
        let mut data = file(&[report(1, &[contact(0)])]);
        data.extend(std::iter::repeat_n(b' ', MAX_LINE_BYTES + 10));
        data.extend_from_slice(b"{}\n");
        let mut reader = RecordReader::new(data.as_slice()).unwrap();
        assert!(reader.next_report().unwrap().is_some());
        match reader.next_report() {
            Err(RecordError::LineTooLong { line: 3 }) => {}
            other => panic!("expected LineTooLong on line 3, got {other:?}"),
        }
        assert!(
            reader.next_report().unwrap().is_none(),
            "finished after the error"
        );
    }

    #[test]
    fn full_report_fits_well_within_the_line_cap() {
        let contacts: Vec<RawContact> = (0..crate::MAX_CONTACTS as u32).map(contact).collect();
        let data = file(&[report(1, &contacts)]);
        let longest = data.split(|b| *b == b'\n').map(<[u8]>::len).max().unwrap();
        assert!(longest * 8 < MAX_LINE_BYTES, "{longest} bytes");
        assert_eq!(read(data.as_slice()).unwrap().reports.len(), 1);
    }

    /// Damaged recordings: random mutations, truncations and extreme numbers of a valid file, run
    /// through the reader and the assembler. Deterministic (seeded), so a failure reproduces.
    mod fuzz {
        use super::*;
        use crate::testkit::{self, XorShift64};
        use crate::{FrameAssembler, LIFT_SILENCE};

        const ITERATIONS: u64 = 3_000;
        /// Largest single heap request a damaged input may cause. The line buffer is capped at
        /// `MAX_LINE_BYTES`, so it can grow to about twice that by doubling. This bound is about
        /// the line cap, not the input size. The junk line is 16 × `MAX_LINE_BYTES` (1 MiB), well
        /// above this limit, so a reader that buffers whole lines fails the assertion below.
        const ALLOC_LIMIT: usize = 4 * MAX_LINE_BYTES;
        const INTERESTING: &[u8] = b"{}[]\":,\\-+.eE0 \n\r\t\0\xff";
        const EXTREMES: &[&str] = &[
            "18446744073709551615",
            "18446744073709551616",
            "-9223372036854775809",
            "4294967296",
            "-2147483649",
            "65536",
            "-1",
            "1e400",
            "1e308",
            "-0.0",
            "0.0000000000000000001",
            "340282366920938463463374607431768211456",
            "null",
            "true",
            "[]",
            "{}",
        ];

        fn valid_recording() -> Vec<u8> {
            let reports: Vec<RawReport> = (0..12u64)
                .map(|i| RawReport {
                    button: i % 5 == 0,
                    scan_time: (i % 3 != 0).then_some(i as u16 * 100),
                    contact_count: (i % 4 != 3).then_some(2),
                    ..report(i * 10, &[contact(0), contact(1)])
                })
                .collect();
            file(&reports)
        }

        /// Applies one random damage operation in place.
        fn mutate(rng: &mut XorShift64, data: &mut Vec<u8>) {
            let len = data.len();
            if len == 0 {
                return;
            }
            let at = rng.below(len as u64) as usize;
            match rng.below(8) {
                0 => data[at] ^= 1 << rng.below(8),
                1 => data[at] = rng.next_u64() as u8,
                2 => data.insert(at, rng.pick(INTERESTING)),
                3 => {
                    let n = (1 + rng.below(16) as usize).min(len - at);
                    data.drain(at..at + n);
                }
                4 => data.truncate(at),
                5 => {
                    let n = (1 + rng.below(200) as usize).min(len - at);
                    let chunk = data[at..at + n].to_vec();
                    let to = rng.below(len as u64) as usize;
                    data.splice(to..to, chunk);
                }
                6 => {
                    // Replace the digit run at a random digit with an extreme number.
                    let digits: Vec<usize> =
                        (0..len).filter(|&i| data[i].is_ascii_digit()).collect();
                    if let Some(&start) = digits.get(rng.below(digits.len().max(1) as u64) as usize)
                    {
                        let mut end = start;
                        while end < len && data[end].is_ascii_digit() {
                            end += 1;
                        }
                        data.splice(start..end, rng.pick(EXTREMES).bytes());
                    }
                }
                _ => {
                    // A damaged line far over the cap: it must fail, and the reader must not
                    // buffer it whole. Copied in bulk: element-wise splicing is slow in debug.
                    let junk = vec![b'x'; 16 * MAX_LINE_BYTES];
                    let mut rest = data.split_off(at);
                    data.extend_from_slice(&junk);
                    data.append(&mut rest);
                }
            }
        }

        /// Runs damaged bytes through the streaming reader, the whole-file reader and the
        /// assembler. Returns whether the header parsed.
        fn exercise(data: &[u8]) -> bool {
            let _ = read(data);
            let Ok(mut reader) = RecordReader::new(data) else {
                return false;
            };
            let mut asm = FrameAssembler::new(reader.header().device.clone(), LIFT_SILENCE);
            let mut out = Vec::new();
            for item in reader.by_ref().take(1_000) {
                let Ok(report) = item else {
                    break;
                };
                asm.push(&report, &mut out);
                asm.on_tick(report.t, &mut out);
                if let Some(deadline) = asm.next_deadline() {
                    asm.on_tick(deadline, &mut out);
                }
                for f in out.drain(..) {
                    assert!(
                        f.contacts
                            .iter()
                            .all(|c| c.pos.x.is_finite() && c.pos.y.is_finite()),
                        "non-finite position from {report:?}"
                    );
                }
            }
            true
        }

        #[test]
        fn damaged_recordings_never_panic_and_allocate_boundedly() {
            let valid = valid_recording();
            let mut rng = XorShift64::new(0x0000_006d_7072_6563);
            let (mut parsed, mut rejected) = (0u64, 0u64);
            for _ in 0..ITERATIONS {
                let mut data = valid.clone();
                for _ in 0..1 + rng.below(4) {
                    mutate(&mut rng, &mut data);
                }
                if rng.chance(10) {
                    data.truncate(rng.below(data.len() as u64 + 1) as usize);
                }
                testkit::reset_largest();
                if exercise(&data) {
                    parsed += 1;
                } else {
                    rejected += 1;
                }
                let largest = testkit::largest();
                assert!(
                    largest <= ALLOC_LIMIT,
                    "one {largest}-byte allocation from a {}-byte input",
                    data.len()
                );
            }
            assert!(
                parsed > 0 && rejected > 0,
                "parsed {parsed}, rejected {rejected}"
            );
        }

        #[test]
        fn intact_recording_is_read_completely_by_the_fuzz_harness() {
            let valid = valid_recording();
            assert!(exercise(&valid));
            assert_eq!(read(valid.as_slice()).unwrap().reports.len(), 12);
        }
    }
}
