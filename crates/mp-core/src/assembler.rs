//! Hybrid/parallel report stitching + unit conversion. Spec: docs/GESTURE_ENGINE.md §2.
//! Background: references/windows-precision-touchpad.md §3, references/threefingerdragonwindows.md §3.

use crate::device::DeviceInfo;
use crate::frame::{
    Contact, ContactPhase, Contacts, Frame, RawContact, RawContacts, RawReport, MAX_CONTACTS,
};
use crate::geom::Vec2;
use crate::time::Micros;

/// HID Scan Time unit (0x0D/0x56): 100 µs.
const SCAN_UNIT_US: u64 = 100;
/// A 16-bit scan-time step of at least half the range is read as "went backwards" (out of order).
const SCAN_HALF_RANGE: u32 = 0x8000;
/// Furthest a scan-time frame time may run ahead of the host arrival time of its report. Device
/// time may lag host time (reports buffered and delivered in a burst) but never legitimately
/// leads it by more than clock skew; a larger lead means a corrupt scan jump, and the clock is
/// rebased on host time so frame times stay in the host deadline domain.
const MAX_SCAN_LEAD: Micros = Micros(50_000);

/// Silence after which a device's contacts are all lifted (lift detection for devices that do
/// not report tip switch 0, and for lost reports). A device-liveness policy, deliberately not
/// tied to the user's `advanced.finger_settle_ms` gesture setting: changing how long a new
/// finger is quarantined must not change when a still finger is considered gone. 40 ms is four
/// report intervals at the usual ~10 ms cadence (references/windows-precision-touchpad.md §5,
/// VERIFY on hardware), the reference's value. Later: derive per device from measured cadence.
pub const LIFT_SILENCE: Micros = Micros::from_ms(40);

/// Shortest device-clock gap that the scan-time clock reads as backwards: 0x8000 units, 3.2768 s.
/// The scan base is only trusted across gaps shorter than the silence timeout, so a silence at or
/// above this value would let a 16-bit wrap be misread. [`LIFT_SILENCE`] is far below it.
pub const SCAN_CLOCK_HALF_RANGE: Micros = Micros(SCAN_HALF_RANGE as u64 * SCAN_UNIT_US);

const _: () = assert!(
    LIFT_SILENCE.0 < SCAN_CLOCK_HALF_RANGE.0,
    "the lift silence must stay below the scan-clock half range"
);

/// Device-clock reference: scan time of the last accepted report and the frame time it maps to.
#[derive(Debug, Clone, Copy)]
struct ScanRef {
    scan: u16,
    t: Micros,
}

/// One assembler per device. Feed every `RawReport`; complete `Frame`s are appended to `out`.
///
/// Behaviour (docs/GESTURE_ENGINE.md §2):
/// - A report with `contact_count` N that carries N contacts is a complete frame.
/// - A report with fewer contacts starts a pending frame; `contact_count == Some(0)` reports
///   continue it until N unique contact ids have arrived.
/// - A contact with tip switch 0 is emitted once as `Up` and then forgotten.
/// - A contact that was touching but is missing from a complete frame is emitted as `Up`.
/// - Silence of `silence` (or more) lifts every remaining contact (`on_tick` or the next report)
///   and releases the physical button.
/// - Frame times come from Scan Time where the device reports it, and never go backwards. Scan
///   time never runs more than 50 ms ahead of host time (a corrupt scan jump is rebased).
///
/// Every emitted [`Frame`] is a complete snapshot: it lists every contact still touching. A
/// contact that was touching in the previous frame of the device and is absent from the next one
/// has lifted, even when the frame had no room to carry its `Up` (see [`Frame`]).
/// A change of the physical button alone also emits a frame, even with no contacts.
pub struct FrameAssembler {
    device: DeviceInfo,
    /// Gap after which all contacts are considered lifted ([`LIFT_SILENCE`] in production).
    silence: Micros,
    /// Contacts of a partial hybrid frame that is not complete yet (unique ids, device units).
    pending: RawContacts,
    /// `contact_count` announced by the first part of the pending frame; `None` = nothing pending.
    pending_target: Option<usize>,
    pending_t: Micros,
    pending_button: bool,
    /// Touching contacts of the last emitted frame, in millimetres.
    last: Contacts,
    last_button: bool,
    /// Button state of the last emitted frame: a change emits a frame even without contacts.
    emitted_button: bool,
    /// Host time of the last accepted report.
    last_t: Micros,
    /// Time of the last emitted frame. Frame times never decrease.
    frame_t: Micros,
    scan: Option<ScanRef>,
    warned_count: bool,
}

impl FrameAssembler {
    /// `silence`: gap after which all contacts are considered lifted ([`LIFT_SILENCE`] in
    /// production; fallback for devices without tip switch).
    /// Must exceed the gap between the parts of one hybrid frame, or those parts are dropped.
    pub fn new(device: DeviceInfo, silence: Micros) -> Self {
        FrameAssembler {
            device,
            silence,
            pending: RawContacts::new(),
            pending_target: None,
            pending_t: Micros::ZERO,
            pending_button: false,
            last: Contacts::new(),
            last_button: false,
            emitted_button: false,
            last_t: Micros::ZERO,
            frame_t: Micros::ZERO,
            scan: None,
            warned_count: false,
        }
    }

    /// The device this assembler converts units for.
    pub fn device(&self) -> &DeviceInfo {
        &self.device
    }

    /// Feeds one HID report. Appends zero or more complete frames to `out`.
    ///
    /// Rules:
    /// - Reports of another device are ignored.
    /// - `contact_count > MAX_CONTACTS` is a corrupt report and is dropped (logged once).
    /// - `Some(0)` without a pending frame: a report with no contacts lifts everything; one with
    ///   contacts is a continuation of nothing and is dropped.
    /// - A new frame start while a partial frame is pending flushes the partial frame first,
    ///   padded with the last-known positions of contacts that did not arrive.
    /// - Duplicate ids keep their first occurrence. Extra contacts beyond the announced count
    ///   are truncated.
    /// - Unit conversion clamps raw values to the logical range; non-finite results become 0.
    ///
    /// Allocates nothing: all state is inline (`ArrayVec`). `out` is caller-owned; reserve it
    /// once and `clear()` it between calls to keep the hot path allocation-free.
    ///
    /// Logging: the `log` calls on this path (reached per report, per hybrid part and per dropped
    /// contact) use static text only. Formatting arguments would run on every report whenever debug
    /// logging is on, and a logger that formats into owned buffers would allocate there. The one
    /// exception is the first `contact_count` rejection, which warns once with its values.
    pub fn push(&mut self, report: &RawReport, out: &mut Vec<Frame>) {
        if report.device != self.device.id {
            // Static text only: see the logging note on `push`.
            log::debug!("report for another device ignored");
            return;
        }
        // Silence since the last accepted report: the previous contact set is over. Same instant
        // as `on_tick` would lift it, so the outcome never depends on tick timing. Runs before the
        // report is classified: a continuation arriving after the deadline belongs to a frame
        // that has already expired and is dropped, exactly as if `on_tick` had run first.
        // An idle device's scan base is dropped too: its counter kept running while nothing was
        // reported, so after a long gap the old base would misread the delta (or wrap).
        if report.t.saturating_sub(self.last_t) >= self.silence {
            if self.is_active() {
                self.expire(self.deadline(), out);
            } else {
                self.scan = None;
            }
        }
        let announced = match report.contact_count {
            Some(n) if n > MAX_CONTACTS as u32 => {
                self.reject_count(n);
                return;
            }
            Some(0) if self.pending_target.is_none() && !report.contacts.is_empty() => {
                log::debug!("continuation report without an announced first part dropped");
                return;
            }
            other => other,
        };
        let t = self.report_time(report);
        match (announced, self.pending_target) {
            (Some(0), Some(_)) => self.continue_pending(report, out),
            (Some(0), None) => self.complete(RawContacts::new(), t, report.button, out),
            (count, _) => {
                self.flush_pending(out);
                let want = count.map(|n| n as usize);
                let mut raw = RawContacts::new();
                dedup_into(&mut raw, &report.contacts, want.unwrap_or(MAX_CONTACTS));
                // Parallel mode: the report itself carried the whole frame, so it is complete even
                // if duplicate ids reduced the unique count. Hybrid mode waits for unique ids.
                let complete = want.is_none_or(|w| raw.len() >= w || report.contacts.len() >= w);
                if complete {
                    self.complete(raw, t, report.button, out);
                } else {
                    self.pending = raw;
                    self.pending_target = want;
                    self.pending_t = t;
                    self.pending_button = report.button;
                }
            }
        }
        self.last_button = report.button;
        self.last_t = self.last_t.max(report.t);
    }

