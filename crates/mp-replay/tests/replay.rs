//! `mp_replay::replay` must process a recording exactly as the agent's engine thread does:
//! every assembler and engine deadline fires at its own time, earliest first, and the silence
//! at the end of the recording is run out (docs/ARCHITECTURE.md §5).

mod common;

use common::{contact, report, twelve_report_recording};
use mp_actions::{ActionMapper, MapContext};
use mp_config::Settings;
use mp_core::{
    Button, DeviceInfo, Frame, FrameAssembler, Micros, OutputCommand, RawReport, LIFT_SILENCE,
};
use mp_engine::{Engine, EngineConfig, GestureEvent, GestureKind, Phase};
use mp_replay::replay;

fn run(reports: Vec<RawReport>, settings: &Settings) -> Vec<GestureEvent> {
    replay(DeviceInfo::mock(), settings, reports.into_iter().map(Ok)).expect("replay")
}

/// Events as `(time µs, phase, kind)`, for exact comparison.
fn summary(events: &[GestureEvent]) -> Vec<(u64, Phase, GestureKind)> {
    events.iter().map(|e| (e.t.0, e.phase, e.kind)).collect()
}

/// Touch 2's silence lift (215 ms) must run before the cooldown deadline (422 ms) that falls
/// before the next report (480 ms). Firing the cooldown first would move the engine clock past the
/// lift, so the tap would look longer than `tap_max_duration` and be dropped.
#[test]
fn tap_lifted_after_an_earlier_cooldown_deadline_is_not_lost() {
    let events = run(twelve_report_recording(), &Settings::default());

    assert_eq!(
        summary(&events),
        vec![
            (72_000, Phase::Discrete, GestureKind::Tap { fingers: 3 }),
            (215_000, Phase::Discrete, GestureKind::Tap { fingers: 3 }),
        ]
    );
}

/// A recording that ends with three fingers still down: the agent would see the silence lift
/// 40 ms after the last report and end the drag after its 500 ms release delay, which releases
/// the button. Replay must run those deadlines out after the last report.
#[test]
fn recording_that_ends_mid_drag_ends_the_drag_and_releases_the_button() {
    let mut settings = Settings::default();
    settings.dragging.cursor_acceleration = 0.0;

    // Settle for 13 reports, then slide 3 raw units per report for 30 reports.
    let mut reports = Vec::new();
    let mut t_us = 0u64;
    let mut x_offset = 0;
    for step in 0..43 {
        if step >= 13 {
            x_offset += 3;
        }
        let hand = [
            contact(1, 200 + x_offset, 300, true),
            contact(2, 300 + x_offset, 300, true),
            contact(3, 400 + x_offset, 300, true),
        ];
        reports.push(report(t_us, &hand));
        t_us += 8_000;
    }
    let t_last = t_us - 8_000;

    let events = run(reports, &settings);

    let end = events
        .iter()
        .find(|e| e.phase == Phase::End && matches!(e.kind, GestureKind::Drag { .. }))
        .expect("drag End at end of recording");
    assert_eq!(
        end.t,
        Micros(t_last) + LIFT_SILENCE + Micros::from_ms(500),
        "release delay runs from the silence lift"
    );

    let mut mapper = ActionMapper::new(std::sync::Arc::new(settings));
    let ctx = MapContext {
        dpi: 96.0,
        ..Default::default()
    };
    let commands: Vec<OutputCommand> = events
        .iter()
        .flat_map(|e| mapper.map(e, &ctx).commands)
        .collect();
    let presses: Vec<bool> = commands
        .iter()
        .filter_map(|c| match c {
            OutputCommand::Button {
                button: Button::Primary,
                down,
            } => Some(*down),
            _ => None,
        })
        .collect();
    assert_eq!(presses, vec![true, false], "one press, then the button-up");
}

/// The agent's `run_due` (crates/mp-agent/src/engine_thread.rs), copied verbatim apart from the
/// wrapper: it fires the earliest due deadline of either kind before each report, and at the end
/// of the recording it runs out every deadline the silence leaves. Replay must order deadlines the
/// same way. Keep this copy in step with the agent until it calls the shared `DevicePipeline`.
fn agent_order(reports: &[RawReport]) -> Vec<GestureEvent> {
    const MAX_DUE_STEPS: usize = 1_000;
    let device = DeviceInfo::mock();
    let cfg = EngineConfig::compile(&Settings::default(), &device);
    let mut assembler = FrameAssembler::new(device, LIFT_SILENCE);
    let mut engine = Engine::new(cfg);
    let mut frames: Vec<Frame> = Vec::new();
    let mut events = Vec::new();

    fn run_due(
        assembler: &mut FrameAssembler,
        engine: &mut Engine,
        until: Micros,
        frames: &mut Vec<Frame>,
        events: &mut Vec<GestureEvent>,
    ) {
        for _ in 0..MAX_DUE_STEPS {
            let asm = assembler.next_deadline().filter(|d| *d <= until);
            let eng = engine.next_deadline().filter(|d| *d <= until);
            match (asm, eng) {
                (None, None) => return,
                (Some(a), Some(e)) if e < a => engine.on_tick(e, events),
                (None, Some(e)) => engine.on_tick(e, events),
                (Some(a), _) => {
                    let start = frames.len();
                    assembler.on_tick(a, frames);
                    for f in &frames[start..] {
                        engine.on_frame(f, events);
                    }
                }
            }
        }
        panic!("deadlines did not clear");
    }

    for report in reports {
        frames.clear();
        run_due(
            &mut assembler,
            &mut engine,
            report.t,
            &mut frames,
            &mut events,
        );
        let start = frames.len();
        assembler.push(report, &mut frames);
        for f in &frames[start..] {
            engine.on_frame(f, &mut events);
        }
    }
    frames.clear();
    let end = Micros(u64::MAX);
    run_due(&mut assembler, &mut engine, end, &mut frames, &mut events);
    events
}

/// Replay and the agent order agree on the 12-report recording.
#[test]
fn replay_orders_deadlines_like_the_agent() {
    let reports = twelve_report_recording();
    assert_eq!(
        summary(&run(reports.clone(), &Settings::default())),
        summary(&agent_order(&reports)),
    );
}
