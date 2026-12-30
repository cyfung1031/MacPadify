//! Robustness fuzz for the whole pipeline: raw HID-like reports → `FrameAssembler` → `Engine` →
//! `ActionMapper`. docs/TESTING.md §4.
//!
//! Each sequence comes from a fixed seed (xorshift64*), so a failure names its seed and replays
//! exactly. Every sequence is fed to two configurations: the defaults, and one with every gesture
//! switched on. For every run the test checks:
//! - nothing panics, and every frame position and engine delta is finite;
//! - per button, presses and releases alternate starting with a press (no double press, no
//!   release without one);
//! - after a final long silence with every timer run out, no button is still held;
//! - frame times and gesture event times never decrease (review HARD-03);
//! - one touch (from first contact until a frame with no contact left) produces at most one
//!   frame-driven discrete gesture (taps after a swipe, repeated desktop switches).
//!
//! These are robustness properties, not a semantic specification: the targeted scenarios and
//! metamorphic comparisons in `pipeline.rs` pin exact actions. The "every-gesture" configuration
//! enables every recognizer the settings can reach; it does not verify that each one is
//! implemented beyond not breaking these properties.
//!
//! `MP_FUZZ_ITERS=<n>` changes the sequence count (default 20 000) for longer soak runs. Zero is
//! rejected, so the fuzzer cannot be switched off by accident; a small positive count is allowed
//! for debugging, and the coverage check below applies from `MIN_COVERAGE_ITERS` sequences.

use std::collections::BTreeMap;
use std::sync::Arc;

use mp_actions::{ActionMapper, MapContext};
use mp_config::{
    Action, AppRule, DragStyle, FingerChoice, Gestures, Momentum, PageSwipe, SecondaryClick,
    Settings, SystemAction,
};
use mp_core::{
    AxisInfo, Button, DeviceId, DeviceInfo, Frame, FrameAssembler, Micros, OutputCommand,
    RawContact, RawContacts, RawReport, Vec2, LIFT_SILENCE,
};
use mp_engine::{Engine, EngineConfig, GestureEvent, GestureKind, Phase};

const DEFAULT_ITERS: usize = 20_000;
/// Mixed into every sequence seed, so the first N sequences are the same for any run length.
const SEED_BASE: u64 = 0x4D50_4655_5A5A_0000;
/// Upper bound on timer firings after the last step. Deadlines that never clear would hit it.
const MAX_TIMER_STEPS: usize = 100_000;
const BUTTONS: usize = 5;
/// Runs at least this long must show frames, events and presses happened at all.
const MIN_COVERAGE_ITERS: usize = 1_000;

fn iterations() -> usize {
    let n = std::env::var("MP_FUZZ_ITERS").map_or(DEFAULT_ITERS, |v| {
        v.trim()
            .parse()
            .expect("MP_FUZZ_ITERS must be a positive number")
    });
    assert!(
        n > 0,
        "MP_FUZZ_ITERS=0 would skip the fuzzer; unset it for the default {DEFAULT_ITERS}"
    );
    n
}

/// xorshift64* with a non-zero state. The seed goes through SplitMix64 first, so neighbouring
/// seeds give unrelated sequences.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        Rng((z ^ (z >> 31)) | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `0..n`, `n > 0`.
    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    /// True with probability `pct` percent.
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }

    /// Mostly values in `lo..=hi`, sometimes the i32 extremes, sometimes any bit pattern.
    fn coord(&mut self, lo: i32, hi: i32) -> i32 {
        match self.below(100) {
            0..=69 => lo + self.below((i64::from(hi) - i64::from(lo) + 1) as u64) as i32,
            70..=84 => self.pick(&[i32::MIN, i32::MAX, i32::MIN + 1, i32::MAX - 1, -1, 0]),
            _ => self.next_u64() as i32,
        }
    }
}

