//! Synthetic recordings shared by the replay tests. Times are in microseconds, as in `.mprec`.

#![allow(dead_code)]

use mp_core::{DeviceId, RawContact, RawContacts, RawReport};

/// A contact at `(x, y)` in mock-device units, tip switch `tip`.
pub fn contact(id: u32, x: i32, y: i32, tip: bool) -> RawContact {
    RawContact {
        id,
        x,
        y,
        tip,
        confidence: true,
        width: None,
        height: None,
        pressure: None,
    }
}

/// One parallel report at `t_us` carrying `contacts` (`contact_count` = their number).
pub fn report(t_us: u64, contacts: &[RawContact]) -> RawReport {
    let mut cs = RawContacts::new();
    for c in contacts {
        cs.push(*c);
    }
    RawReport {
        device: DeviceId(1),
        t: mp_core::Micros(t_us),
        scan_time: None,
        contact_count: Some(contacts.len() as u32),
        contacts: cs,
        button: false,
    }
}

/// Three fingers at the positions the pipeline tests use, tip switch as given.
pub fn three_fingers(tip: bool) -> [RawContact; 3] {
    [
        contact(1, 200, 300, tip),
        contact(2, 300, 300, tip),
        contact(3, 400, 300, tip),
    ]
}

/// A 12-report recording in which the agent and the old replay disagree.
///
/// Touch 1: three fingers down from 0 to 48 ms, lifted at 72 ms: a three-finger tap, which starts
/// a 350 ms gesture cooldown ending at 422 ms.
/// Touch 2: three fingers down from 100 ms; the last touch report is at 175 ms, so the silence
/// lift is due at 215 ms. The next report (480 ms) comes after the cooldown deadline, which a
/// replay that ticks engine deadlines before the assembler lifts would fire too early.
pub fn twelve_report_recording() -> Vec<RawReport> {
    let down = three_fingers(true);
    let lifted = three_fingers(false);
    let mut reports = Vec::new();
    for t_ms in [0, 8, 16, 32, 48] {
        reports.push(report(t_ms * 1_000, &down));
    }
    reports.push(report(72_000, &lifted));
    for t_ms in [100, 120, 140, 160, 175] {
        reports.push(report(t_ms * 1_000, &down));
    }
    reports.push(report(480_000, &[]));
    reports
}