    /// Call when no report arrived for a while. Once `silence` has elapsed since the last report
    /// (`now` at or after [`next_deadline`](Self::next_deadline)), emits one frame with every
    /// touching contact as `Up`, stamped at the deadline rather than at `now`, so the output does
    /// not depend on how often this is called. Earlier calls, or calls with nothing active, emit
    /// nothing.
    pub fn on_tick(&mut self, now: Micros, out: &mut Vec<Frame>) {
        if self.is_active() && now >= self.deadline() {
            self.expire(self.deadline(), out);
        }
    }

    /// Time at which `on_tick` must be called next, or `None` when no contact or partial frame
    /// is active. Also the instant a report arriving then would lift the previous contacts.
    pub fn next_deadline(&self) -> Option<Micros> {
        if self.is_active() {
            Some(self.deadline())
        } else {
            None
        }
    }

    /// Last accepted report time plus `silence` (saturating).
    fn deadline(&self) -> Micros {
        Micros(self.last_t.0.saturating_add(self.silence.0))
    }

    /// Forgets all contacts and any partial frame (device lost, engine reset). The emitted
    /// frame clock is kept so frame times stay monotonic.
    pub fn reset(&mut self) {
        self.pending = RawContacts::new();
        self.pending_target = None;
        self.last.clear();
        self.last_button = false;
        self.emitted_button = false;
        self.last_t = Micros::ZERO;
        self.scan = None;
    }

    /// Contacts touching, a partial frame pending, or the button held: silence must end it.
    fn is_active(&self) -> bool {
        !self.last.is_empty() || self.pending_target.is_some() || self.emitted_button
    }

    fn reject_count(&mut self, n: u32) {
        if self.warned_count {
            log::debug!("contact_count above capacity, report dropped");
        } else {
            self.warned_count = true;
            log::warn!(
                "{}: contact_count {n} > {MAX_CONTACTS}, report dropped",
                self.device.display_name
            );
        }
    }

    /// Frame time of an accepted report. Scan Time gives device-clock deltas (16-bit wrap
    /// handled); the first value after inactivity is only a base. Without scan time, host time,
    /// and the scan base is dropped so a later scan value starts a fresh base instead of being
    /// read against a stale one. A scan time more than `MAX_SCAN_LEAD` ahead of host time is a
    /// corrupt jump: the clock is rebased on host time.
    fn report_time(&mut self, report: &RawReport) -> Micros {
        match (report.scan_time, self.scan) {
            (Some(s), Some(base)) => {
                let delta = u32::from(s.wrapping_sub(base.scan));
                if delta < SCAN_HALF_RANGE {
                    let mut t = Micros(base.t.0.saturating_add(u64::from(delta) * SCAN_UNIT_US));
                    if t.saturating_sub(report.t) > MAX_SCAN_LEAD {
                        log::debug!("scan time ran ahead of host time, clock rebased");
                        t = report.t;
                    }
                    self.scan = Some(ScanRef { scan: s, t });
                    t
                } else {
                    // Scan time went backwards: out-of-order report. Keep the reference.
                    base.t
                }
            }
            (Some(s), None) => {
                self.scan = Some(ScanRef {
                    scan: s,
                    t: report.t,
                });
                report.t
            }
            (None, _) => {
                self.scan = None;
                report.t
            }
        }
    }

    /// Continuation part of a pending hybrid frame. Completes the frame at N unique ids.
    fn continue_pending(&mut self, report: &RawReport, out: &mut Vec<Frame>) {
        let target = self.pending_target.unwrap_or(0);
        self.pending_button = report.button;
        dedup_into(&mut self.pending, &report.contacts, target);
        if self.pending.len() >= target {
            let raw = std::mem::take(&mut self.pending);
            self.pending_target = None;
            let (t, button) = (self.pending_t, self.pending_button);
            self.complete(raw, t, button, out);
        }
    }

    /// Emits the pending partial frame. Touching contacts of the last frame that did not arrive
    /// fill the gap up to the announced count, at their last-known positions; any left over lift
    /// (see `commit`). Dropped (nothing emitted) when no part of it arrived.
    fn flush_pending(&mut self, out: &mut Vec<Frame>) {
        let Some(target) = self.pending_target.take() else {
            return;
        };
        let raw = std::mem::take(&mut self.pending);
        if raw.is_empty() {
            log::debug!("partial frame had no contacts, dropped");
            return;
        }
        log::debug!("partial frame flushed");
        let mut built = self.build(&raw);
        // Never pad past the announced count: the device said that many contacts touch.
        let mut room = target.saturating_sub(raw.len());
        for c in &self.last {
            if room == 0 || built.is_full() {
                break;
            }
            if !raw.iter().any(|r| r.id == c.id) {
                let _ = built.try_push(Contact {
                    phase: ContactPhase::Move,
                    ..*c
                });
                room -= 1;
            }
        }
        let (t, button) = (self.pending_t, self.pending_button);
        self.commit(built, t, button, out);
    }

    fn complete(&mut self, raw: RawContacts, t: Micros, button: bool, out: &mut Vec<Frame>) {
        let built = self.build(&raw);
        self.commit(built, t, button, out);
    }

    /// Silence timeout at `at` (the deadline): lifts everything still touching, releases the
    /// physical button and drops the partial frame. A silent device cannot hold the button
    /// forever. Ends the scan-time clock, so the next report starts a new base.
    fn expire(&mut self, at: Micros, out: &mut Vec<Frame>) {
        self.pending = RawContacts::new();
        self.pending_target = None;
        self.scan = None;
        self.last_button = false;
        self.commit(Contacts::new(), at, false, out);
    }

    /// Converts raw contacts to phased millimetre contacts against `last`.
    /// Tip 1 = Down (new id) or Move. Tip 0 of a known id = Up. Tip 0 of an unknown id is dropped.
    fn build(&self, raw: &[RawContact]) -> Contacts {
        let mut built = Contacts::new();
        for rc in raw {
            let touching = self.last.iter().any(|c| c.id == rc.id);
            let phase = match (rc.tip, touching) {
                (true, true) => ContactPhase::Move,
                (true, false) => ContactPhase::Down,
                (false, true) => ContactPhase::Up,
                (false, false) => continue,
            };
            let _ = built.try_push(self.contact(rc, phase));
        }
        built
    }

    fn contact(&self, rc: &RawContact, phase: ContactPhase) -> Contact {
        let size = match (rc.width, rc.height) {
            (Some(w), Some(h)) => Some(Vec2::new(
                self.device.x.size_to_mm(w),
                self.device.y.size_to_mm(h),
            )),
            _ => None,
        };
        Contact {
            id: rc.id,
            pos: Vec2::new(self.device.x.to_mm(rc.x), self.device.y.to_mm(rc.y)),
            phase,
            confidence: rc.confidence,
            size,
        }
    }