/// One thing that happens to the pipeline, in order.
enum Step {
    Report(Box<RawReport>),
    AssemblerTick(Micros),
    EngineTick(Micros),
    /// Device loss: the assembler and the engine both forget everything.
    Reset(Micros),
    /// Foreground window and DPI as the mapper sees them from here on.
    Context(MapContext<'static>),
}

/// Host time moves forward, stands still, goes backwards, jumps past every timeout, or lands at
/// the top of the `u64` range.
fn next_time(rng: &mut Rng, now: u64) -> u64 {
    match rng.below(100) {
        0..=19 => now,
        20..=64 => now.saturating_add(rng.below(20_000)),
        65..=74 => now.saturating_add(rng.below(400_000)),
        75..=84 => now.saturating_sub(rng.below(50_000)),
        85..=92 => now.saturating_add(rng.below(5_000_000)),
        93..=96 => now.saturating_add(rng.below(u64::MAX / 4)),
        97..=98 => rng.below(now.max(1)),
        _ => u64::MAX - rng.below(1_000),
    }
}

/// The fingers of a "smooth" sequence: a fixed count, each with a position, all drifting with
/// one velocity. Holds that stay put and slides that look like drags, not only noise.
struct Hand {
    pos: [(i32, i32); 5],
    count: usize,
    /// Raw units per report, applied to every finger on most reports.
    vel: (i32, i32),
}

fn gen_context(rng: &mut Rng) -> MapContext<'static> {
    MapContext {
        foreground_process: rng.pick(&[None, Some("chrome.exe"), Some("notepad.exe")]),
        dpi: rng.pick(&[96.0, 144.0, 0.0, -1.0, f32::NAN, f32::INFINITY, 1.0e-30]),
        shell: rng.pick(&[mp_config::Shell::Windows10, mp_config::Shell::Windows11]),
        sandbox: rng.chance(10),
        device: None,
    }
}

fn gen_report(rng: &mut Rng, t: u64, scan: &mut u16, hand: Option<&mut Hand>) -> RawReport {
    let device = if rng.chance(3) {
        DeviceId(2)
    } else {
        DeviceId(1)
    };
    let mut n = rng.below(11) as usize; // 0..=10 contacts: the capacity of a frame
    let mut contacts = RawContacts::new();
    let hand_seen = hand.is_some();
    match hand {
        Some(hand) => {
            if rng.chance(90) {
                n = hand.count;
            }
            let (vx, vy) = if rng.chance(70) { hand.vel } else { (0, 0) };
            for (i, p) in hand.pos.iter_mut().enumerate().take(n) {
                p.0 = (p.0 + vx + rng.below(7) as i32 - 3).clamp(0, 1000);
                p.1 = (p.1 + vy + rng.below(7) as i32 - 3).clamp(0, 650);
                contacts.push(RawContact {
                    id: i as u32,
                    x: p.0,
                    y: p.1,
                    tip: rng.chance(95),
                    confidence: rng.chance(95),
                    width: None,
                    height: None,
                    pressure: None,
                });
            }
        }
        None => {
            for _ in 0..n {
                let id = match rng.below(10) {
                    0..=6 => rng.below(6) as u32,
                    7..=8 => rng.below(20) as u32,
                    _ => rng.next_u64() as u32,
                };
                contacts.push(RawContact {
                    id,
                    x: rng.coord(0, 1000),
                    y: rng.coord(0, 650),
                    tip: rng.chance(85),
                    confidence: rng.chance(90),
                    width: rng.chance(40).then(|| rng.coord(0, 300)),
                    height: rng.chance(40).then(|| rng.coord(0, 300)),
                    pressure: rng.chance(40).then(|| rng.coord(0, 1000) as u16),
                });
            }
        }
    }
    // Smooth sequences usually announce the count they send; the rest get a random announcement,
    // which may be above the capacity or disagree with the contacts actually present.
    let announced = if rng.chance(15) {
        None
    } else if rng.chance(if hand_seen { 85 } else { 40 }) {
        Some(contacts.len() as u32)
    } else {
        Some(rng.below(13) as u32) // 0..=12, including counts above the capacity
    };
    let scan_time = if rng.chance(20) {
        None
    } else {
        *scan = if rng.chance(10) {
            rng.next_u64() as u16
        } else {
            scan.wrapping_add(rng.below(1200) as u16)
        };
        Some(*scan)
    };
    RawReport {
        device,
        t: Micros(t),
        scan_time,
        contact_count: announced,
        contacts,
        button: rng.chance(10),
    }
}

