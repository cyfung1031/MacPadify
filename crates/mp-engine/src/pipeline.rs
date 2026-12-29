//! One device's pipeline, `FrameAssembler` → `Engine`, with the deadline order shared by the
//! agent and offline replay (docs/ARCHITECTURE.md §5).
//!
//! Both the assembler (silence lift) and the engine (tap window, cooldown, release delay) have
//! deadlines. Each must fire at its own time, earliest first, before the input that follows it is
//! processed; otherwise a late tick moves the engine clock past a lift that was due earlier and the
//! gesture is misjudged. [`DevicePipeline::run_due`] is that order. The agent's engine thread,
//! mp-replay and the pipeline tests all drive a device through this type, so an offline run sees
//! the events the agent produces.

use mp_core::{
    DeviceInfo, Frame, FrameAssembler, Micros, RawReport, LIFT_SILENCE, LIFT_SILENCE_PROVEN,
};

use crate::{Engine, EngineConfig, GestureEvent};

/// Most deadlines fired by one [`DevicePipeline::run_due`]. A deadline that never clears would
/// otherwise spin the caller.
pub const MAX_DUE_STEPS: usize = 1_000;

/// Deadlines were still pending after [`MAX_DUE_STEPS`] steps. The report or drain that hit the
/// limit has still been processed; the caller decides whether that is an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadlineLimit;

impl std::fmt::Display for DeadlineLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "deadlines did not clear after {MAX_DUE_STEPS} steps")
    }
}

impl std::error::Error for DeadlineLimit {}

/// The assembler and engine of one device.
///
/// Feeding a report, frame or tick straight into either field skips the deadlines that fall due
/// before it. Use [`push_report`](Self::push_report) and [`run_due`](Self::run_due) for that.
pub struct DevicePipeline {
    /// Frame assembly. Its silence lift is a deadline of the pipeline. Pushing a report into it
    /// directly skips the deadlines due before that report.
    pub assembler: FrameAssembler,
    /// Gesture recognition. Its tap, cooldown and release deadlines are deadlines of the pipeline.
    /// Ticking it directly skips the assembler's deadlines.
    pub engine: Engine,
}

/// The next deadline to fire, and which component it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    Assembler(Micros),
    Engine(Micros),
}

/// Picks the deadline to fire next among an assembler and an engine deadline, both bounded by
/// `until`. When they fall at the same instant the assembler goes first, so the lift is seen by
/// the engine before any engine timer at that instant.
fn select_due(asm: Option<Micros>, eng: Option<Micros>, until: Micros) -> Option<Due> {
    let asm = asm.filter(|d| *d <= until);
    let eng = eng.filter(|d| *d <= until);
    match (asm, eng) {
        (None, None) => None,
        (Some(a), Some(e)) if e < a => Some(Due::Engine(e)),
        (Some(a), _) => Some(Due::Assembler(a)),
        (None, Some(e)) => Some(Due::Engine(e)),
    }
}

impl DevicePipeline {
    /// A pipeline for `device` with the production lift silences ([`LIFT_SILENCE`], and
    /// [`LIFT_SILENCE_PROVEN`] once the device reports lifts itself).
    pub fn new(device: DeviceInfo, cfg: EngineConfig) -> Self {
        DevicePipeline {
            assembler: FrameAssembler::new(device, LIFT_SILENCE)
                .with_proven_silence(LIFT_SILENCE_PROVEN),
            engine: Engine::new(cfg),
        }
    }