    /// Emits one frame at `t`. Every contact of the previous frame that is not in `built` is
    /// lifted (`Up`) and appended to `built` while there is room. Lifts that do not fit are left
    /// implicit: the frame is still a complete snapshot of the touching contacts, and consumers
    /// treat a previously touching contact absent from it as lifted. (A separate lift-only frame
    /// would be an incomplete snapshot that makes the surviving contacts look lifted.)
    /// Then `last` becomes the touching part of `built`. A frame is emitted when it has contacts
    /// or the button changed.
    fn commit(&mut self, mut built: Contacts, t: Micros, button: bool, out: &mut Vec<Frame>) {
        let t = t.max(self.frame_t);
        self.frame_t = t;

        let mut lifted = Contacts::new();
        for c in &self.last {
            if !built.iter().any(|b| b.id == c.id) {
                let _ = lifted.try_push(Contact {
                    phase: ContactPhase::Up,
                    ..*c
                });
            }
        }
        let implicit = lifted.len().saturating_sub(MAX_CONTACTS - built.len());
        if implicit > 0 {
            log::debug!("frame full: {implicit} lifts left implicit (absent from the snapshot)");
        }
        for c in lifted {
            if built.try_push(c).is_err() {
                break;
            }
        }

        self.last.clear();
        for c in built.iter().filter(|c| c.phase != ContactPhase::Up) {
            let _ = self.last.try_push(*c);
        }
        if !built.is_empty() || button != self.emitted_button || implicit > 0 {
            self.emitted_button = button;
            out.push(self.frame(t, built, button));
        }
    }

    fn frame(&self, t: Micros, contacts: Contacts, button: bool) -> Frame {
        Frame {
            device: self.device.id,
            t,
            contacts,
            button,
        }
    }
}