fn gen_steps(rng: &mut Rng) -> Vec<Step> {
    let count = 1 + rng.below(160) as usize;
    let smooth = rng.chance(40);
    let mut hand = Hand {
        pos: [(0, 0); 5].map(|_| (rng.below(1000) as i32, rng.below(650) as i32)),
        count: rng.pick(&[1, 2, 3, 3, 3, 4, 5]),
        vel: rng.pick(&[
            (0, 0),
            (0, 0),
            (8, 0),
            (-8, 0),
            (0, 8),
            (0, -8),
            (25, 5),
            (-12, -20),
        ]),
    };
    let mut now = rng.below(10_000_000) + 1_000_000;
    let mut scan = rng.next_u64() as u16;
    let mut steps = Vec::with_capacity(count);
    for _ in 0..count {
        now = next_time(rng, now);
        let step = match rng.below(100) {
            0..=79 => {
                let hand = smooth.then_some(&mut hand);
                Step::Report(Box::new(gen_report(rng, now, &mut scan, hand)))
            }
            80..=84 => Step::AssemblerTick(Micros(next_time(rng, now))),
            85..=93 => Step::EngineTick(Micros(next_time(rng, now))),
            94..=96 => Step::Context(gen_context(rng)),
            97..=98 => Step::Reset(Micros(now)),
            _ => Step::EngineTick(Micros(now)),
        };
        steps.push(step);
    }
    steps
}

fn random_axis(rng: &mut Rng) -> AxisInfo {
    let logical_min = rng.next_u64() as i32;
    let logical_max = match rng.below(10) {
        0..=1 => logical_min,
        2..=3 => rng.next_u64() as i32,
        _ => logical_min.saturating_add(rng.below(5_000) as i32),
    };
    AxisInfo {
        logical_min,
        logical_max,
        extent_mm: rng.pick(&[
            100.0,
            65.0,
            0.0,
            -3.0,
            f32::NAN,
            f32::INFINITY,
            1.0e30,
            0.001,
        ]),
    }
}

/// Mostly the mock pad. A quarter of the sequences get random axes, including degenerate ones.
fn random_device(rng: &mut Rng) -> DeviceInfo {
    let mut dev = DeviceInfo::mock();
    if rng.chance(25) {
        dev.x = random_axis(rng);
        dev.y = random_axis(rng);
    }
    dev
}

fn base_settings() -> Settings {
    let mut s = Settings::default();
    s.app_rules.push(AppRule {
        process: "chrome.exe".into(),
        disable_all: true,
        bindings: BTreeMap::new(),
    });
    s
}

/// Every gesture, but only the groups of features that the low bits of `i` say, as the agent has it.
fn some_groups_settings(i: usize) -> Settings {
    let mut s = every_gesture_settings(i & 16 != 0);
    s.point_click.enabled = i & 1 != 0;
    s.scroll_zoom.enabled = i & 2 != 0;
    s.gestures.enabled = i & 4 != 0;
    s.dragging.enabled = i & 8 != 0;
    s.in_effect()
}

