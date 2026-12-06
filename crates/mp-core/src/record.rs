//! `.mprec` recordings: JSON Lines, header + one `RawReport` per line. Spec: docs/TESTING.md §2.

use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};

use crate::device::DeviceInfo;
use crate::frame::RawReport;

pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordHeader {
    pub mprec: u32,
    pub device: DeviceInfo,
    pub created: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("line {line}: {source}")]
    Json {
        line: usize,
        source: serde_json::Error,
    },
    #[error("empty recording")]
    Empty,
    #[error("unsupported mprec version {0}")]
    Version(u32),
}

pub struct Recording {
    pub header: RecordHeader,
    pub reports: Vec<RawReport>,
}

pub fn write_header(w: &mut impl Write, header: &RecordHeader) -> Result<(), RecordError> {
    serde_json::to_writer(&mut *w, header).map_err(|e| RecordError::Json { line: 1, source: e })?;
    w.write_all(b"\n")?;
    Ok(())
}

pub fn write_report(w: &mut impl Write, report: &RawReport) -> Result<(), RecordError> {
    serde_json::to_writer(&mut *w, report).map_err(|e| RecordError::Json { line: 0, source: e })?;
    w.write_all(b"\n")?;
    Ok(())
}

pub fn read(r: impl BufRead) -> Result<Recording, RecordError> {
    let mut lines = r
        .lines()
        .enumerate()
        .filter(|(_, l)| l.as_ref().map_or(true, |s| !s.trim().is_empty()));
    let (_, first) = lines.next().ok_or(RecordError::Empty)?;
    let header: RecordHeader =
        serde_json::from_str(&first?).map_err(|e| RecordError::Json { line: 1, source: e })?;
    if header.mprec != FORMAT_VERSION {
        return Err(RecordError::Version(header.mprec));
    }
    let mut reports = Vec::new();
    for (i, line) in lines {
        let report = serde_json::from_str(&line?).map_err(|e| RecordError::Json {
            line: i + 1,
            source: e,
        })?;
        reports.push(report);
    }
    Ok(Recording { header, reports })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceId, Micros, RawContact};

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
}