/// Copies `src` into `dst` without duplicate ids (first occurrence wins) until `dst` holds
/// `limit` contacts. Extra contacts are dropped.
fn dedup_into(dst: &mut RawContacts, src: &[RawContact], limit: usize) {
    for rc in src {
        if dst.len() >= limit {
            log::debug!("contacts beyond the announced count truncated");
            break;
        }
        if dst.iter().any(|d| d.id == rc.id) {
            log::debug!("duplicate contact id ignored");
            continue;
        }
        if dst.try_push(*rc).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceId;
    use crate::frame::RawContact;

    /// Counts heap allocations made by the current thread (inline, no allocation itself).
    mod counting {
        use std::alloc::{GlobalAlloc, Layout, System};
        use std::cell::Cell;

        thread_local! {
            static ALLOCS: Cell<usize> = const { Cell::new(0) };
        }

        pub struct Counting;

        // Test-only allocator hook: the one place these tests need `unsafe`.
        #[allow(unsafe_code)]
        // SAFETY: each method forwards to `System` with its arguments unchanged, so `System`'s
        // guarantees carry over. The only addition is a thread-local counter; `try_with` keeps it
        // from panicking during thread teardown, and it never allocates.
        unsafe impl GlobalAlloc for Counting {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
                // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract (valid, non-zero-sized
                // layout), and `System` is the allocator that contract refers to.
                unsafe { System.alloc(layout) }
            }
            unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
                // SAFETY: the caller guarantees `ptr` came from `alloc`/`realloc` with this `layout`,
                // and both forwarded to `System`, so `System.dealloc` is the matching free.
                unsafe { System.dealloc(ptr, layout) }
            }
            unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
                let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
                // SAFETY: the caller guarantees `ptr` is a live allocation from this allocator with
                // `layout`, and `new_size` is valid for it; both are forwarded to `System` unchanged.
                unsafe { System.realloc(ptr, layout, new_size) }
            }
        }

        pub fn allocations() -> usize {
            ALLOCS.with(|c| c.get())
        }
    }

    #[global_allocator]
    static GLOBAL: counting::Counting = counting::Counting;

    fn asm() -> FrameAssembler {
        FrameAssembler::new(DeviceInfo::mock(), LIFT_SILENCE)
    }

    #[test]
    fn report_gaps_around_the_lift_silence() {
        // Review HARD-02: a gap one millisecond short of the silence keeps the contact; the
        // silence itself lifts it, by timer or found on the next report.
        let s = LIFT_SILENCE.0;
        for (gap, lifted) in [(s - 1_000, false), (s, true), (s + 1_000, true)] {
            let mut a = asm();
            feed(&mut a, &report(0, Some(1), &[rc(0, 1, 1)]));
            let out = feed(&mut a, &report(gap, Some(1), &[rc(0, 1, 1)]));
            let ups = out
                .iter()
                .flat_map(|f| f.contacts.iter())
                .filter(|c| c.phase == ContactPhase::Up)
                .count();
            let fresh = out.last().map(|f| f.contacts[0].phase);
            if lifted {
                assert_eq!(fresh, Some(ContactPhase::Down), "gap {gap} µs: a new touch");
            } else {
                assert_eq!(ups, 0, "gap {gap} µs");
                assert_eq!(fresh, Some(ContactPhase::Move), "gap {gap} µs: same touch");
            }
        }
    }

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

    fn lift(id: u32, x: i32, y: i32) -> RawContact {
        RawContact {
            tip: false,
            ..rc(id, x, y)
        }
    }

    fn report(t: u64, cc: Option<u32>, contacts: &[RawContact]) -> RawReport {
        RawReport {
            device: DeviceId(1),
            t: Micros(t),
            scan_time: None,
            contact_count: cc,
            contacts: contacts.iter().copied().collect(),
            button: false,
        }
    }

    fn scanned(t: u64, scan: u16, cc: Option<u32>, contacts: &[RawContact]) -> RawReport {
        RawReport {
            scan_time: Some(scan),
            ..report(t, cc, contacts)
        }
    }

    /// Pushes one report and returns the frames it produced.
    fn feed(a: &mut FrameAssembler, r: &RawReport) -> Vec<Frame> {
        let mut out = Vec::new();
        a.push(r, &mut out);
        out
    }

    /// (id, phase) pairs of a frame, in order.
    fn shape(f: &Frame) -> Vec<(u32, ContactPhase)> {
        f.contacts.iter().map(|c| (c.id, c.phase)).collect()
    }

    fn ids(f: &Frame) -> Vec<u32> {
        f.contacts.iter().map(|c| c.id).collect()
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn parallel_report_emits_one_frame_in_mm() {
        let mut a = FrameAssembler::new(DeviceInfo::mock(), Micros::from_ms(40));
        let mut out = Vec::new();
        a.push(
            &report(0, Some(2), &[rc(0, 100, 65), rc(1, 500, 325)]),
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].contacts.len(), 2);
        assert!((out[0].contacts[0].pos.x - 10.0).abs() < 1e-3);
        assert!((out[0].contacts[1].pos.y - 32.5).abs() < 1e-3);
    }

    #[test]
    fn hybrid_reports_are_stitched() {
        let mut a = FrameAssembler::new(DeviceInfo::mock(), Micros::from_ms(40));
        let mut out = Vec::new();
        a.push(&report(0, Some(3), &[rc(0, 1, 1), rc(1, 2, 2)]), &mut out);
        assert!(out.is_empty());
        a.push(&report(10, Some(0), &[rc(2, 3, 3)]), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].contacts.len(), 3);
    }

    #[test]
    fn single_report_frame_converts_units_and_phases_down() {
        let mut a = asm();
        let out = feed(&mut a, &report(5, Some(1), &[rc(7, 1000, 650)]));
        assert_eq!(out.len(), 1);
        let f = &out[0];
        assert_eq!(f.device, DeviceId(1));
        assert_eq!(f.t, Micros(5));
        assert_eq!(shape(f), vec![(7, ContactPhase::Down)]);
        assert!(near(f.contacts[0].pos.x, 100.0) && near(f.contacts[0].pos.y, 65.0));
        assert!(f.contacts[0].confidence);
        assert_eq!(f.contacts[0].size, None);
    }

    #[test]
    fn second_frame_with_same_id_is_move_and_keeps_position_updates() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(3, 0, 0)]));
        let out = feed(&mut a, &report(10, Some(1), &[rc(3, 500, 325)]));
        assert_eq!(shape(&out[0]), vec![(3, ContactPhase::Move)]);
        assert!(near(out[0].contacts[0].pos.x, 50.0));
    }

    #[test]
    fn tip_switch_zero_emits_up_once_then_forgets_the_id() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(0, 10, 10)]));
        let out = feed(&mut a, &report(10, Some(1), &[lift(0, 10, 10)]));
        assert_eq!(shape(&out[0]), vec![(0, ContactPhase::Up)]);
        assert_eq!(
            a.next_deadline(),
            None,
            "nothing left touching after the lift"
        );
        let out = feed(&mut a, &report(20, Some(0), &[]));
        assert!(out.is_empty(), "no second Up for an already lifted contact");
    }

    #[test]
    fn tip_switch_zero_for_unknown_id_is_dropped_silently() {
        let mut a = asm();
        let out = feed(&mut a, &report(0, Some(1), &[lift(9, 10, 10)]));
        assert!(out.is_empty());
        assert_eq!(a.next_deadline(), None);
    }

    #[test]
    fn all_up_frame_lifts_every_contact_and_idle_reports_emit_nothing() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(2), &[rc(0, 1, 1), rc(1, 2, 2)]));
        let out = feed(
            &mut a,
            &report(10, Some(2), &[lift(0, 1, 1), lift(1, 2, 2)]),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(
            shape(&out[0]),
            vec![(0, ContactPhase::Up), (1, ContactPhase::Up)]
        );
        for t in [20, 30, 40] {
            assert!(
                feed(&mut a, &report(t, Some(0), &[])).is_empty(),
                "idle report must not emit"
            );
        }
    }

    #[test]
    fn empty_frame_lifts_everything_still_touching() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(4, 1, 1)]));
        let out = feed(&mut a, &report(10, Some(0), &[]));
        assert_eq!(out.len(), 1);
        assert_eq!(shape(&out[0]), vec![(4, ContactPhase::Up)]);
    }

    #[test]
    fn touching_contact_missing_from_complete_frame_is_lifted() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(2), &[rc(0, 1, 1), rc(1, 2, 2)]));
        let out = feed(&mut a, &report(10, Some(1), &[rc(0, 3, 3)]));
        assert_eq!(out.len(), 1);
        assert_eq!(
            shape(&out[0]),
            vec![(0, ContactPhase::Move), (1, ContactPhase::Up)]
        );
    }

    #[test]
    fn full_frame_leaves_lifts_implicit_and_stays_a_complete_snapshot() {
        let mut a = asm();
        let first: Vec<RawContact> = (0..10).map(|i| rc(i, 1, 1)).collect();
        feed(&mut a, &report(0, Some(10), &first));
        // 10 new ids and 10 lifted ids cannot share one frame. A lift-only frame first would be
        // an incomplete snapshot; instead the one frame lists the touching contacts and the
        // lifts are implied by absence.
        let second: Vec<RawContact> = (10..20).map(|i| rc(i, 1, 1)).collect();
        let out = feed(&mut a, &report(10, Some(10), &second));
        assert_eq!(out.len(), 1);
        assert_eq!(ids(&out[0]), (10..20).collect::<Vec<_>>());
        assert!(out[0]
            .contacts
            .iter()
            .all(|c| c.phase == ContactPhase::Down));
    }

    #[test]
    fn survivors_of_a_full_membership_change_are_never_shown_lifted() {
        // Review CORE-01: previous 0..10, next 0..5 + 10..15 (10 built + 5 lifts > capacity).
        let mut a = asm();
        let first: Vec<RawContact> = (0..10).map(|i| rc(i, 1, 1)).collect();
        feed(&mut a, &report(0, Some(10), &first));
        let second: Vec<RawContact> = (0..5).chain(10..15).map(|i| rc(i, 2, 2)).collect();
        let out = feed(&mut a, &report(10, Some(10), &second));
        assert_eq!(out.len(), 1, "one complete snapshot, no lift-only frame");
        let f = &out[0];
        assert_eq!(f.contacts.len(), 10);
        for c in &f.contacts {
            let want = if c.id < 5 {
                ContactPhase::Move
            } else {
                ContactPhase::Down
            };
            assert_eq!(c.phase, want, "id {}", c.id);
        }
        // 5..10 are absent: lifted by omission. They are forgotten, so they come back as Down.
        let out = feed(&mut a, &report(20, Some(1), &[rc(5, 1, 1)]));
        assert!(shape(&out[0]).contains(&(5, ContactPhase::Down)));
    }

    #[test]
    fn hybrid_frame_with_three_parts_completes_at_announced_unique_count() {
        let mut a = asm();
        assert!(feed(&mut a, &report(0, Some(4), &[rc(0, 1, 1)])).is_empty());
        assert!(feed(&mut a, &report(1, Some(0), &[rc(1, 2, 2)])).is_empty());
        let out = feed(&mut a, &report(2, Some(0), &[rc(2, 3, 3), rc(3, 4, 4)]));
        assert_eq!(out.len(), 1);
        assert_eq!(ids(&out[0]), vec![0, 1, 2, 3]);
        assert!(out[0]
            .contacts
            .iter()
            .all(|c| c.phase == ContactPhase::Down));
    }

    #[test]
    fn hybrid_frame_takes_time_of_its_first_part() {
        let mut a = asm();
        feed(&mut a, &report(100, Some(2), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(105, Some(0), &[rc(1, 1, 1)]));
        assert_eq!(out[0].t, Micros(100));
    }

    #[test]
    fn hybrid_frame_truncates_contacts_beyond_announced_count() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(2), &[rc(0, 1, 1)]));
        let out = feed(
            &mut a,
            &report(1, Some(0), &[rc(1, 2, 2), rc(2, 3, 3), rc(3, 4, 4)]),
        );
        assert_eq!(ids(&out[0]), vec![0, 1]);
    }

    #[test]
    fn parallel_report_truncates_more_contacts_than_announced() {
        let mut a = asm();
        let out = feed(
            &mut a,
            &report(0, Some(2), &[rc(0, 1, 1), rc(1, 2, 2), rc(2, 3, 3)]),
        );
        assert_eq!(ids(&out[0]), vec![0, 1]);
    }

    #[test]
    fn duplicate_ids_within_a_report_keep_the_first() {
        let mut a = asm();
        let out = feed(&mut a, &report(0, Some(2), &[rc(5, 100, 0), rc(5, 500, 0)]));
        assert_eq!(out[0].contacts.len(), 1);
        assert!(near(out[0].contacts[0].pos.x, 10.0));
    }

    #[test]
    fn duplicate_ids_across_hybrid_parts_keep_the_first() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(3), &[rc(0, 100, 0)]));
        // Id 0 repeats with a new position: the first occurrence wins, and only one more id is needed.
        let out = feed(
            &mut a,
            &report(1, Some(0), &[rc(0, 500, 0), rc(1, 200, 0), rc(2, 300, 0)]),
        );
        assert_eq!(ids(&out[0]), vec![0, 1, 2]);
        assert!(near(out[0].contacts[0].pos.x, 10.0));
    }

    #[test]
    fn hybrid_parts_with_only_duplicates_keep_the_frame_pending() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(2), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(1, Some(0), &[rc(0, 9, 9)]));
        assert!(
            out.is_empty(),
            "one unique id of two announced: still pending"
        );
        assert!(a.next_deadline().is_some());
    }

    #[test]
    fn new_first_report_flushes_lost_continuation_padded_from_last_frame() {
        let mut a = asm();
        feed(
            &mut a,
            &report(0, Some(3), &[rc(0, 100, 0), rc(1, 200, 0), rc(2, 300, 0)]),
        );
        // Continuation lost: a partial frame with only id 0 (moved) is pending.
        assert!(feed(&mut a, &report(10, Some(3), &[rc(0, 110, 0)])).is_empty());
        // Next frame starts: the partial one is flushed, missing ids 1 and 2 padded at last positions.
        let out = feed(
            &mut a,
            &report(20, Some(3), &[rc(0, 120, 0), rc(1, 200, 0), rc(2, 300, 0)]),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].t, Micros(10));
        assert_eq!(
            shape(&out[0]),
            vec![
                (0, ContactPhase::Move),
                (1, ContactPhase::Move),
                (2, ContactPhase::Move)
            ]
        );
        assert!(
            near(out[0].contacts[0].pos.x, 11.0),
            "received position used"
        );
        assert!(
            near(out[0].contacts[1].pos.x, 20.0),
            "missing id keeps last-known position"
        );
        assert_eq!(out[1].t, Micros(20));
    }

    #[test]
    fn flush_never_invents_contact_ids() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(0, 1, 1)]));
        feed(&mut a, &report(10, Some(3), &[rc(5, 1, 1)]));
        let out = feed(&mut a, &report(20, Some(1), &[rc(6, 1, 1)]));
        let all: Vec<u32> = out
            .iter()
            .flat_map(|f| f.contacts.iter().map(|c| c.id))
            .collect();
        assert!(
            all.iter().all(|id| [0, 5, 6].contains(id)),
            "only seen ids are emitted: {all:?}"
        );
    }

    #[test]
    fn partial_frame_without_any_contacts_is_dropped_not_padded() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(0, 1, 1)]));
        assert!(feed(&mut a, &report(10, Some(2), &[])).is_empty());
        let out = feed(&mut a, &report(20, Some(1), &[rc(0, 2, 2)]));
        assert_eq!(out.len(), 1, "no padded frame from an empty partial");
        assert_eq!(shape(&out[0]), vec![(0, ContactPhase::Move)]);
    }

    #[test]
    fn continuation_without_announced_count_is_ignored() {
        let mut a = asm();
        let out = feed(&mut a, &report(0, Some(0), &[rc(0, 1, 1)]));
        assert!(out.is_empty());
        assert_eq!(
            a.next_deadline(),
            None,
            "an ignored report does not start a contact set"
        );
    }

    #[test]
    fn continuation_after_completed_frame_is_ignored() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(2), &[rc(0, 1, 1), rc(1, 2, 2)]));
        let out = feed(&mut a, &report(5, Some(0), &[rc(2, 3, 3)]));
        assert!(out.is_empty());
    }

    #[test]
    fn report_with_count_above_capacity_is_rejected_and_keeps_state() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(10, Some(11), &[rc(1, 2, 2)]));
        assert!(out.is_empty());
        let out = feed(&mut a, &report(20, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(
            shape(&out[0]),
            vec![(0, ContactPhase::Move)],
            "previous contact set intact"
        );
    }

    #[test]
    fn report_count_at_capacity_is_accepted() {
        let mut a = asm();
        let contacts: Vec<RawContact> = (0..10).map(|i| rc(i, 1, 1)).collect();
        let out = feed(&mut a, &report(0, Some(10), &contacts));
        assert_eq!(out[0].contacts.len(), 10);
    }

    #[test]
    fn max_contacts_split_across_hybrid_parts() {
        let mut a = asm();
        let first: Vec<RawContact> = (0..5).map(|i| rc(i, 1, 1)).collect();
        let second: Vec<RawContact> = (5..10).map(|i| rc(i, 1, 1)).collect();
        assert!(feed(&mut a, &report(0, Some(10), &first)).is_empty());
        let out = feed(&mut a, &report(1, Some(0), &second));
        assert_eq!(out[0].contacts.len(), 10);
    }

    #[test]
    fn contact_count_none_treats_each_report_as_complete() {
        let mut a = asm();
        let out = feed(&mut a, &report(0, None, &[rc(0, 1, 1), rc(1, 2, 2)]));
        assert_eq!(out[0].contacts.len(), 2);
        let out = feed(&mut a, &report(10, None, &[rc(0, 1, 1)]));
        assert_eq!(
            out[0].contacts.len(),
            2,
            "id 1 went missing: lifted in the same frame"
        );
        assert_eq!(
            shape(&out[0]),
            vec![(0, ContactPhase::Move), (1, ContactPhase::Up)]
        );
    }

    #[test]
    fn contact_count_none_flushes_a_pending_hybrid_frame() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(3), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(10, None, &[rc(1, 2, 2)]));
        assert_eq!(out.len(), 2);
        assert_eq!(ids(&out[0]), vec![0], "partial frame flushed first");
        assert_eq!(
            shape(&out[1]),
            vec![(1, ContactPhase::Down), (0, ContactPhase::Up)]
        );
    }

    #[test]
    fn silence_timeout_lifts_everything_once_silence_elapsed() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(2), &[rc(0, 1, 1), rc(1, 2, 2)]));
        assert_eq!(a.next_deadline(), Some(Micros::from_ms(40)));
        let mut out = Vec::new();
        a.on_tick(Micros::from_ms(39), &mut out);
        assert!(out.is_empty(), "tick before the deadline emits nothing");
        a.on_tick(Micros::from_ms(40), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].t, Micros::from_ms(40));
        assert_eq!(
            shape(&out[0]),
            vec![(0, ContactPhase::Up), (1, ContactPhase::Up)]
        );
        assert_eq!(a.next_deadline(), None);
        out.clear();
        a.on_tick(Micros::from_ms(500), &mut out);
        assert!(out.is_empty(), "nothing active: no further frames");
    }

    #[test]
    fn silence_timeout_drops_stale_partial_frame() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(3), &[rc(0, 1, 1)]));
        assert!(
            a.next_deadline().is_some(),
            "a partial frame has a deadline"
        );
        let mut out = Vec::new();
        a.on_tick(Micros::from_ms(40), &mut out);
        assert!(out.is_empty(), "partial frame never touched the engine");
        assert_eq!(a.next_deadline(), None);
    }

    #[test]
    fn report_after_silence_lifts_previous_contacts_first() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(100_000, Some(1), &[rc(1, 2, 2)]));
        assert_eq!(out.len(), 2);
        assert_eq!(shape(&out[0]), vec![(0, ContactPhase::Up)]);
        assert_eq!(
            out[0].t,
            Micros::from_ms(40),
            "lift stamped at the silence deadline"
        );
        assert_eq!(shape(&out[1]), vec![(1, ContactPhase::Down)]);
        assert_eq!(out[1].t, Micros::from_ms(100));
    }

    #[test]
    fn report_exactly_at_silence_deadline_lifts_like_a_tick_at_that_instant() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(40_000, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(shape(&out[0]), vec![(0, ContactPhase::Up)]);
        assert_eq!(out[0].t, Micros::from_ms(40));
        assert_eq!(shape(&out[1]), vec![(0, ContactPhase::Down)]);
    }

    /// Output must not depend on when (or whether) `on_tick` is called: a synthesized lift is
    /// stamped at its deadline, so ticks at any cadence produce the same frames as no ticks.
    #[test]
    fn tick_cadence_does_not_change_output() {
        let script = [
            report(0, Some(2), &[rc(0, 1, 1), rc(1, 2, 2)]),
            report(10_000, Some(1), &[rc(0, 3, 3)]),
            report(200_000, Some(1), &[rc(5, 9, 9)]),
            report(240_000, Some(2), &[rc(5, 9, 9), rc(6, 1, 1)]),
            report(279_999, Some(0), &[]),
            report(400_000, Some(3), &[rc(7, 1, 1)]),
            report(430_000, Some(0), &[rc(8, 1, 1)]),
        ];
        let plain = {
            let mut a = asm();
            let mut out = Vec::new();
            for r in &script {
                a.push(r, &mut out);
            }
            out
        };
        for tick_every in [1_000u64, 7_000, 40_000, 90_000] {
            let mut a = asm();
            let mut out = Vec::new();
            let mut now = 0u64;
            for r in &script {
                while now + tick_every <= r.t.0 {
                    now += tick_every;
                    a.on_tick(Micros(now), &mut out);
                }
                a.push(r, &mut out);
            }
            a.on_tick(Micros(900_000), &mut out);
            assert_eq!(out, plain, "tick every {tick_every} µs changed the output");
        }
        let mut a = asm();
        let mut out = Vec::new();
        a.push(&script[0], &mut out);
        a.on_tick(Micros::from_ms(500), &mut out);
        assert_eq!(
            out[1].t,
            Micros::from_ms(40),
            "late tick stamps the deadline"
        );
    }

    #[test]
    fn same_timestamp_parts_are_not_split_by_silence() {
        let mut a = FrameAssembler::new(DeviceInfo::mock(), Micros::from_ms(1));
        feed(&mut a, &report(7, Some(2), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(7, Some(0), &[rc(1, 2, 2)]));
        assert_eq!(ids(&out[0]), vec![0, 1]);
    }

    #[test]
    fn flush_pads_only_up_to_the_announced_count() {
        let mut a = asm();
        let five: Vec<RawContact> = (0..5).map(|i| rc(i, 1, 1)).collect();
        feed(&mut a, &report(0, Some(5), &five));
        // Announces 3 contacts; only id 0 arrives, then a new frame starts.
        assert!(feed(&mut a, &report(10, Some(3), &[rc(0, 1, 1)])).is_empty());
        let out = feed(
            &mut a,
            &report(20, Some(3), &[rc(0, 1, 1), rc(1, 1, 1), rc(2, 1, 1)]),
        );
        let flushed = &out[0];
        let touching: Vec<u32> = flushed.touching().map(|c| c.id).collect();
        assert_eq!(
            touching,
            vec![0, 1, 2],
            "padding stops at the announced count"
        );
        let lifted: Vec<u32> = flushed
            .contacts
            .iter()
            .filter(|c| c.phase == ContactPhase::Up)
            .map(|c| c.id)
            .collect();
        assert_eq!(
            lifted,
            vec![3, 4],
            "touching contacts beyond the count lift"
        );
    }

    #[test]
    fn scan_time_gives_frame_time_in_100us_units() {
        let mut a = asm();
        let out = feed(&mut a, &scanned(5, 1000, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(out[0].t, Micros(5), "first scan value is a base: host time");
        let out = feed(&mut a, &scanned(9, 1025, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(
            out[0].t,
            Micros(5 + 25 * 100),
            "25 units (2.5 ms) after the base"
        );
    }

    #[test]
    fn scan_time_ignores_host_arrival_jitter() {
        let mut a = asm();
        feed(&mut a, &scanned(0, 0, Some(1), &[rc(0, 1, 1)]));
        // Burst: all three reports arrive at once, but the device clock advanced 10 ms per frame.
        let mut frames = Vec::new();
        a.push(&scanned(30, 100, Some(1), &[rc(0, 2, 2)]), &mut frames);
        a.push(&scanned(31, 200, Some(1), &[rc(0, 3, 3)]), &mut frames);
        a.push(&scanned(32, 300, Some(1), &[rc(0, 4, 4)]), &mut frames);
        let times: Vec<u64> = frames.iter().map(|f| f.t.0).collect();
        assert_eq!(
            times,
            vec![10_000, 20_000, 30_000],
            "100 units = 10 ms per frame, not host arrival"
        );
    }

    #[test]
    fn scan_time_wraps_at_16_bits() {
        let mut a = asm();
        feed(&mut a, &scanned(0, 65530, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &scanned(2, 4, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(
            out[0].t,
            Micros(10 * 100),
            "65530 → 4 is 10 units, not 65526"
        );
        let out = feed(&mut a, &scanned(3, 65535, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(
            out[0].t,
            Micros(10 * 100),
            "4 → 65535 is 5 units backwards: clock holds"
        );
    }

    #[test]
    fn scan_time_hybrid_parts_share_frame_time() {
        let mut a = asm();
        assert!(feed(&mut a, &scanned(0, 500, Some(2), &[rc(0, 1, 1)])).is_empty());
        let out = feed(&mut a, &scanned(1, 500, Some(0), &[rc(1, 2, 2)]));
        assert_eq!(out[0].t, Micros(0));
    }

    #[test]
    fn scan_time_going_backwards_is_out_of_order_and_keeps_clock() {
        let mut a = asm();
        feed(&mut a, &scanned(0, 1000, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &scanned(5, 1500, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(out[0].t, Micros(500 * 100), "forward 500 units from 1000");
        // Scan 900 after 1500 is a 600-unit rewind, i.e. a 64 936-unit forward step: not a wrap.
        let out = feed(&mut a, &scanned(6, 900, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(
            out[0].t,
            Micros(500 * 100),
            "rewound report keeps the last frame time"
        );
    }

    #[test]
    fn scan_wrap_is_decoded_across_the_longest_gap_a_200_ms_silence_keeps() {
        // 200 ms is the `finger_settle_ms` maximum. A 199 ms gap keeps the scan base, so the
        // 16-bit wrap inside it (65 000 → 1 454 is 1 990 units) is decoded, not read as backwards.
        let mut a = FrameAssembler::new(DeviceInfo::mock(), Micros::from_ms(200));
        feed(&mut a, &scanned(0, 65_000, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &scanned(199_000, 1_454, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(out[0].t, Micros(199_000));
    }

    #[test]
    fn gap_equal_to_the_200_ms_silence_resets_the_scan_base() {
        // Exactly the silence is a silence: the base is dropped and the report takes host time.
        // Decoding the same 16-bit step as a scan delta would give 199 ms instead.
        let mut a = FrameAssembler::new(DeviceInfo::mock(), Micros::from_ms(200));
        feed(&mut a, &scanned(0, 65_000, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &scanned(200_000, 1_454, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(out.last().unwrap().t, Micros::from_ms(200));
    }

    #[test]
    fn frame_times_never_decrease_when_host_time_goes_backwards() {
        let mut a = asm();
        feed(&mut a, &report(10, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(5, Some(1), &[rc(0, 2, 2)]));
        assert_eq!(out[0].t, Micros(10));
    }

    #[test]
    fn host_time_used_when_device_has_no_scan_time() {
        let mut a = asm();
        let out = feed(&mut a, &report(1234, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(out[0].t, Micros(1234));
    }

    #[test]
    fn scan_base_resets_after_silence_so_wrap_is_not_misread() {
        let mut a = asm();
        feed(&mut a, &scanned(0, 100, Some(1), &[rc(0, 1, 1)]));
        // 3 s later the 16-bit delta is ambiguous; silence resets the base, so the scan is a new base.
        let out = feed(&mut a, &scanned(3_000_000, 5000, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(
            out.last().unwrap().t,
            Micros::from_ms(3000),
            "fresh base at host time"
        );
    }

    #[test]
    fn id_reuse_after_lift_starts_a_new_contact() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(0, 1, 1)]));
        feed(&mut a, &report(10, Some(1), &[lift(0, 1, 1)]));
        let out = feed(&mut a, &report(20, Some(1), &[rc(0, 5, 5)]));
        assert_eq!(shape(&out[0]), vec![(0, ContactPhase::Down)]);
    }

    #[test]
    fn id_reuse_after_disappearing_contact_starts_a_new_contact() {
        let mut a = asm();
        feed(&mut a, &report(0, Some(1), &[rc(0, 1, 1)]));
        let out = feed(&mut a, &report(10, Some(1), &[rc(1, 1, 1)]));
        assert_eq!(
            shape(&out[0]),
            vec![(1, ContactPhase::Down), (0, ContactPhase::Up)]
        );
        let out = feed(&mut a, &report(20, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(
            shape(&out[0]),
            vec![(0, ContactPhase::Down), (1, ContactPhase::Up)]
        );
    }

    #[test]
    fn low_confidence_contact_is_kept_so_it_is_not_seen_as_new_later() {
        let mut a = asm();
        let palm = RawContact {
            confidence: false,
            ..rc(0, 1, 1)
        };
        let out = feed(&mut a, &report(0, Some(1), &[palm]));
        assert!(!out[0].contacts[0].confidence);
        let out = feed(&mut a, &report(10, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(shape(&out[0]), vec![(0, ContactPhase::Move)]);
    }

    #[test]
    fn report_of_other_device_is_ignored() {
        let mut a = asm();
        let other = RawReport {
            device: DeviceId(2),
            ..report(0, Some(1), &[rc(0, 1, 1)])
        };
        assert!(feed(&mut a, &other).is_empty());
        assert_eq!(a.next_deadline(), None);
    }

    #[test]
    fn out_of_range_raw_values_are_clamped_to_the_pad() {
        let mut a = asm();
        let out = feed(&mut a, &report(0, Some(1), &[rc(0, -500, 99_999)]));
        assert!(near(out[0].contacts[0].pos.x, 0.0));
        assert!(near(out[0].contacts[0].pos.y, 65.0));
    }

    #[test]
    fn extreme_values_do_not_panic_and_stay_finite() {
        let mut a = asm();
        let big = RawContact {
            id: u32::MAX,
            x: i32::MIN,
            y: i32::MAX,
            tip: true,
            confidence: true,
            width: Some(i32::MAX),
            height: Some(i32::MIN),
        };
        let out = feed(
            &mut a,
            &RawReport {
                t: Micros(u64::MAX),
                scan_time: Some(u16::MAX),
                ..report(0, Some(1), &[big])
            },
        );
        let c = out[0].contacts[0];
        assert!(c.pos.x.is_finite() && c.pos.y.is_finite());
        assert_eq!(c.size, Some(Vec2::new(100.0, 0.0)));
        let mut out = Vec::new();
        assert_eq!(
            a.next_deadline(),
            Some(Micros(u64::MAX)),
            "deadline saturates instead of overflowing"
        );
        a.on_tick(Micros(u64::MAX), &mut out);
    }

    #[test]
    fn non_finite_extent_becomes_zero_instead_of_nan() {
        let mut dev = DeviceInfo::mock();
        dev.x.extent_mm = f32::NAN;
        let mut a = FrameAssembler::new(dev, Micros::from_ms(40));
        let out = feed(&mut a, &report(0, Some(1), &[rc(0, 500, 325)]));
        assert_eq!(out[0].contacts[0].pos.x, 0.0);
        assert!(near(out[0].contacts[0].pos.y, 32.5));
    }

    #[test]
    fn inverted_logical_range_converts_over_its_ordered_span() {
        let mut dev = DeviceInfo::mock();
        dev.x.logical_min = 1000;
        dev.x.logical_max = 0;
        let mut a = FrameAssembler::new(dev, Micros::from_ms(40));
        let out = feed(&mut a, &report(0, Some(1), &[rc(0, 900, 0)]));
        assert!(near(out[0].contacts[0].pos.x, 90.0));
    }

    #[test]
    fn size_is_converted_only_when_width_and_height_are_reported() {
        let mut a = asm();
        let sized = RawContact {
            width: Some(500),
            height: Some(325),
            ..rc(0, 0, 0)
        };
        let half = RawContact {
            width: Some(500),
            ..rc(1, 0, 0)
        };
        let out = feed(&mut a, &report(0, Some(2), &[sized, half]));
        assert_eq!(out[0].contacts[0].size, Some(Vec2::new(50.0, 32.5)));
        assert_eq!(out[0].contacts[1].size, None);
    }

    #[test]
    fn reset_forgets_contacts_and_partial_frames_but_keeps_frame_clock() {
        let mut a = asm();
        feed(&mut a, &scanned(50, 10, Some(1), &[rc(0, 1, 1)]));
        feed(&mut a, &report(60, Some(3), &[rc(1, 1, 1)]));
        a.reset();
        assert_eq!(a.next_deadline(), None);
        let out = feed(&mut a, &report(70, Some(1), &[rc(0, 1, 1)]));
        assert_eq!(shape(&out[0]), vec![(0, ContactPhase::Down)]);
        assert!(
            out[0].t >= Micros(50),
            "frame time stays monotonic across reset"
        );
    }

    #[test]
    fn frame_times_are_non_decreasing_across_mixed_reports() {
        let mut a = asm();
        let reports = [
            scanned(0, 100, Some(2), &[rc(0, 1, 1)]),
            scanned(2, 100, Some(0), &[rc(1, 1, 1)]),
            scanned(3, 50, Some(1), &[rc(0, 1, 1)]),
            report(1, None, &[rc(0, 1, 1)]),
            scanned(4, 60000, Some(1), &[rc(0, 1, 1)]),
            scanned(5, 3, Some(1), &[rc(0, 1, 1)]),
        ];
        let mut out = Vec::new();
        for r in &reports {
            a.push(r, &mut out);
        }
        a.on_tick(Micros::from_ms(1000), &mut out);
        assert!(
            out.windows(2).all(|w| w[0].t <= w[1].t),
            "{:?}",
            out.iter().map(|f| f.t).collect::<Vec<_>>()
        );
    }

    #[test]
    fn button_state_follows_the_latest_report() {
        let mut a = asm();
        let pressed = RawReport {
            button: true,
            ..report(0, Some(1), &[rc(0, 1, 1)])
        };
        assert!(feed(&mut a, &pressed)[0].button);
        let out = feed(&mut a, &report(10, Some(1), &[rc(0, 1, 1)]));
        assert!(!out[0].button);
        let mut out = Vec::new();
        let pressed_again = RawReport {
            button: true,
            ..report(20, Some(1), &[rc(0, 1, 1)])
        };
        a.push(&pressed_again, &mut out);
        a.on_tick(Micros::from_ms(100), &mut out);
        assert!(
            !out.last().unwrap().button,
            "silence releases the button with the contacts"
        );
        assert_eq!(a.next_deadline(), None);
    }

    #[test]
    fn button_transitions_without_contacts_emit_frames() {
        // Review CORE-03.
        let mut a = asm();
        let empty = |t: u64, button: bool| RawReport {
            button,
            ..report(t, Some(0), &[])
        };
        assert!(
            feed(&mut a, &empty(0, false)).is_empty(),
            "no change, nothing"
        );
        let out = feed(&mut a, &empty(10, true));
        assert_eq!(out.len(), 1);
        assert!(out[0].button && out[0].contacts.is_empty());
        assert!(feed(&mut a, &empty(20, true)).is_empty(), "held, no change");
        let out = feed(&mut a, &empty(30, false));
        assert_eq!(out.len(), 1);
        assert!(!out[0].button);
        // Pressed, then silence: released once at the deadline.
        feed(&mut a, &empty(40, true));
        let deadline = a
            .next_deadline()
            .expect("held button keeps the device active");
        let mut out = Vec::new();
        a.on_tick(deadline, &mut out);
        assert_eq!(out.len(), 1);
        assert!(!out[0].button);
        assert_eq!(a.next_deadline(), None);
    }

    #[test]
    fn late_continuation_is_dropped_whether_or_not_tick_ran_first() {
        // Review CORE-02: report-only and tick-then-report give the same output.
        let run = |tick_first: bool| {
            let mut a = asm();
            let mut out = Vec::new();
            a.push(&report(0, Some(1), &[rc(0, 1, 1)]), &mut out);
            a.push(&report(1_000, Some(3), &[rc(1, 2, 2)]), &mut out);
            let late = a.next_deadline().unwrap();
            if tick_first {
                a.on_tick(late, &mut out);
            }
            a.push(&report(late.0, Some(0), &[rc(2, 3, 3)]), &mut out);
            a.push(&report(late.0 + 1_000, Some(1), &[rc(7, 4, 4)]), &mut out);
            out
        };
        let (pushed, ticked) = (run(false), run(true));
        assert_eq!(pushed, ticked);
        let lifts: Vec<_> = pushed
            .iter()
            .flat_map(|f| f.contacts.iter())
            .filter(|c| c.phase == ContactPhase::Up)
            .map(|c| c.id)
            .collect();
        assert_eq!(lifts, vec![0], "old contact lifted once");
        assert!(
            pushed.iter().all(|f| f.contacts.iter().all(|c| c.id != 2)),
            "stale continuation discarded"
        );
        assert_eq!(ids(pushed.last().unwrap()), vec![7]);
    }

    #[test]
    fn corrupt_scan_jump_cannot_run_ahead_of_host_time() {
        // Review CORE-04.
        let mut a = asm();
        feed(&mut a, &scanned(0, 0, Some(1), &[rc(0, 1, 1)]));
        // 30_000 units = 3 s of device time 8 ms after the base.
        let out = feed(&mut a, &scanned(8_000, 30_000, Some(1), &[rc(0, 2, 2)]));
        assert_eq!(out[0].t, Micros(8_000), "rebased on host time");
        let out = feed(&mut a, &scanned(16_000, 30_080, Some(1), &[rc(0, 3, 3)]));
        assert_eq!(
            out[0].t,
            Micros(16_000),
            "8 ms of scan time after the new base"
        );
    }

    #[test]
    fn scan_base_is_dropped_after_a_long_idle_gap_following_an_explicit_lift() {
        // Found in pre-merge review: lift by empty report (device inactive, no silence expiry),
        // then a new touch seconds later. Both gaps that read as "backwards" (4 s) and that
        // wrap (7 s) must start a fresh base on host time.
        for gap_ms in [4_000u64, 7_000] {
            let mut a = asm();
            feed(&mut a, &scanned(0, 0, Some(1), &[rc(0, 1, 1)]));
            feed(&mut a, &scanned(8_000, 80, Some(0), &[]));
            let t0 = 8_000 + gap_ms * 1000;
            let s0 = (80 + gap_ms * 10) as u16; // wraps at 65536 for 7 s
            let mut times = Vec::new();
            for k in 0..3u64 {
                let out = feed(
                    &mut a,
                    &scanned(
                        t0 + k * 8_000,
                        s0.wrapping_add((k * 80) as u16),
                        Some(1),
                        &[rc(1, 2, 2)],
                    ),
                );
                times.push(out[0].t.0);
            }
            assert_eq!(times, vec![t0, t0 + 8_000, t0 + 16_000], "gap {gap_ms} ms");
        }
    }

    #[test]
    fn scan_time_disappearing_drops_the_base() {
        let mut a = asm();
        feed(&mut a, &scanned(0, 0, Some(1), &[rc(0, 1, 1)]));
        feed(&mut a, &report(8_000, Some(1), &[rc(0, 2, 2)]));
        // Back with a value unrelated to the old base: a new base, not 3 s of delta.
        let out = feed(&mut a, &scanned(16_000, 30_000, Some(1), &[rc(0, 3, 3)]));
        assert_eq!(out[0].t, Micros(16_000));
    }

    /// Reports covering complete, hybrid, truncated, flushed, and silence-expired paths.
    fn steady_state_reports() -> Vec<RawReport> {
        (0..400u64)
            .map(|i| {
                let cs: Vec<RawContact> = (0..10)
                    .map(|k| rc(k, (i as i32 * 7 + k as i32) % 1000, 300))
                    .collect();
                // Every 16th report follows a silence longer than the 40 ms settle time.
                let t = i * 10 + (i / 16) * 100;
                let scan = (i * 100) as u16;
                match i % 8 {
                    0 => scanned(t, scan, Some(10), &cs),
                    1 => scanned(t, scan, Some(6), &cs[..5]),
                    2 => scanned(t, scan, Some(0), &cs[5..]),
                    3 => scanned(t, scan, Some(0), &[]),
                    4 => scanned(t, scan, Some(10), &cs[..5]),
                    5 => scanned(t, scan, Some(0), &[]),
                    6 => scanned(t, scan, Some(10), &cs),
                    _ => scanned(t, scan, Some(0), &[]),
                }
            })
            .collect()
    }

    #[test]
    fn push_and_tick_do_not_heap_allocate_in_steady_state() {
        let frames = steady_state_reports();
        let mut a = asm();
        let mut out = Vec::with_capacity(64);
        let before = counting::allocations();
        // Sanity: the counter sees ordinary allocations, so a zero below means something.
        drop(std::hint::black_box(Vec::<u8>::with_capacity(16)));
        assert!(
            counting::allocations() > before,
            "counting allocator is not active"
        );
        let before = counting::allocations();
        for r in &frames {
            out.clear();
            a.push(r, &mut out);
            a.on_tick(r.t, &mut out);
        }
        assert_eq!(
            counting::allocations() - before,
            0,
            "hot path must not allocate"
        );
    }

    /// Records whether each log record on this thread carried formatting arguments. Static text
    /// has none (`Arguments::as_str` is `Some`), so any record that fails that check formats.
    mod probe {
        use std::cell::Cell;
        use std::sync::atomic::{AtomicUsize, Ordering};

        thread_local! {
            pub static ARMED: Cell<bool> = const { Cell::new(false) };
        }
        pub static RECORDS: AtomicUsize = AtomicUsize::new(0);
        pub static FORMATTED: AtomicUsize = AtomicUsize::new(0);

        struct Probe;

        impl log::Log for Probe {
            fn enabled(&self, _: &log::Metadata<'_>) -> bool {
                true
            }
            fn log(&self, record: &log::Record<'_>) {
                if ARMED.try_with(|a| a.get()).unwrap_or(false) {
                    RECORDS.fetch_add(1, Ordering::Relaxed);
                    if record.args().as_str().is_none() {
                        FORMATTED.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            fn flush(&self) {}
        }

        static PROBE: Probe = Probe;

        /// Installs the probe once for the test binary and lets every record through.
        pub fn install() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                let _ = log::set_logger(&PROBE);
                log::set_max_level(log::LevelFilter::Trace);
            });
        }
    }

    #[test]
    fn hot_path_log_records_are_static_text() {
        // Debug records are reached on this path (truncation, duplicates, flushes, dropped
        // reports). Each must carry no formatting arguments, so nothing is formatted or allocated
        // there whatever the logger does with it.
        probe::install();
        let frames = steady_state_reports();
        let mut a = asm();
        let mut out = Vec::with_capacity(64);
        let (records, formatted) = (
            probe::RECORDS.load(std::sync::atomic::Ordering::Relaxed),
            probe::FORMATTED.load(std::sync::atomic::Ordering::Relaxed),
        );
        probe::ARMED.with(|a| a.set(true));
        for r in &frames {
            out.clear();
            a.push(r, &mut out);
            a.on_tick(r.t, &mut out);
        }
        probe::ARMED.with(|a| a.set(false));
        let new_records = probe::RECORDS.load(std::sync::atomic::Ordering::Relaxed) - records;
        let new_formatted = probe::FORMATTED.load(std::sync::atomic::Ordering::Relaxed) - formatted;
        assert!(new_records > 0, "the scenario must reach debug logging");
        assert_eq!(
            new_formatted, 0,
            "hot-path log records with formatting arguments"
        );
    }
}