/// Every gesture switched on: macpadify pointer and scroll engines, pinch, rotate, smart zoom,
/// every page/desktop/mission-control choice, and a binding on every gesture slot. `double_tap`
/// selects the double-tap drag instead of the three-finger drag, which has its own button logic.
fn every_gesture_settings(double_tap: bool) -> Settings {
    let mut s = base_settings();
    s.point_click.pointer_engine = mp_config::Engine::Macpadify;
    s.point_click.secondary_click = SecondaryClick::BottomLeft;
    s.point_click.tap_to_click = true;
    s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
    s.scroll_zoom.pinch_engine = mp_config::Engine::Macpadify;
    s.scroll_zoom.momentum = Momentum::Long;
    s.scroll_zoom.zoom_in_out = true;
    s.scroll_zoom.smart_zoom = true;
    s.scroll_zoom.rotate = true;
    s.gestures = Gestures {
        enabled: true,
        swipe_between_pages: PageSwipe::TwoOrThree,
        swipe_between_desktops: FingerChoice::Four,
        notification_center: true,
        mission_control: FingerChoice::Three,
        app_expose: FingerChoice::Four,
        launchpad: true,
        show_desktop: true,
    };
    s.dragging.style = if double_tap {
        DragStyle::DoubleTapLock
    } else {
        DragStyle::ThreeFinger
    };
    s.dragging.continue_with_two_fingers = true;
    s.dragging.max_jump_mm = 5.0;
    let b = &mut s.bindings;
    b.rotate_cw = Action::system(SystemAction::ZoomIn);
    b.rotate_ccw = Action::system(SystemAction::ZoomOut);
    b.tap_three = Action::system(SystemAction::LookUp);
    b.tap_four = Action::system(SystemAction::TaskView);
    b.swipe_up_three = Action::system(SystemAction::ShowAppWindows);
    b.swipe_down_three = Action::system(SystemAction::ShowDesktop);
    b.swipe_left_three = Action::system(SystemAction::BrowserBack);
    b.swipe_right_three = Action::system(SystemAction::BrowserForward);
    b.swipe_up_four = Action::system(SystemAction::SnapLeft);
    b.swipe_down_four = Action::system(SystemAction::Minimize);
    b.swipe_left_four = Action::system(SystemAction::NextDesktop);
    b.swipe_right_four = Action::system(SystemAction::PrevDesktop);
    s
}

fn button_index(b: Button) -> usize {
    match b {
        Button::Primary => 0,
        Button::Secondary => 1,
        Button::Middle => 2,
        Button::X1 => 3,
        Button::X2 => 4,
    }
}

/// Checks the press/release order of one output command and updates the held set.
fn track_button(label: &str, held: &mut [bool; BUTTONS], cmd: &OutputCommand) -> bool {
    match cmd {
        OutputCommand::Button { button, down } => {
            let i = button_index(*button);
            if *down {
                assert!(!held[i], "{label}: {button:?} pressed while already held");
            } else {
                assert!(held[i], "{label}: {button:?} released without a press");
            }
            held[i] = *down;
            *down
        }
        OutputCommand::ReleaseAll => {
            *held = [false; BUTTONS];
            false
        }
        OutputCommand::Move { .. }
        | OutputCommand::Wheel { .. }
        | OutputCommand::Zoom { .. }
        | OutputCommand::LookUp
        | OutputCommand::AppWindows
        | OutputCommand::DesktopSwipe(_)
        | OutputCommand::CloseTaskView
        | OutputCommand::Keys(_)
        | OutputCommand::Launch(_) => false,
    }
}

/// Whether the engine may count `c` as a finger: palms (low confidence, or a size over 15 mm)
/// and wild positions are tracked but never counted, so a touch of only those has ended.
/// Mirrors the tracker's palm rule (`mp-engine` tracker `PALM_SIZE_MM`, `SANE_POS_MM`). If it
/// ever counts a contact the tracker does not, the oracle sees a longer touch: stricter, never
/// looser.
fn may_count(c: &mp_core::Contact) -> bool {
    let finite = |v: Vec2| v.x.is_finite() && v.y.is_finite();
    c.confidence
        && finite(c.pos)
        && c.pos.x.abs() <= 1_000.0
        && c.pos.y.abs() <= 1_000.0
        && !c
            .size
            .is_some_and(|s| finite(s) && (s.x > 15.0 || s.y > 15.0))
}

fn assert_frame_finite(label: &str, frame: &Frame) {
    for c in &frame.contacts {
        assert!(
            c.pos.x.is_finite() && c.pos.y.is_finite(),
            "{label}: non-finite contact position {:?}",
            c.pos
        );
        if let Some(size) = c.size {
            assert!(
                size.x.is_finite() && size.y.is_finite(),
                "{label}: non-finite contact size {size:?}"
            );
        }
    }
}