    /// The earliest pending deadline of either kind.
    pub fn next_deadline(&self) -> Option<Micros> {
        [self.assembler.next_deadline(), self.engine.next_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Feeds one report. Deadlines up to the report's time run first ([`run_due`](Self::run_due)),
    /// then the report is assembled and its frames go to the engine. Frames are appended to
    /// `frames` and events to `events`; the caller clears them.
    ///
    /// If those deadlines hit the step limit, the report is still processed and the error is
    /// returned afterwards.
    pub fn push_report(
        &mut self,
        report: &RawReport,
        frames: &mut Vec<Frame>,
        events: &mut Vec<GestureEvent>,
    ) -> Result<(), DeadlineLimit> {
        let due = self.run_due(report.t, frames, events);
        let start = frames.len();
        self.assembler.push(report, frames);
        for f in &frames[start..] {
            self.engine.on_frame(f, events);
        }
        due
    }

    /// Fires every assembler and engine deadline up to and including `until`, earliest first, each
    /// at its own time. An assembler deadline due at the same instant as an engine deadline goes
    /// first. Frames the assembler produces are fed to the engine as they appear, and events are
    /// appended to `events`.
    ///
    /// At most [`MAX_DUE_STEPS`] deadlines fire. If some are still due after that many steps, the
    /// loop stops, leaves them pending and returns `Err(DeadlineLimit)`. The caller decides what
    /// that means: the agent logs it and carries on, mp-replay reports it as an error.
    pub fn run_due(
        &mut self,
        until: Micros,
        frames: &mut Vec<Frame>,
        events: &mut Vec<GestureEvent>,
    ) -> Result<(), DeadlineLimit> {
        self.run_due_bounded(until, MAX_DUE_STEPS, frames, events)
    }

    /// End of input: fires every remaining deadline, however far ahead it is, in the same order as
    /// [`run_due`](Self::run_due). When the input stops, the silence lifts the contacts first, and
    /// the engine's release and cooldown deadlines then expire at their own times.
    ///
    /// Same step limit as `run_due`: after [`MAX_DUE_STEPS`] steps it stops and returns
    /// `Err(DeadlineLimit)` with the deadlines still pending.
    pub fn drain(
        &mut self,
        frames: &mut Vec<Frame>,
        events: &mut Vec<GestureEvent>,
    ) -> Result<(), DeadlineLimit> {
        self.run_due(Micros(u64::MAX), frames, events)
    }

    /// [`run_due`](Self::run_due) with the step bound given explicitly.
    fn run_due_bounded(
        &mut self,
        until: Micros,
        max_steps: usize,
        frames: &mut Vec<Frame>,
        events: &mut Vec<GestureEvent>,
    ) -> Result<(), DeadlineLimit> {
        for _ in 0..max_steps {
            match select_due(
                self.assembler.next_deadline(),
                self.engine.next_deadline(),
                until,
            ) {
                None => return Ok(()),
                Some(Due::Engine(e)) => self.engine.on_tick(e, events),
                Some(Due::Assembler(a)) => {
                    let start = frames.len();
                    self.assembler.on_tick(a, frames);
                    for f in &frames[start..] {
                        self.engine.on_frame(f, events);
                    }
                }
            }
        }
        Err(DeadlineLimit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_config::Settings;
    use mp_core::{DeviceId, RawContact, RawContacts};

    fn pipeline() -> DevicePipeline {
        let device = DeviceInfo::mock();
        let mut settings = Settings::default();
        settings.bindings.tap_three = mp_config::Action::system(mp_config::SystemAction::Copy);
        let cfg = EngineConfig::compile(&settings, &device);
        DevicePipeline::new(device, cfg)
    }

    /// Three fingers at fixed positions, tip switch `tip`, one report at `t_ms`.
    fn three_fingers(t_ms: u64, tip: bool) -> RawReport {
        let mut contacts = RawContacts::new();
        for (id, x) in [(1, 200), (2, 300), (3, 400)] {
            contacts.push(RawContact {
                id,
                x,
                y: 300,
                tip,
                confidence: true,
                width: None,
                height: None,
                pressure: None,
            });
        }
        RawReport {
            device: DeviceId(1),
            t: Micros::from_ms(t_ms),
            scan_time: None,
            contact_count: Some(3),
            contacts,
            button: false,
        }
    }

    /// A three-finger tap lifted at 72 ms (gesture cooldown until 422 ms), then a second touch
    /// down at 100 ms: the assembler's silence lift is due at 140 ms, the cooldown at 422 ms.
    fn two_deadlines_pending() -> DevicePipeline {
        let mut p = pipeline();
        let (mut frames, mut events) = (Vec::new(), Vec::new());
        for t in [0, 8, 16, 32, 48] {
            p.push_report(&three_fingers(t, true), &mut frames, &mut events)
                .unwrap();
        }
        p.push_report(&three_fingers(72, false), &mut frames, &mut events)
            .unwrap();
        p.push_report(&three_fingers(100, true), &mut frames, &mut events)
            .unwrap();
        assert_eq!(p.assembler.next_deadline(), Some(Micros::from_ms(140)));
        assert_eq!(p.engine.next_deadline(), Some(Micros::from_ms(422)));
        p
    }

    /// An assembler and an engine deadline at the same instant: the assembler's lift fires first.
    /// Swapping the tie rule would let an engine timer see the contacts before they are lifted.
    #[test]
    fn equal_instant_assembler_deadline_goes_first() {
        let at = Some(Micros::from_ms(140));
        assert_eq!(
            select_due(at, at, Micros(u64::MAX)),
            Some(Due::Assembler(Micros::from_ms(140)))
        );
    }

    /// An engine deadline strictly earlier than the assembler's goes first.
    #[test]
    fn earlier_engine_deadline_goes_first() {
        assert_eq!(
            select_due(
                Some(Micros::from_ms(140)),
                Some(Micros::from_ms(120)),
                Micros(u64::MAX)
            ),
            Some(Due::Engine(Micros::from_ms(120)))
        );
    }

    /// Deadlines after `until` are not selected, and with none left there is nothing to fire.
    #[test]
    fn nothing_is_selected_after_until() {
        assert_eq!(
            select_due(
                Some(Micros::from_ms(140)),
                Some(Micros::from_ms(422)),
                Micros::from_ms(139)
            ),
            None
        );
    }

    /// The bound stops `run_due` after the given number of steps and reports it, with the rest
    /// still pending. The report or drain that hits it is not dropped.
    #[test]
    fn run_due_stops_at_the_step_limit_and_reports_it() {
        let mut p = two_deadlines_pending();
        let (mut frames, mut events) = (Vec::new(), Vec::new());

        assert_eq!(
            p.run_due_bounded(Micros(u64::MAX), 1, &mut frames, &mut events),
            Err(DeadlineLimit)
        );
        assert!(p.next_deadline().is_some(), "a deadline is still pending");

        assert_eq!(
            p.run_due_bounded(Micros(u64::MAX), 2, &mut frames, &mut events),
            Ok(())
        );
        assert_eq!(p.next_deadline(), None);
    }

    /// `run_due` fires nothing after `until`: the lift due at 140 ms waits for `until` = 140 ms.
    #[test]
    fn run_due_leaves_deadlines_after_until_alone() {
        let mut p = two_deadlines_pending();
        let (mut frames, mut events) = (Vec::new(), Vec::new());

        assert_eq!(
            p.run_due(Micros::from_ms(139), &mut frames, &mut events),
            Ok(())
        );
        assert_eq!(p.next_deadline(), Some(Micros::from_ms(140)));
        assert!(frames.is_empty() && events.is_empty());
    }
}
