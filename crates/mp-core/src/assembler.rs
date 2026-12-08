//! Hybrid/parallel report stitching + unit conversion. Spec: docs/GESTURE_ENGINE.md §2.
//! Background: references/windows-precision-touchpad.md §3, references/threefingerdragonwindows.md §3.

use crate::device::DeviceInfo;
use crate::frame::{Contacts, Frame, RawContacts, RawReport};
use crate::time::Micros;

/// One assembler per device. Feed every `RawReport`; complete `Frame`s are appended to `out`.
pub struct FrameAssembler {
    device: DeviceInfo,
    /// Contacts collected for a hybrid-mode frame that is not complete yet.
    pending: RawContacts,
    /// `contact_count` announced by the first report of the pending frame.
    pending_target: u32,
    /// Contacts of the last emitted frame (for Down/Move/Up phases and padding).
    last: Contacts,
    last_t: Micros,
    silence: Micros,
}

impl FrameAssembler {
    /// `silence`: gap after which all contacts are considered lifted
    /// (settings `advanced.finger_settle_ms`; fallback for devices without tip switch).
    pub fn new(device: DeviceInfo, silence: Micros) -> Self {
        FrameAssembler {
            device,
            pending: RawContacts::new(),
            pending_target: 0,
            last: Contacts::new(),
            last_t: Micros::ZERO,
            silence,
        }
    }

    pub fn device(&self) -> &DeviceInfo {
        &self.device
    }

    /// Rules (all unit-tested in this file once implemented):
    /// - `contact_count == Some(n)`, `contacts.len() == n` ⇒ emit frame directly.
    /// - `contact_count == Some(n)`, fewer contacts ⇒ start pending (flush older pending first,
    ///   padding missing ids with their positions from `last`).
    /// - `contact_count == Some(0)` ⇒ continuation: merge unique ids, emit when target reached,
    ///   truncate extras.
    /// - Convert raw → mm via `device.x/y.to_mm`; derive phases from `last` and `tip`.
    pub fn push(&mut self, report: &RawReport, out: &mut Vec<Frame>) {
        let _ = (report, out, &self.pending, self.pending_target);
        todo!("[P1] FrameAssembler::push — see GESTURE_ENGINE.md §2")
    }

    /// When nothing arrived for `silence`, emit one frame with every remaining contact as `Up`.
    pub fn on_tick(&mut self, now: Micros, out: &mut Vec<Frame>) {
        let _ = (now, out);
        todo!("[P1] FrameAssembler::on_tick — synthesize Up after silence")
    }

    pub fn next_deadline(&self) -> Option<Micros> {
        if self.last.is_empty() {
            None
        } else {
            Some(self.last_t + self.silence)
        }
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.pending_target = 0;
        self.last.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceId;
    use crate::frame::RawContact;

    fn rc(id: u32, x: i32, y: i32) -> RawContact {
        RawContact {
            id,
            x,
            y,
            tip: true,
            confidence: true,
            width: None,
            height: None,
        }
    }

    fn report(t: u64, cc: Option<u32>, contacts: Vec<RawContact>) -> RawReport {
        let contacts = contacts.into_iter().collect();
        RawReport {
            device: DeviceId(1),
            t: Micros(t),
            scan_time: None,
            contact_count: cc,
            contacts,
            button: false,
        }
    }

    #[test]
    #[ignore = "P1: implement FrameAssembler::push"]
    fn parallel_report_emits_one_frame_in_mm() {
        let mut a = FrameAssembler::new(DeviceInfo::mock(), Micros::from_ms(40));
        let mut out = Vec::new();
        a.push(
            &report(0, Some(2), vec![rc(0, 100, 65), rc(1, 500, 325)]),
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].contacts.len(), 2);
        assert!((out[0].contacts[0].pos.x - 10.0).abs() < 1e-3);
        assert!((out[0].contacts[1].pos.y - 32.5).abs() < 1e-3);
    }

    #[test]
    #[ignore = "P1: implement FrameAssembler::push"]
    fn hybrid_reports_are_stitched() {
        let mut a = FrameAssembler::new(DeviceInfo::mock(), Micros::from_ms(40));
        let mut out = Vec::new();
        a.push(
            &report(0, Some(3), vec![rc(0, 1, 1), rc(1, 2, 2)]),
            &mut out,
        );
        assert!(out.is_empty());
        a.push(&report(10, Some(0), vec![rc(2, 3, 3)]), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].contacts.len(), 3);
    }
}