/// Every float in an event must be finite. The match has no catch-all, so a new variant that
/// carries a float fails to compile here until it is checked.
fn assert_event_finite(label: &str, ev: &GestureEvent) {
    let finite = match ev.kind {
        GestureKind::PointerMove { delta }
        | GestureKind::Scroll { delta, .. }
        | GestureKind::Drag { delta } => delta.x.is_finite() && delta.y.is_finite(),
        GestureKind::Pinch { scale } => scale.is_finite(),
        GestureKind::Follow { mm, .. } => mm.is_finite(),
        GestureKind::Tap { .. }
        | GestureKind::DoubleTap { .. }
        | GestureKind::Click { .. }
        | GestureKind::PageSwipe { .. }
        | GestureKind::Rotate { .. }
        | GestureKind::Swipe { .. }
        | GestureKind::EdgeSwipeFromRight
        | GestureKind::ThumbPinch { .. } => true,
    };
    assert!(finite, "{label}: non-finite engine output {ev:?}");
}

/// Counts of what one run exercised, so the test cannot pass by doing nothing.
#[derive(Default)]
struct Coverage {
    frames: u64,
    events: u64,
    presses: u64,
}

/// One configuration of the pipeline, driven one step at a time.
struct Pipeline {
    label: String,
    asm: FrameAssembler,
    engine: Engine,
    mapper: ActionMapper,
    ctx: MapContext<'static>,
    frames: Vec<Frame>,
    events: Vec<GestureEvent>,
    held: [bool; BUTTONS],
    cov: Coverage,
    last_frame_t: Option<Micros>,
    last_event_t: Option<Micros>,
    /// Frame-driven discrete gestures, but for clicks, since the last frame with no contact
    /// touching.
    touch_discretes: usize,
    /// Tap-and-drag with drag lock is on.
    drag_lock: bool,
}

/// Next timer to fire.
enum Due {
    Assembler(Micros),
    Engine(Micros),
}

impl Pipeline {
    fn new(label: String, device: &DeviceInfo, settings: Settings) -> Self {
        let cfg = EngineConfig::compile(&settings, device);
        let drag_lock = settings.dragging.style == DragStyle::DoubleTapLock;
        Pipeline {
            label,
            asm: FrameAssembler::new(device.clone(), LIFT_SILENCE),
            engine: Engine::new(cfg),
            mapper: ActionMapper::new(Arc::new(settings)),
            ctx: MapContext::default(),
            frames: Vec::new(),
            events: Vec::new(),
            held: [false; BUTTONS],
            cov: Coverage::default(),
            last_frame_t: None,
            last_event_t: None,
            touch_discretes: 0,
            drag_lock,
        }
    }

    fn step(&mut self, step: &Step) {
        match step {
            Step::Report(r) => {
                self.asm.push(r, &mut self.frames);
                self.feed_frames();
            }
            Step::AssemblerTick(t) => {
                self.asm.on_tick(*t, &mut self.frames);
                self.feed_frames();
            }
            Step::EngineTick(t) => {
                self.engine.on_tick(*t, &mut self.events);
                self.map_events();
            }
            Step::Reset(t) => {
                // Device loss: a new device starts a new clock domain.
                self.touch_discretes = 0;
                self.last_frame_t = None;
                self.last_event_t = None;
                self.asm.reset();
                self.engine.reset(*t, &mut self.events);
                self.map_events();
            }
            Step::Context(c) => self.ctx = *c,
        }
    }

    fn feed_frames(&mut self) {
        let frames = std::mem::take(&mut self.frames);
        for frame in frames {
            assert_frame_finite(&self.label, &frame);
            if let Some(prev) = self.last_frame_t {
                assert!(
                    frame.t >= prev,
                    "{}: frame time went back from {prev:?} to {:?}",
                    self.label,
                    frame.t
                );
            }
            self.last_frame_t = Some(frame.t);
            self.cov.frames += 1;
            self.engine.on_frame(&frame, &mut self.events);
            for e in self.events.iter().filter(|e| e.phase == Phase::Discrete) {
                match e.kind {
                    // The secondary click of the two-finger tap before is owed until this touch
                    // shows that it is no second tap, so it can fall into this one.
                    GestureKind::Tap { fingers: 2 } => {}
                    // Every press of the button is a click of its own.
                    GestureKind::Click { .. } => {}
                    _ => self.touch_discretes += 1,
                }
            }
            assert!(
                self.touch_discretes <= 1,
                "{}: more than one discrete gesture in one touch: {:?}",
                self.label,
                self.events
            );
            // A touch ends when its fingers lift. A contact left alone may be a resting thumb,
            // which is not a finger, so the next hand landing around it is a new touch
            // (GESTURE_ENGINE.md §3). No discrete gesture needs fewer than two fingers.
            if frame.touching().filter(|c| may_count(c)).count() <= 1 {
                self.touch_discretes = 0;
            }
            self.map_events();
        }
    }

    fn map_events(&mut self) {
        for ev in self.events.drain(..) {
            assert_event_finite(&self.label, &ev);
            if let Some(prev) = self.last_event_t {
                assert!(
                    ev.t >= prev,
                    "{}: event time went back from {prev:?} to {:?}",
                    self.label,
                    ev.t
                );
            }
            self.last_event_t = Some(ev.t);
            self.cov.events += 1;
            let mapped = self.mapper.map(&ev, &self.ctx);
            for cmd in &mapped.commands {
                if track_button(&self.label, &mut self.held, cmd) {
                    self.cov.presses += 1;
                }
            }
        }
    }

    /// A long silence, then every timer until none is pending. Nothing may stay held.
    fn settle(&mut self) {
        for _ in 0..MAX_TIMER_STEPS {
            let due = match (self.asm.next_deadline(), self.engine.next_deadline()) {
                (None, None) => break,
                (Some(a), None) => Due::Assembler(a),
                (None, Some(e)) => Due::Engine(e),
                (Some(a), Some(e)) if e < a => Due::Engine(e),
                (Some(a), Some(_)) => Due::Assembler(a),
            };
            match due {
                Due::Assembler(t) => {
                    self.asm.on_tick(t, &mut self.frames);
                    self.feed_frames();
                }
                Due::Engine(t) => {
                    self.engine.on_tick(t, &mut self.events);
                    self.map_events();
                }
            }
        }
        if self.drag_lock {
            // A locked drag holds the button until a tap, or until the agent resets the engine
            // (lock screen, sleep, pause, unplugged).
            let now = self.last_event_t.unwrap_or(Micros::ZERO);
            self.engine.reset(now, &mut self.events);
            self.map_events();
        }
        assert!(
            self.asm.next_deadline().is_none() && self.engine.next_deadline().is_none(),
            "{}: timers still pending after {MAX_TIMER_STEPS} firings",
            self.label
        );
        assert_eq!(
            self.held, [false; BUTTONS],
            "{}: a button is still held after the final silence",
            self.label
        );
    }
}

#[test]
fn random_report_sequences_never_break_the_pipeline() {
    let iters = iterations();
    let mut total = Coverage::default();
    for i in 0..iters {
        let seed = SEED_BASE.wrapping_add(i as u64);
        let mut rng = Rng::new(seed);
        let device = random_device(&mut rng);
        let steps = gen_steps(&mut rng);
        let configs = [
            ("default", base_settings()),
            ("every-gesture", every_gesture_settings(i % 2 == 1)),
            ("some-groups", some_groups_settings(i)),
        ];
        for (name, settings) in configs {
            let mut p = Pipeline::new(format!("seed {seed:#x} ({name})"), &device, settings);
            for step in &steps {
                p.step(step);
            }
            p.settle();
            total.frames += p.cov.frames;
            total.events += p.cov.events;
            total.presses += p.cov.presses;
        }
    }
    if iters >= MIN_COVERAGE_ITERS {
        assert!(total.frames > 0, "fuzzer never produced a frame");
        assert!(total.events > 0, "fuzzer never produced a gesture event");
        assert!(total.presses > 0, "fuzzer never pressed a button");
    }
}
