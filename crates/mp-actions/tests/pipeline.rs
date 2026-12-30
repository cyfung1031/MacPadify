//! End-to-end pipeline: raw HID-like reports → `FrameAssembler` → `Engine` (tracker, arbiter,
//! recognizers) → `ActionMapper` → `OutputCommand` stream. docs/TESTING.md §3–4.
//!
//! No recordings exist yet, so the input is synthesized. Conventions:
//! - Device: `DeviceInfo::mock()`, 10 raw units per millimetre on both axes. Raw y grows downward.
//! - Reports every 8 ms with host time as the clock (no Scan Time), as `testkit` does.
//! - Settings are `Settings::default()` unless a test changes one value it names. Drag tests set
//!   `dragging.cursor_acceleration = 0`, which makes the transfer curve linear (factor 1.0 at the
//!   default `cursor_speed` of 0.5, gain 0.5 × 4^0.5), so the expected pixel counts are closed-form.
//! - Mapper context: 96 DPI. Expected pixels are `mm × 96 / 25.4`, rounded to the nearest whole
//!   pixel by the sub-pixel accumulator's final flush.

use std::sync::Arc;

use mp_actions::{ActionMapper, MapContext};
use mp_config::{Action, DragStyle, FingerChoice, KeyChord, LookUp, PageSwipe, Settings};
use mp_core::{
    Button, DesktopSwipe, DeviceId, DeviceInfo, Direction, Frame, KeyStroke, Micros, OutputCommand,
    RawContact, RawContacts, RawReport, Vec2, VirtualKey, MM_PER_INCH,
};
use mp_engine::{DevicePipeline, EngineConfig, GestureEvent, GestureKind, Phase, MAX_DUE_STEPS};

const DPI: f32 = 96.0;
const REPORT_MS: u64 = 8;
/// `dragging.release_delay_ms` default.
const RELEASE_DELAY: Micros = Micros::from_ms(500);

const VK_CTRL: u16 = 0x11;
const VK_ALT: u16 = 0x12;
const VK_TAB: u16 = 0x09;
const VK_WIN: u16 = 0x5B;
const VK_N: u16 = 0x4E;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;

/// Keys as `mp_actions::keys::parse_chord` emits them: every key down in order, then up in reverse.
fn chord(vks: &[u16]) -> OutputCommand {
    let mut keys: Vec<KeyStroke> = vks
        .iter()
        .map(|&vk| KeyStroke {
            vk: VirtualKey(vk),
            down: true,
        })
        .collect();
    keys.extend(vks.iter().rev().map(|&vk| KeyStroke {
        vk: VirtualKey(vk),
        down: false,
    }));
    OutputCommand::Keys(keys)
}

/// Expected whole pixels for a travel of `mm` (signed).
fn px_for_mm(mm: f32) -> i32 {
    (mm * DPI / MM_PER_INCH).round() as i32
}

fn linear_drag() -> Settings {
    let mut s = Settings::default();
    s.dragging.cursor_acceleration = 0.0;
    s
}

/// Drives the whole pipeline with a virtual clock and a virtual hand on the pad.
struct Pipeline {
    dp: DevicePipeline,
    mapper: ActionMapper,
    ctx: MapContext<'static>,
    now: Micros,
    /// Contacts currently on the pad, in raw device units. Lifted contacts are reported with
    /// `tip = false` once and then removed.
    hand: Vec<RawContact>,
    next_id: u32,
    frames: Vec<Frame>,
    pending: Vec<GestureEvent>,
    /// Every engine event in order.
    events: Vec<GestureEvent>,
    /// Every output command with the time of the event that produced it.
    out: Vec<(Micros, OutputCommand)>,
    /// Report period (`REPORT_MS` unless a metamorphic test changes it).
    period: Micros,
    /// Sends each hand as a hybrid frame: two contacts in the first report (announcing the full
    /// count), then one contact per continuation report, all at the same host time.
    hybrid: bool,
    /// Fires assembler deadlines from `advance_to`. Off: the silence expiry happens only inside
    /// the next `push` (implicit expiry); engine deadlines still fire.
    tick_assembler: bool,
}

impl Pipeline {
    fn new(settings: Settings) -> Self {
        let device = DeviceInfo::mock();
        let cfg = EngineConfig::compile(&settings, &device);
        Pipeline {
            dp: DevicePipeline::new(device, cfg),
            mapper: ActionMapper::new(Arc::new(settings)),
            ctx: MapContext {
                dpi: DPI,
                ..MapContext::default()
            },
            now: Micros::from_ms(1_000),
            hand: Vec::new(),
            next_id: 1,
            frames: Vec::new(),
            pending: Vec::new(),
            events: Vec::new(),
            out: Vec::new(),
            period: Micros::from_ms(REPORT_MS),
            hybrid: false,
            tick_assembler: true,
        }
    }

    /// Runs engine events through the mapper and records them.
    fn consume_pending(&mut self) {
        for ev in self.pending.drain(..) {
            let mapped = self.mapper.map(&ev, &self.ctx);
            self.out
                .extend(mapped.commands.into_iter().map(|c| (ev.t, c)));
            self.events.push(ev);
        }
    }

    fn feed_frames(&mut self) {
        for frame in self.frames.drain(..) {
            self.dp.engine.on_frame(&frame, &mut self.pending);
        }
        self.consume_pending();
    }

    /// Fires every assembler and engine deadline up to and including `t`, earliest first, with
    /// the same order as the agent (`DevicePipeline::run_due`).
    fn advance_to(&mut self, t: Micros) {
        if self.tick_assembler {
            // `run_due` feeds the assembler's frames to the engine itself: they are not fed again.
            let due = self.dp.run_due(t, &mut self.frames, &mut self.pending);
            self.frames.clear();
            self.consume_pending();
            due.expect("timers did not settle");
        } else {
            // Implicit expiry: the assembler's silence lift is left to the next push, and only the
            // engine's deadlines fire here.
            for _ in 0..MAX_DUE_STEPS {
                let Some(e) = self.dp.engine.next_deadline().filter(|d| *d <= t) else {
                    return;
                };
                self.dp.engine.on_tick(e, &mut self.pending);
                self.consume_pending();
            }
            panic!("timers did not settle before {t:?}");
        }
    }

    /// Sends the current hand as one parallel report at `now`, then advances the clock one period.
    fn report_hand(&mut self) {
        self.advance_to(self.now);
        let parts: Vec<&[RawContact]> = if self.hybrid && self.hand.len() > 2 {
            std::iter::once(&self.hand[..2])
                .chain(self.hand[2..].chunks(1))
                .collect()
        } else {
            vec![&self.hand[..]]
        };
        for (i, part) in parts.iter().enumerate() {
            let mut contacts = RawContacts::new();
            for c in *part {
                contacts.push(*c);
            }
            let report = RawReport {
                device: DeviceId(1),
                t: self.now,
                scan_time: None,
                contact_count: Some(if i == 0 { self.hand.len() as u32 } else { 0 }),
                contacts,
                button: false,
            };
            self.dp.assembler.push(&report, &mut self.frames);
        }
        self.feed_frames();
        self.now = self.now + self.period;
    }

    /// Puts fingers down at the given raw positions and reports them.
    fn place(&mut self, at: &[(i32, i32)]) {
        for &(x, y) in at {
            self.hand.push(RawContact {
                id: self.next_id,
                x,
                y,
                tip: true,
                confidence: true,
                width: None,
                height: None,
                pressure: None,
            });
            self.next_id += 1;
        }
        self.report_hand();
    }

    /// Keeps the hand still for `ms` (`ms / period` reports, at least one).
    fn hold(&mut self, ms: u64) {
        for _ in 0..(Micros::from_ms(ms).0 / self.period.0).max(1) {
            self.report_hand();
        }
    }

    /// Moves every finger by (`dx`, `dy`) raw units in `steps` equal reports.
    fn slide(&mut self, dx: i32, dy: i32, steps: i32) {
        assert!(
            dx % steps == 0 && dy % steps == 0,
            "slide {dx},{dy} must divide into {steps} whole raw-unit steps"
        );
        for _ in 0..steps {
            for c in &mut self.hand {
                c.x += dx / steps;
                c.y += dy / steps;
            }
            self.report_hand();
        }
    }

    /// Moves only the first `n` contacts on the pad by (`dx`, `dy`) raw units in `steps` reports.
    /// The rest stay where they are, as a resting thumb does.
    fn slide_first(&mut self, n: usize, dx: i32, dy: i32, steps: i32) {
        assert!(
            dx % steps == 0 && dy % steps == 0,
            "slide {dx},{dy} must divide into {steps} whole raw-unit steps"
        );
        for _ in 0..steps {
            for c in self.hand.iter_mut().take(n) {
                c.x += dx / steps;
                c.y += dy / steps;
            }
            self.report_hand();
        }
    }

    /// Reports every finger with tip switch released, then clears the hand.
    fn lift_all(&mut self) {
        for c in &mut self.hand {
            c.tip = false;
        }
        self.report_hand();
        self.hand.clear();
    }

    /// Lifts the last `n` contacts placed; the others stay down.
    fn lift_last(&mut self, n: usize) {
        let keep = self.hand.len() - n;
        for c in &mut self.hand[keep..] {
            c.tip = false;
        }
        self.report_hand();
        self.hand.truncate(keep);
    }

    /// Lets `ms` pass with no report.
    fn idle(&mut self, ms: u64) {
        self.now = self.now + Micros::from_ms(ms);
        self.advance_to(self.now);
    }

    /// Every output command. A swipe that moved the desktops counts as the shortcut for it, at its
    /// end; one that left the desktop as it was, as nothing.
    fn commands(&self) -> Vec<OutputCommand> {
        let mut to_next = None;
        let seen = self.out.iter().filter_map(|(_, c)| match c {
            OutputCommand::DesktopSwipe(DesktopSwipe::Begin { next, .. }) => {
                assert_eq!(to_next.replace(*next), None, "the one before has ended");
                None
            }
            OutputCommand::DesktopSwipe(DesktopSwipe::Move { .. }) => {
                assert!(to_next.is_some());
                None
            }
            OutputCommand::DesktopSwipe(DesktopSwipe::End { commit }) => {
                let key = if to_next.take().expect("begun") {
                    VK_RIGHT
                } else {
                    VK_LEFT
                };
                commit.then(|| chord(&[VK_CTRL, VK_WIN, key]))
            }
            c => Some(c.clone()),
        });
        let seen = seen.collect();
        assert_eq!(to_next, None, "every swipe ends");
        seen
    }

    /// Every event, a followed swipe as one [`GestureKind::Swipe`] at its end, if it counted.
    fn gestures(&self) -> Vec<GestureEvent> {
        let one = |e: &GestureEvent| match (e.kind, e.phase) {
            (GestureKind::Follow { fingers, dir, .. }, Phase::End) => Some(GestureEvent {
                t: e.t,
                phase: Phase::Discrete,
                kind: GestureKind::Swipe { fingers, dir },
            }),
            (GestureKind::Follow { .. }, _) => None,
            _ => Some(*e),
        };
        self.events.iter().filter_map(one).collect()
    }

    /// Sum of every `Move` command.
    fn moved_px(&self) -> (i32, i32) {
        self.out.iter().fold((0, 0), |(x, y), (_, c)| match c {
            OutputCommand::Move { dx, dy } => (x + dx, y + dy),
            _ => (x, y),
        })
    }

    fn drag_change_deltas(&self) -> Vec<Vec2> {
        self.events
            .iter()
            .filter_map(|e| match (e.phase, e.kind) {
                (Phase::Change, GestureKind::Drag { delta }) => Some(delta),
                _ => None,
            })
            .collect()
    }

    fn button_commands(&self) -> Vec<(Micros, bool)> {
        self.out
            .iter()
            .filter_map(|(t, c)| match c {
                OutputCommand::Button {
                    button: Button::Primary,
                    down,
                } => Some((*t, *down)),
                _ => None,
            })
            .collect()
    }
}

fn assert_mm_close(actual: f32, expected: f32, what: &str) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "{what}: expected {expected} mm, got {actual} mm"
    );
}

// ─────────────────────────── three-finger drag ───────────────────────────

/// Three fingers, 100 ms settle, 30 mm slide in 100 reports (0.3 mm each), lift.
///
/// Arming: travel reaches the 2 mm start distance at report 7 (2.1 mm), which is the Begin frame.
/// Reports 8..=100 are Change frames: 93 × 0.3 mm = 27.9 mm of finger travel reaches the cursor.
#[test]
fn three_finger_drag_presses_moves_by_finger_travel_and_releases_after_delay() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(100);
    let slide_start = p.now;
    p.slide(300, 0, 100);
    let t_lift = p.now;
    p.lift_all();

    // Still held one millisecond before the deadline, released at the deadline (via tick only).
    p.advance_to(t_lift + Micros::from_ms(499));
    assert_eq!(
        p.button_commands().len(),
        1,
        "release must wait for the delay"
    );
    p.advance_to(t_lift + RELEASE_DELAY);

    // Report 1 of the slide is at `slide_start`; report 7 is six periods later.
    let begin_t = slide_start + Micros::from_ms(6 * REPORT_MS);
    let first = p.events.first().expect("a drag begins");
    assert_eq!(first.phase, Phase::Begin);
    assert_eq!(first.kind, GestureKind::Drag { delta: Vec2::ZERO });
    assert_eq!(
        first.t, begin_t,
        "Begin at the report where travel reaches 2 mm"
    );

    let deltas = p.drag_change_deltas();
    assert_eq!(deltas.len(), 93, "one Change per report after Begin");
    for d in &deltas {
        assert_mm_close(d.x, 0.3, "per-report delta x");
        assert_mm_close(d.y, 0.0, "per-report delta y");
    }
    let total_mm: f32 = deltas.iter().map(|d| d.x).sum();
    assert_mm_close(total_mm, 27.9, "Change deltas sum to travel after Begin");

    assert_eq!(
        p.moved_px(),
        (px_for_mm(27.9), 0),
        "105 px right, none vertical"
    );
    assert_eq!(
        p.button_commands(),
        vec![(begin_t, true), (t_lift + RELEASE_DELAY, false)],
        "one press at Begin, one release at lift + release delay"
    );
    let last = p.events.last().expect("drag ends");
    assert_eq!((last.phase, last.t), (Phase::End, t_lift + RELEASE_DELAY));
    // The release is the last output, after every Move.
    assert!(matches!(
        p.out.last(),
        Some((
            _,
            OutputCommand::Button {
                button: Button::Primary,
                down: false
            }
        ))
    ));
}

/// Lift inside the 500 ms grace, re-place three fingers at a new spot, drag again. One press,
/// one release, and no motion from the placement itself.
#[test]
fn three_finger_drag_lift_and_replace_within_grace_is_one_press() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(100);
    let seg1_start = p.now;
    p.slide(90, 0, 30); // 9 mm over 30 reports: Begin at report 7, Change at reports 8..=30
    let t_lift1 = p.now;
    p.lift_all();

    p.idle(200); // inside the 500 ms grace
    assert_eq!(
        p.button_commands().len(),
        1,
        "still held during the grace period"
    );

    p.place(&[(500, 300), (600, 300), (700, 300)]);
    p.hold(100);
    p.slide(90, 0, 30); // another 9 mm
    let t_lift2 = p.now;
    p.lift_all();
    p.advance_to(t_lift2 + RELEASE_DELAY);

    let begin_t = seg1_start + Micros::from_ms(6 * REPORT_MS);
    assert_eq!(
        p.button_commands(),
        vec![(begin_t, true), (t_lift2 + RELEASE_DELAY, false)],
        "exactly one press and one release"
    );
    assert!(
        t_lift1 < t_lift2,
        "the second lift must come after the first"
    );
    let begins = p.events.iter().filter(|e| e.phase == Phase::Begin).count();
    assert_eq!(
        begins, 1,
        "re-placing fingers resumes the drag, it does not begin a new one"
    );
    // Segment 1 contributes reports 8..=30 (23 × 0.3 mm). Segment 2 contributes all 30 slide
    // reports. The placement itself moves nothing.
    assert_eq!(p.moved_px(), (px_for_mm(6.9 + 9.0), 0));
}

/// Device goes silent mid-drag. The assembler lifts everything at `last report + 40 ms`
/// (`finger_settle_ms`), and the drag releases one release delay later.
#[test]
fn three_finger_drag_releases_when_device_goes_silent_mid_drag() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(100);
    p.slide(300, 0, 100);
    let t_last = p.now.saturating_sub(Micros::from_ms(REPORT_MS));

    p.advance_to(t_last + Micros::from_ms(539));
    assert_eq!(
        p.button_commands().len(),
        1,
        "held until silence + release delay"
    );
    p.advance_to(t_last + Micros::from_ms(540));

    assert_eq!(
        p.button_commands().last().copied(),
        Some((t_last + Micros::from_ms(540), false)),
        "release at last report + 40 ms silence + 500 ms release delay"
    );
    assert_eq!(p.moved_px(), (px_for_mm(27.9), 0));
    assert_eq!(p.button_commands().len(), 2);
}

/// Review HARD-02: the lift silence is a device-liveness constant, not the user's settle
/// quarantine. With the slowest settle (200 ms) a silent device still lifts after 40 ms.
#[test]
fn lift_silence_does_not_follow_finger_settle() {
    let mut s = linear_drag();
    s.advanced.finger_settle_ms = 200;
    let mut p = Pipeline::new(s);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(250);
    p.slide(300, 0, 100);
    let t_last = p.now.saturating_sub(Micros::from_ms(REPORT_MS));
    p.advance_to(t_last + Micros::from_ms(540));
    assert_eq!(
        p.button_commands().last().copied(),
        Some((t_last + Micros::from_ms(540), false)),
        "release at last report + 40 ms lift silence + 500 ms release delay, settle 200 ms"
    );
}

/// Three-finger drag with three-finger swipe absent (the default): a three-finger motion with
/// drag enabled must become a drag. It must never produce a `Swipe` event or keystrokes.
#[test]
fn three_finger_motion_with_drag_enabled_is_a_drag_never_a_swipe() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(400, 500), (500, 500), (600, 500)]);
    p.hold(60);
    p.slide(0, -240, 80); // 24 mm up over 80 reports
    let t_lift = p.now;
    p.lift_all();
    p.advance_to(t_lift + RELEASE_DELAY);

    assert!(
        p.events
            .iter()
            .all(|e| matches!(e.kind, GestureKind::Drag { .. })),
        "only drag events: {:?}",
        p.events
    );
    assert!(
        p.out
            .iter()
            .all(|(_, c)| !matches!(c, OutputCommand::Keys(_))),
        "no keystrokes"
    );
    // Begin at report 7 (2.1 mm). Changes at reports 8..=80: 73 × 0.3 mm = 21.9 mm up.
    assert_eq!(p.moved_px(), (0, px_for_mm(-21.9)));
    assert_eq!(p.button_commands().len(), 2);
}

// ───────────────────────────────── taps ─────────────────────────────────

/// Three-finger tap with default settings: Look up, once, and Windows leaves the tap alone.
#[test]
fn three_finger_tap_looks_up_by_default() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(40);
    p.lift_all();
    p.idle(10);

    assert_eq!(p.commands(), [OutputCommand::LookUp]);
    let plan = mp_config::SystemPlan::from_settings(&Settings::default());
    assert_eq!(
        plan.0[&mp_config::SystemTouchpadKey::ThreeFingerTapEnabled],
        0
    );
}

/// The same tap with a custom look up action runs it once.
#[test]
fn three_finger_tap_runs_a_custom_look_up_action() {
    let mut s = Settings::default();
    s.bindings.look_up = Action::Keys {
        chord: KeyChord::new("Win+S"),
    };
    let mut p = Pipeline::new(s);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(40);
    let t_lift = p.now;
    p.lift_all();
    p.idle(10);

    assert_eq!(p.events.len(), 1, "{:?}", p.events);
    assert_eq!(p.events[0].kind, GestureKind::Tap { fingers: 3 });
    assert_eq!(p.events[0].t, t_lift);
    assert_eq!(p.commands().len(), 1);
}

/// Three-finger tap with look up turned off and a `tap_three` chord: the chord is sent once.
#[test]
fn three_finger_tap_sends_the_tap_three_chord_when_look_up_is_off() {
    let mut s = Settings::default();
    s.point_click.look_up = LookUp::Off;
    s.bindings.tap_three = Action::Keys {
        chord: KeyChord::new("Win+Tab"),
    };
    let mut p = Pipeline::new(s);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(40);
    p.lift_all();
    p.idle(10);

    assert_eq!(p.events.len(), 1, "{:?}", p.events);
    assert_eq!(p.events[0].kind, GestureKind::Tap { fingers: 3 });
    assert_eq!(p.commands(), vec![chord(&[VK_WIN, VK_TAB])]);
}

// ──────────────────────────────── swipes ────────────────────────────────

/// Places `fingers` fingers side by side, holds, slides them by (`dx`, `dy`) raw units over 80
/// reports (24 mm max), and lifts. Fingers sit at y = 320 raw (32 mm) so vertical slides stay
/// on the pad.
fn swipe(fingers: usize, dx: i32, dy: i32, settings: Settings) -> Pipeline {
    let xs = [400, 500, 600, 700];
    let at: Vec<(i32, i32)> = xs[..fingers].iter().map(|&x| (x, 320)).collect();
    let mut p = Pipeline::new(settings);
    p.place(&at);
    p.hold(60);
    p.slide(dx, dy, 80); // 3 raw units (0.3 mm) per report
    p.lift_all();
    p.idle(600);
    p
}

fn assert_single_swipe(p: &Pipeline, fingers: u8, dir: Direction) {
    let gestures = p.gestures();
    assert_eq!(gestures.len(), 1, "exactly one gesture: {gestures:?}");
    assert_eq!(gestures[0].phase, Phase::Discrete);
    assert_eq!(
        gestures[0].kind,
        GestureKind::Swipe { fingers, dir },
        "swipe event"
    );
}

/// Four-finger defaults: left and right go to desktops (`NextDesktop` on left, `PrevDesktop` on
/// right), up goes to Mission Control (Task View), down goes to App Exposé (Win+Tab).
#[test]
fn four_finger_swipe_left_switches_to_next_desktop() {
    let p = swipe(4, -240, 0, Settings::default());
    assert_single_swipe(&p, 4, Direction::Left);
    assert_eq!(p.commands(), vec![chord(&[VK_CTRL, VK_WIN, VK_RIGHT])]);
}

#[test]
fn four_finger_swipe_right_switches_to_previous_desktop() {
    let p = swipe(4, 240, 0, Settings::default());
    assert_single_swipe(&p, 4, Direction::Right);
    assert_eq!(p.commands(), vec![chord(&[VK_CTRL, VK_WIN, VK_LEFT])]);
}

#[test]
fn four_finger_swipe_up_opens_task_view() {
    let p = swipe(4, 0, -240, Settings::default());
    assert_single_swipe(&p, 4, Direction::Up);
    assert_eq!(p.commands(), vec![chord(&[VK_WIN, VK_TAB])]);
}

#[test]
fn four_finger_swipe_down_opens_app_expose() {
    let p = swipe(4, 0, 240, Settings::default());
    assert_single_swipe(&p, 4, Direction::Down);
    assert_eq!(p.commands(), [OutputCommand::AppWindows]);
}

/// Three-finger swipes exist only when drag is off (drag claims three fingers, so
/// `validate::normalize` removes three-finger swipe choices otherwise). With page swipe on three
/// fingers, left and right use the page bindings. Up and down use the explicit three-finger
/// bindings.
#[test]
fn three_finger_swipes_with_drag_off_send_their_bound_chords() {
    let mut s = Settings::default();
    s.dragging.style = DragStyle::Off;
    s.gestures.swipe_between_pages = PageSwipe::Three;
    s.bindings.swipe_pages_left = Action::Keys {
        chord: KeyChord::new("Alt+Left"),
    };
    s.bindings.swipe_pages_right = Action::Keys {
        chord: KeyChord::new("Alt+Right"),
    };
    s.bindings.swipe_up_three = Action::Keys {
        chord: KeyChord::new("Win+Up"),
    };
    s.bindings.swipe_down_three = Action::Keys {
        chord: KeyChord::new("Win+Down"),
    };

    let cases = [
        (-240, 0, Direction::Left, chord(&[VK_ALT, VK_LEFT])),
        (240, 0, Direction::Right, chord(&[VK_ALT, VK_RIGHT])),
        (0, -240, Direction::Up, chord(&[VK_WIN, VK_UP])),
        (0, 240, Direction::Down, chord(&[VK_WIN, VK_DOWN])),
    ];
    for (dx, dy, dir, expected) in cases {
        let p = swipe(3, dx, dy, s.clone());
        assert_single_swipe(&p, 3, dir);
        assert_eq!(p.commands(), vec![expected], "{dir:?}");
    }
}

/// What the hand does to the finger count before the swipe starts.
#[derive(Clone, Copy, Debug)]
enum CountChange {
    None,
    LiftOne,
    LandOne,
}

/// Drag off, so three-finger swipes exist. Both three- and four-finger swipes are listened to,
/// and the other four-finger gestures are set explicitly so the set does not depend on defaults.
fn both_counts_swipe() -> Settings {
    let mut s = Settings::default();
    s.dragging.style = DragStyle::Off;
    s.gestures.swipe_between_desktops = FingerChoice::Three;
    s.gestures.mission_control = FingerChoice::Four;
    s.gestures.app_expose = FingerChoice::Four;
    s
}

/// A swipe anchors once every finger has settled. A count change after that, before the swipe
/// fires, cancels it, and the touch cannot re-anchor on the fingers that remain (GESTURE_ENGINE.md
/// §4.2): nothing fires until every finger lifts. The controls show the same swipe fires with no
/// count change, so the negative rows test the rule and not the configuration. The drift row is a
/// sub-threshold move before the lift (6 mm, under the 12 mm swipe distance): a recognizer that
/// re-anchored on the lift would count the three-finger swipe from there and fire.
#[test]
fn count_change_on_an_anchored_swipe_cancels_it_for_the_whole_touch() {
    // (what, fingers down, drift in raw x before the change, change, expected swipe fingers)
    let cases: [(&str, usize, i32, CountChange, Option<u8>); 5] = [
        (
            "control: three down, swipe",
            3,
            0,
            CountChange::None,
            Some(3),
        ),
        (
            "control: four down, swipe",
            4,
            0,
            CountChange::None,
            Some(4),
        ),
        (
            "four down, lift one, swipe three",
            4,
            0,
            CountChange::LiftOne,
            None,
        ),
        (
            "three down, land one, swipe four",
            3,
            0,
            CountChange::LandOne,
            None,
        ),
        (
            "four down, drift 6 mm, lift one, swipe three",
            4,
            -60,
            CountChange::LiftOne,
            None,
        ),
    ];
    let mut failures = Vec::new();
    for (what, down, drift, change, expected) in cases {
        let mut p = Pipeline::new(both_counts_swipe());
        let xs = [400, 500, 600, 700];
        let at: Vec<(i32, i32)> = xs[..down].iter().map(|&x| (x, 320)).collect();
        p.place(&at);
        p.hold(100);
        if drift != 0 {
            p.slide_over(drift, 0, 80);
        }
        match change {
            CountChange::None => {}
            CountChange::LiftOne => p.lift_last(1),
            CountChange::LandOne => p.place(&[(xs[down], 320)]),
        }
        p.hold(60);
        p.slide_over(-240, 0, 640);
        p.lift_all();
        p.idle(600);
        let want: Vec<GestureKind> = expected
            .map(|fingers| GestureKind::Swipe {
                fingers,
                dir: Direction::Left,
            })
            .into_iter()
            .collect();
        let got = swipes_of(&p.gestures());
        if got != want {
            failures.push(format!("{what}: got {got:?}, want {want:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A count change after a swipe has fired does not fire a second gesture, whichever count the
/// remaining fingers have. This pins the count-change path. The spent guard, which blocks a
/// repeat without any count change, is pinned by `one_touch_fires_one_swipe_even_with_no_cooldown`.
#[test]
fn committed_swipe_is_not_switched_by_a_later_count_change() {
    let mut p = Pipeline::new(both_counts_swipe());
    p.place(&[(400, 320), (500, 320), (600, 320), (700, 320)]);
    p.hold(100);
    p.slide_over(-240, 0, 640);
    p.lift_last(1);
    p.hold(60);
    p.slide_over(-240, 0, 640);
    p.lift_all();
    p.idle(600);
    assert_eq!(
        swipes_of(&p.gestures()),
        vec![GestureKind::Swipe {
            fingers: 4,
            dir: Direction::Left
        }],
        "{:?}",
        p.events
    );
}

/// One touch fires at most one discrete gesture (arbiter `spent`, GESTURE_ENGINE.md §5). With the
/// cooldown off, the recognizer re-anchors after it fires, so the second slide would fire again
/// if the touch were not spent. No count change happens here.
#[test]
fn one_touch_fires_one_swipe_even_with_no_cooldown() {
    let mut s = both_counts_swipe();
    s.advanced.gesture_cooldown_ms = 0;
    let mut p = Pipeline::new(s);
    p.place(&[(400, 320), (500, 320), (600, 320)]);
    p.hold(100);
    p.slide_over(-240, 0, 640);
    p.slide_over(-240, 0, 640);
    p.lift_all();
    p.idle(600);
    assert_eq!(
        swipes_of(&p.gestures()),
        vec![GestureKind::Swipe {
            fingers: 3,
            dir: Direction::Left
        }],
        "{:?}",
        p.events
    );
}

fn swipes_of(events: &[GestureEvent]) -> Vec<GestureKind> {
    events
        .iter()
        .filter(|e| matches!(e.kind, GestureKind::Swipe { .. }))
        .map(|e| e.kind)
        .collect()
}

// ─────────────────────────── no MacPadify output ───────────────────────────

/// One finger moving with the pointer engine on Windows: nothing is sent.
#[test]
fn one_finger_motion_produces_no_output_left_to_windows() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(500, 300)]);
    p.hold(40);
    p.slide(300, 0, 100); // 30 mm
    p.lift_all();
    p.idle(600);

    assert!(p.events.is_empty(), "no gesture: {:?}", p.events);
    assert!(p.out.is_empty(), "no output: {:?}", p.out);
}

/// Two fingers panning in the middle of the pad: scroll and pinch belong to Windows by default.
#[test]
fn two_finger_pan_in_the_middle_produces_no_output_left_to_windows() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(400, 300), (600, 300)]);
    p.hold(40);
    p.slide(0, 200, 50); // 20 mm down
    p.lift_all();
    p.idle(600);

    assert!(p.events.is_empty(), "no gesture: {:?}", p.events);
    assert!(p.out.is_empty(), "no output: {:?}", p.out);
}

/// The secondary click of a lone two-finger tap. While smart zoom waits for a second tap Windows
/// must not click on the first one, so MacPadify does, once no second tap can come any more
/// (review finding 1).
#[test]
fn a_lone_two_finger_tap_is_one_secondary_click_after_the_double_tap_window() {
    let click = [true, false].map(|down| OutputCommand::Button {
        button: Button::Secondary,
        down,
    });
    let tap = |s: &Settings, idle| {
        let mut p = Pipeline::new(s.clone());
        p.place(&[(400, 300), (600, 300)]);
        p.hold(40);
        p.lift_all();
        p.idle(idle);
        p.commands()
    };
    let windows_clicks = |s: &Settings| {
        mp_config::SystemPlan::from_settings(s).0
            [&mp_config::SystemTouchpadKey::TwoFingerTapEnabled]
            == 1
    };
    let mut s = Settings::default();
    assert!(!windows_clicks(&s));
    assert!(tap(&s, 200).is_empty()); // double_tap_window_ms default is 300
    assert_eq!(tap(&s, 600), click);
    // Without smart zoom Windows clicks, at once, and MacPadify does not.
    s.scroll_zoom.smart_zoom = false;
    assert!(windows_clicks(&s));
    assert!(tap(&s, 600).is_empty());
}

/// Two quick two-finger taps: `DoubleTap{2}`, which smart zoom (on by default) maps to Ctrl+0.
/// This is the one two-finger gesture MacPadify does send by default.
#[test]
fn two_finger_double_tap_zooms_in() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(400, 300), (600, 300)]);
    p.hold(40);
    p.lift_all();
    p.idle(100); // second tap starts inside the 300 ms window
    p.place(&[(400, 300), (600, 300)]);
    p.hold(40);
    p.lift_all();
    p.idle(600);

    assert_eq!(p.events.len(), 1, "{:?}", p.events);
    assert_eq!(p.events[0].phase, Phase::Discrete);
    assert_eq!(p.events[0].kind, GestureKind::DoubleTap { fingers: 2 });
    assert_eq!(p.commands(), [OutputCommand::Zoom { delta: 360 }]);
}

// ───────────────────────────────── edge ─────────────────────────────────

/// Two fingers that start in the right 6 mm band and slide left 24 mm: Notification Center.
#[test]
fn two_finger_swipe_from_the_right_edge_opens_notification_center() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(960, 300), (970, 500)]); // 96 mm and 97 mm of a 100 mm pad
    p.hold(60);
    p.slide(-240, 0, 80);
    p.lift_all();
    p.idle(600);

    assert_eq!(p.events.len(), 1, "{:?}", p.events);
    assert_eq!(p.events[0].phase, Phase::Discrete);
    assert_eq!(p.events[0].kind, GestureKind::EdgeSwipeFromRight);
    assert_eq!(p.commands(), vec![chord(&[VK_WIN, VK_N])]);
}

// ─────────────────────── one touch, one discrete gesture ───────────────────────

/// Review ENG-01 / DISC-01: four fingers slide 13 mm (a swipe), stay down past the cooldown,
/// then slide 13 mm more before lifting. One physical touch switches the desktop once, with the
/// default cooldown and with none. A second, separate touch switches again.
#[test]
fn long_swipe_on_one_touch_fires_once_across_the_cooldown() {
    for cooldown_ms in [350, 0] {
        let mut s = Settings::default();
        s.advanced.gesture_cooldown_ms = cooldown_ms;
        let mut p = Pipeline::new(s);
        let at = [(400, 300), (500, 300), (600, 300), (700, 300)];
        p.place(&at);
        p.hold(60);
        p.slide(-130, 0, 26);
        p.hold(400);
        p.slide(-130, 0, 26);
        p.lift_all();
        p.idle(600);
        assert_single_swipe(&p, 4, Direction::Left);
        assert_eq!(
            p.commands(),
            vec![chord(&[VK_CTRL, VK_WIN, VK_RIGHT])],
            "cooldown {cooldown_ms}"
        );

        // A new touch is a new gesture.
        p.place(&at);
        p.hold(60);
        p.slide(-130, 0, 26);
        p.lift_all();
        p.idle(600);
        assert_eq!(p.gestures().len(), 2, "cooldown {cooldown_ms}");
    }
}

/// The same for the right-edge swipe: it cannot re-anchor on its original edge start.
#[test]
fn edge_swipe_on_one_touch_fires_once() {
    let mut s = Settings::default();
    s.advanced.gesture_cooldown_ms = 0;
    let mut p = Pipeline::new(s);
    p.place(&[(960, 300), (970, 500)]);
    p.hold(60);
    p.slide(-140, 0, 28);
    p.hold(400);
    p.slide(-140, 0, 28);
    p.lift_all();
    p.idle(600);
    assert_eq!(p.events.len(), 1, "{:?}", p.events);
    assert_eq!(p.events[0].kind, GestureKind::EdgeSwipeFromRight);
    assert_eq!(p.commands(), vec![chord(&[VK_WIN, VK_N])]);
}

// ───────────────────────────────── rest ─────────────────────────────────

/// Three fingers resting on the pad with ±0.2 mm sensor jitter for 3 s. Net travel never reaches
/// the 2 mm start distance, and the touch lasts far beyond the tap window. Nothing may start.
#[test]
fn three_finger_rest_with_jitter_never_starts_a_drag() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(300, 300), (400, 300), (500, 300)]);
    let base = p.hand.clone();
    for i in 0..375 {
        let s = if i % 2 == 0 { 2 } else { -2 };
        for (c, b) in p.hand.iter_mut().zip(&base) {
            c.x = b.x + s;
            c.y = b.y - s;
        }
        p.report_hand();
    }
    p.lift_all();
    p.idle(600);

    assert!(
        p.events.is_empty(),
        "a rest is not a gesture: {:?}",
        p.events
    );
    assert!(p.out.is_empty(), "a rest sends nothing: {:?}", p.out);
}

// ─────────────────────────── resting thumb ───────────────────────────

/// Thumb 5 mm above the bottom edge (raw y 600): inside the thumb zone, so it is a thumb.
const THUMB_AT: (i32, i32) = (350, 600);

/// A thumb resting on the pad during a three-finger drag is not a finger. The fingers drag the
/// cursor, and the thumb neither turns the touch into a four-finger swipe nor moves the cursor.
#[test]
fn three_finger_drag_with_resting_thumb_is_a_drag_not_a_four_finger_swipe() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(100);
    p.place(&[THUMB_AT]);
    p.hold(100);
    p.slide_first(3, 300, 0, 100); // fingers 30 mm over 100 reports; the thumb stays
    let t_lift = p.now;
    p.lift_all();
    p.advance_to(t_lift + RELEASE_DELAY);

    assert!(
        p.events
            .iter()
            .all(|e| matches!(e.kind, GestureKind::Drag { .. })),
        "only drag events: {:?}",
        p.events
    );
    assert!(
        p.out
            .iter()
            .all(|(_, c)| !matches!(c, OutputCommand::Keys(_))),
        "no keystrokes"
    );
    assert_eq!(p.button_commands().len(), 2, "one press, one release");
    // Begin at the 2 mm report (report 7), then 93 Change frames of 0.3 mm each.
    assert_eq!(p.moved_px(), (px_for_mm(27.9), 0));
}

/// Four fingers swipe left with a thumb resting on the pad: the thumb is not a fifth finger, so
/// the four-finger swipe still switches desktops.
#[test]
fn four_finger_swipe_with_resting_thumb_still_switches_desktop() {
    let xs = [400, 500, 600, 700];
    let mut p = Pipeline::new(Settings::default());
    let fingers: Vec<(i32, i32)> = xs.iter().map(|&x| (x, 320)).collect();
    p.place(&fingers);
    p.hold(60);
    p.place(&[THUMB_AT]);
    p.hold(60);
    p.slide_first(4, -240, 0, 80);
    p.lift_all();
    p.idle(600);

    assert_single_swipe(&p, 4, Direction::Left);
    assert_eq!(p.commands(), vec![chord(&[VK_CTRL, VK_WIN, VK_RIGHT])]);
}

/// Four fingers land level. The lowest is inside the thumb zone, but only 2 mm below the next
/// finger, so it is a finger: a four-finger swipe still switches desktops and no drag starts.
#[test]
fn four_level_fingers_with_the_lowest_in_the_thumb_zone_are_a_four_finger_swipe() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(400, 520), (500, 530), (600, 540), (700, 560)]);
    p.hold(60);
    p.slide(-240, 0, 80);
    p.lift_all();
    p.idle(600);

    assert_single_swipe(&p, 4, Direction::Left);
    assert_eq!(p.commands(), vec![chord(&[VK_CTRL, VK_WIN, VK_RIGHT])]);
}

/// Three fingers, then a fourth landing clearly lower in the thumb zone. While it is still it
/// reads as a resting thumb. When all four slide together it is promoted to a finger after
/// 1 mm, before a three-finger drag can arm at 2 mm. The gesture is a four-finger swipe with no
/// drag button press.
#[test]
fn four_finger_swipe_with_a_lower_fourth_finger_is_promoted_before_a_drag_arms() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(400, 320), (500, 320), (600, 320)]);
    p.hold(60);
    p.place(&[(700, 600)]);
    p.hold(60);
    p.slide(-240, 0, 80);
    p.lift_all();
    p.idle(600);

    assert_single_swipe(&p, 4, Direction::Left);
    assert_eq!(p.commands(), vec![chord(&[VK_CTRL, VK_WIN, VK_RIGHT])]);
    assert!(
        p.button_commands().is_empty(),
        "no drag button press: {:?}",
        p.events
    );
}

/// The same touch with `dragging.start_distance_mm` at its 0.5 mm minimum. A three-finger drag
/// would arm after 0.5 mm of travel, well before the 1 mm ceiling. The promotion threshold drops
/// to half the drag start (0.25 mm), so the fourth contact is a finger after one 0.3 mm report
/// and the drag never arms.
#[test]
fn four_finger_swipe_with_a_lower_fourth_finger_beats_a_minimum_drag_start() {
    let mut s = Settings::default();
    s.dragging.start_distance_mm = 0.5;
    let mut p = Pipeline::new(s);
    p.place(&[(400, 320), (500, 320), (600, 320)]);
    p.hold(60);
    p.place(&[(700, 600)]);
    p.hold(60);
    p.slide(-240, 0, 80); // 0.3 mm per report, all four together
    p.lift_all();
    p.idle(600);

    assert_single_swipe(&p, 4, Direction::Left);
    assert_eq!(p.commands(), vec![chord(&[VK_CTRL, VK_WIN, VK_RIGHT])]);
    assert!(
        p.button_commands().is_empty(),
        "no drag button press: {:?}",
        p.events
    );
}

/// A three-finger tap with a resting thumb still counts as a three-finger tap.
#[test]
fn three_finger_tap_with_resting_thumb_still_sends_the_tap_three_chord() {
    let mut s = Settings::default();
    s.point_click.look_up = LookUp::Off;
    s.bindings.tap_three = Action::Keys {
        chord: KeyChord::new("Win+Tab"),
    };
    let mut p = Pipeline::new(s);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(40);
    p.place(&[THUMB_AT]);
    p.hold(40);
    p.lift_all();
    p.idle(10);

    assert_eq!(p.events.len(), 1, "{:?}", p.events);
    assert_eq!(p.events[0].kind, GestureKind::Tap { fingers: 3 });
    assert_eq!(p.commands(), vec![chord(&[VK_WIN, VK_TAB])]);
}

// ─────────────────────────── drag arming window ───────────────────────────

/// Two millimetres in 300 ms is a deliberate start: it begins the drag inside the arming window.
#[test]
fn two_mm_in_300_ms_starts_a_three_finger_drag() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(100);
    let slide_start = p.now;
    p.slide(30, 0, 30); // 3 mm over 30 reports (240 ms); 2 mm is reached inside 300 ms
    p.lift_all();
    p.advance_to(p.now + RELEASE_DELAY);

    let begin = p.events.first().expect("a drag begins");
    assert_eq!(begin.phase, Phase::Begin);
    assert!(
        begin.t <= slide_start + Micros::from_ms(300),
        "begins at {:?}, after {:?}",
        begin.t,
        slide_start + Micros::from_ms(300)
    );
    assert_eq!(p.button_commands().len(), 2, "one press, one release");
}

/// Three resting fingers creep 2 mm over 4 s, 0.1 mm at a time. Each window sees only a fraction
/// of that, so no drag starts and nothing is sent.
#[test]
fn three_finger_creep_of_two_mm_over_four_seconds_never_starts_a_drag() {
    let mut p = Pipeline::new(Settings::default());
    p.place(&[(300, 300), (400, 300), (500, 300)]);
    // 500 reports (4 s). One raw unit (0.1 mm) on every 25th report: 20 units, 2 mm.
    for i in 0..500 {
        if i % 25 == 24 {
            for c in &mut p.hand {
                c.x += 1;
            }
        }
        p.report_hand();
    }
    p.lift_all();
    p.idle(600);

    assert!(
        p.events.is_empty(),
        "creep is not a gesture: {:?}",
        p.events
    );
    assert!(p.out.is_empty(), "creep sends nothing: {:?}", p.out);
}

/// Fingers rest for three seconds, then slide 2 mm in well under 300 ms. The rest does not use up
/// the window, so the slide still starts the drag.
#[test]
fn three_finger_drag_after_a_long_rest_begins_on_a_quick_slide() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(3_000);
    let slide_start = p.now;
    p.slide(30, 0, 30);
    p.lift_all();
    p.advance_to(p.now + RELEASE_DELAY);

    let begin = p.events.first().expect("a drag begins after the rest");
    assert_eq!(begin.phase, Phase::Begin);
    assert!(
        begin.t <= slide_start + Micros::from_ms(300),
        "begin at {:?}",
        begin.t
    );
    assert_eq!(p.button_commands().len(), 2, "one press, one release");
}

// ─────────────────────── metamorphic comparisons (review HARD-03) ───────────────────────
//
// The same physical touch must give the same actions however the device delivers it: hybrid or
// parallel reports, silence expiry by timer or found on the next report, and any report rate.
// Each scenario also states the exact number of actions it must produce.

#[derive(Clone, Copy)]
struct Variant {
    period_ms: u64,
    hybrid: bool,
    tick_assembler: bool,
}

const PARALLEL: Variant = Variant {
    period_ms: REPORT_MS,
    hybrid: false,
    tick_assembler: true,
};

impl Pipeline {
    fn with_variant(settings: Settings, v: Variant) -> Self {
        let mut p = Pipeline::new(settings);
        p.period = Micros::from_ms(v.period_ms);
        p.hybrid = v.hybrid;
        p.tick_assembler = v.tick_assembler;
        p
    }

    /// Moves every finger by (`dx`, `dy`) raw units over `ms` at the current report period.
    fn slide_over(&mut self, dx: i32, dy: i32, ms: u64) {
        let steps = (Micros::from_ms(ms).0 / self.period.0) as i32;
        self.slide(dx, dy, steps);
    }

    /// Engine events and output commands are stamped with non-decreasing times.
    fn assert_clocks_monotonic(&self, what: &str) {
        for w in self.events.windows(2) {
            assert!(w[0].t <= w[1].t, "{what}: event time went back: {w:?}");
        }
        for w in self.out.windows(2) {
            assert!(w[0].0 <= w[1].0, "{what}: output time went back: {w:?}");
        }
    }

    /// Every command except `Move`, in order, and the summed motion.
    fn actions(&self) -> (Vec<OutputCommand>, (i32, i32)) {
        let discrete = self
            .commands()
            .into_iter()
            .filter(|c| !matches!(c, OutputCommand::Move { .. }))
            .collect();
        (discrete, self.moved_px())
    }
}

/// Three-finger drag, lift, release delay; then the device goes silent mid-drag on a second
/// touch, which a new touch follows after the release.
fn drag_scenario(v: Variant) -> Pipeline {
    let mut p = Pipeline::with_variant(linear_drag(), v);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(96);
    p.slide_over(240, 0, 120);
    p.lift_all();
    p.idle(600);
    p.place(&[(200, 500), (300, 500), (400, 500)]);
    p.hold(96);
    p.slide_over(240, 0, 120);
    // Silent: no lift report. The next touch comes after the silence and the release delay.
    p.hand.clear();
    p.idle(600);
    p.place(&[(500, 500)]);
    p.lift_all();
    p.idle(600);
    p
}

/// Four-finger swipe left, then a three-finger tap with Look Up off.
fn swipe_and_tap_scenario(v: Variant) -> Pipeline {
    let mut s = Settings::default();
    s.point_click.look_up = LookUp::Off;
    s.bindings.tap_three = Action::Keys {
        chord: KeyChord::new("Win+Tab"),
    };
    let mut p = Pipeline::with_variant(s, v);
    p.place(&[(200, 400), (300, 400), (400, 400), (500, 400)]);
    p.hold(48);
    p.slide_over(-240, 0, 120);
    p.lift_all();
    p.idle(600);
    p.place(&[(300, 400), (400, 400), (500, 400)]);
    p.hold(48);
    p.lift_all();
    p.idle(600);
    p
}

fn assert_drag_actions(p: &Pipeline, what: &str) {
    p.assert_clocks_monotonic(what);
    let buttons: Vec<bool> = p.button_commands().iter().map(|&(_, d)| d).collect();
    assert_eq!(
        buttons,
        vec![true, false, true, false],
        "{what}: exactly two drags"
    );
    assert_eq!(
        p.commands()
            .iter()
            .filter(|c| matches!(c, OutputCommand::Keys(_)))
            .count(),
        0
    );
}

fn assert_swipe_and_tap_actions(p: &Pipeline, what: &str) {
    p.assert_clocks_monotonic(what);
    let keys: Vec<OutputCommand> = p
        .commands()
        .into_iter()
        .filter(|c| matches!(c, OutputCommand::Keys(_)))
        .collect();
    assert_eq!(
        keys.len(),
        2,
        "{what}: one swipe chord and one tap chord: {keys:?}"
    );
    assert_eq!(keys[0], chord(&[VK_CTRL, VK_WIN, VK_RIGHT]), "{what}");
    assert_eq!(keys[1], chord(&[VK_WIN, VK_TAB]), "{what}");
    assert!(p.button_commands().is_empty(), "{what}");
}

#[test]
fn hybrid_reports_give_the_same_actions_at_the_same_times_as_parallel() {
    let hybrid = Variant {
        hybrid: true,
        ..PARALLEL
    };
    for (scenario, check) in [
        (
            drag_scenario as fn(Variant) -> Pipeline,
            assert_drag_actions as fn(&Pipeline, &str),
        ),
        (swipe_and_tap_scenario, assert_swipe_and_tap_actions),
    ] {
        let a = scenario(PARALLEL);
        let b = scenario(hybrid);
        check(&a, "parallel");
        check(&b, "hybrid");
        assert_eq!(a.out, b.out, "hybrid vs parallel output");
        assert_eq!(a.events, b.events, "hybrid vs parallel events");
    }
}

#[test]
fn silence_found_on_the_next_report_matches_silence_fired_by_timer() {
    let implicit = Variant {
        tick_assembler: false,
        ..PARALLEL
    };
    for (scenario, check) in [
        (
            drag_scenario as fn(Variant) -> Pipeline,
            assert_drag_actions as fn(&Pipeline, &str),
        ),
        (swipe_and_tap_scenario, assert_swipe_and_tap_actions),
    ] {
        let a = scenario(PARALLEL);
        let b = scenario(implicit);
        check(&a, "timer");
        check(&b, "implicit");
        assert_eq!(a.actions(), b.actions(), "timer vs implicit expiry");
    }
}

#[test]
fn actions_do_not_depend_on_the_report_rate() {
    let base_swipe = swipe_and_tap_scenario(PARALLEL);
    let base_drag = drag_scenario(PARALLEL);
    for period_ms in [4, 8, 12] {
        let v = Variant {
            period_ms,
            ..PARALLEL
        };
        let what = format!("{period_ms} ms");
        let swipe = swipe_and_tap_scenario(v);
        assert_swipe_and_tap_actions(&swipe, &what);
        assert_eq!(
            swipe.actions(),
            base_swipe.actions(),
            "{what}: swipe and tap"
        );

        let drag = drag_scenario(v);
        assert_drag_actions(&drag, &what);
        let (discrete, motion) = drag.actions();
        assert_eq!(discrete, base_drag.actions().0, "{what}: drag buttons");
        // Each drag slides 24 mm in equal steps. Travel up to the report that reaches the 2 mm
        // start distance arms the drag and is not sent, so the cursor gets 24 mm minus the
        // first whole number of steps covering 2 mm: rate-dependent by design, but exact.
        let steps = 120 / period_ms;
        let step_mm = 24.0 / steps as f32;
        let armed_mm = (2.0 / step_mm).ceil() * step_mm;
        assert_eq!(
            motion,
            (2 * px_for_mm(24.0 - armed_mm), 0),
            "{what}: two drags of 24 mm less {armed_mm} mm arming"
        );
    }
}

// ───────────────────── resting thumb, review SEM-01 / SEM-02 ─────────────────────

/// The thumb rests on the pad first and settles; then three fingers land above it and drag. The
/// thumb is latched as resting when the hand lands, so this is a three-finger drag.
#[test]
fn thumb_resting_before_the_fingers_land_still_allows_a_three_finger_drag() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[THUMB_AT]);
    p.hold(200);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(100);
    // The thumb is the first contact in the hand; the fingers are the last three.
    for _ in 0..100 {
        for c in p.hand.iter_mut().skip(1) {
            c.x += 3;
        }
        p.report_hand();
    }
    let t_lift = p.now;
    p.lift_all();
    p.advance_to(t_lift + RELEASE_DELAY);

    assert!(
        p.events
            .iter()
            .all(|e| matches!(e.kind, GestureKind::Drag { .. })),
        "only drag events: {:?}",
        p.events
    );
    assert_eq!(p.button_commands().len(), 2, "one press, one release");
}

/// Four contacts with the lowest latched as a resting thumb. One upper finger slides 2.1 mm while
/// the other two stay and the low contact barely moves: not a three-finger drag (no joint motion
/// yet). Then all four move together: a four-finger swipe, and the drag button is never pressed.
/// Checked at the smallest, default and largest drag start distances.
#[test]
fn one_finger_leading_a_four_finger_swipe_never_presses_the_drag_button() {
    for start in [0.5_f32, 2.0, 10.0] {
        let mut s = Settings::default();
        s.dragging.start_distance_mm = start;
        let mut p = Pipeline::new(s);
        p.place(&[(400, 320), (500, 320), (600, 320)]);
        p.hold(60);
        p.place(&[(700, 600)]);
        p.hold(60);
        // Finger 0 leads by 2.1 mm (21 raw units over 7 reports); the low contact drifts 0.2 mm.
        for k in 0..7 {
            p.hand[0].x -= 3;
            if k < 2 {
                p.hand[3].x -= 1;
            }
            p.report_hand();
        }
        assert!(
            p.button_commands().is_empty(),
            "start {start}: no drag from one finger"
        );
        // The rest of the hand follows: everyone slides left together.
        p.slide(-240, 0, 80);
        p.lift_all();
        p.idle(600);

        assert!(
            p.button_commands().is_empty(),
            "start {start}: no drag button press: {:?}",
            p.events
        );
        assert_eq!(
            p.commands(),
            vec![chord(&[VK_CTRL, VK_WIN, VK_RIGHT])],
            "start {start}"
        );
    }
}

/// Review DISC-03: a resting thumb that shifts by more than the tap travel limit while three
/// fingers tap does not spoil the tap; only the fingers' travel counts.
#[test]
fn three_finger_tap_with_a_shifting_thumb_still_sends_the_tap_three_chord() {
    let mut s = Settings::default();
    s.point_click.look_up = LookUp::Off;
    s.bindings.tap_three = Action::Keys {
        chord: KeyChord::new("Win+Tab"),
    };
    let mut p = Pipeline::new(s);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(40);
    p.place(&[THUMB_AT]);
    p.hold(20);
    // The thumb rolls 4 mm while the fingers stay put.
    for _ in 0..4 {
        p.hand[3].x += 10;
        p.report_hand();
    }
    p.lift_all();
    p.idle(10);

    assert_eq!(p.events.len(), 1, "{:?}", p.events);
    assert_eq!(p.events[0].kind, GestureKind::Tap { fingers: 3 });
    assert_eq!(p.commands(), vec![chord(&[VK_WIN, VK_TAB])]);
}

/// Review SEM-02, thumb kept from the previous touch: the thumb rests through two separate
/// three-finger taps. Each hand that lands around it is a new touch, so both taps count.
#[test]
fn two_taps_around_a_thumb_that_stays_down_both_count() {
    let mut s = Settings::default();
    s.point_click.look_up = LookUp::Off;
    s.bindings.tap_three = Action::Keys {
        chord: KeyChord::new("Win+Tab"),
    };
    let mut p = Pipeline::new(s);
    p.place(&[THUMB_AT]);
    p.hold(200);
    for _ in 0..2 {
        p.place(&[(200, 300), (300, 300), (400, 300)]);
        p.hold(40);
        p.lift_last(3);
        p.hold(400);
    }
    p.lift_all();
    p.idle(10);

    let taps: Vec<_> = p
        .events
        .iter()
        .filter(|e| e.kind == GestureKind::Tap { fingers: 3 })
        .collect();
    assert_eq!(taps.len(), 2, "{:?}", p.events);
    assert_eq!(p.commands(), vec![chord(&[VK_WIN, VK_TAB]); 2]);
}

// ─────────────────────────── what users of ThreeFingerDragOnWindows reported ───────────────────

/// Settings with no release delay, so anything that is not held by a finger drops at once.
fn no_delay() -> Settings {
    let mut s = linear_drag();
    s.dragging.release_delay_ms = 0;
    s
}

/// A drag in progress: three fingers down, moved 10 mm to the right.
fn dragging(settings: Settings) -> Pipeline {
    let mut p = Pipeline::new(settings);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(100);
    p.slide(100, 0, 50);
    assert_eq!(p.button_commands().len(), 1, "the drag has begun");
    p
}

/// Issue #101: one finger keeps its place and holds the item for as long as it stays down, while
/// the other two lift, come back and go on. Lifting everything drops at once with no delay set.
#[test]
fn one_finger_anchors_the_drag_while_the_other_two_reposition() {
    let mut p = dragging(no_delay());
    for _ in 0..3 {
        p.lift_last(2);
        p.hold(1_500);
        p.place(&[(200, 300), (300, 300)]);
        p.hold(100);
        // The two move; the anchor stays where it is.
        let before = p.moved_px().0;
        for _ in 0..50 {
            for c in &mut p.hand[1..] {
                c.x += 2;
            }
            p.report_hand();
        }
        let moved = p.moved_px().0 - before;
        assert!((moved - px_for_mm(10.0)).abs() <= 1, "moved {moved} px");
    }
    assert_eq!(p.button_commands().len(), 1, "never dropped");
    let lift = p.now;
    p.lift_all();
    assert_eq!(p.button_commands()[1..], [(lift, false)]);
}

/// Issue #103: fingers that leave one at a time pass through two; one finger still holds, even
/// with the two-finger option off.
#[test]
fn one_finger_continues_after_passing_through_two() {
    let mut s = no_delay();
    s.dragging.continue_with_two_fingers = false;
    let mut p = dragging(s);
    p.lift_last(1);
    p.hold(50);
    p.lift_last(1);
    p.slide(100, 0, 50);
    assert_eq!(p.button_commands().len(), 1);
    p.lift_all();
    assert_eq!(p.button_commands().len(), 2);
}

/// After the drop, one finger that goes on pointing does not drag the item along until the
/// release delay ends (libinput does the same).
#[test]
fn pointing_after_a_drag_drops_the_item_at_once() {
    let mut p = dragging(linear_drag());
    let lift = p.now;
    p.lift_all();
    p.idle(60);
    p.place(&[(500, 300)]);
    p.hold(50);
    p.slide(60, 0, 20);
    let up = p.button_commands()[1];
    assert!(!up.1);
    assert!(up.0 < lift + Micros::from_ms(300), "dropped at {:?}", up.0);
}

/// One finger resting after the lift is not pointing: three fingers can still come back.
#[test]
fn resting_a_finger_after_the_lift_keeps_the_grace_period() {
    let mut p = dragging(linear_drag());
    p.lift_all();
    p.idle(60);
    p.place(&[(200, 300)]);
    p.hold(80);
    p.place(&[(300, 300), (400, 300)]);
    p.hold(60);
    p.slide(100, 0, 50);
    assert_eq!(p.button_commands().len(), 1, "same drag");
}

/// Issues #19, #73, #106: a palm the touchpad does not flag lands during a two-finger scroll.
#[test]
fn a_third_contact_during_a_scroll_does_not_start_a_drag() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(400, 200), (500, 200)]);
    p.hold(60);
    p.slide(0, 60, 20);
    p.place(&[(800, 500)]);
    p.slide(0, 200, 50);
    p.lift_all();
    p.idle(1_000);
    assert!(p.button_commands().is_empty());
}

/// One finger that was pointing can be joined by two more to start a drag, as on macOS.
#[test]
fn a_drag_can_start_from_a_pointing_finger() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(200, 300)]);
    p.hold(60);
    p.slide(100, 0, 20);
    p.place(&[(400, 300), (500, 300)]);
    p.hold(60);
    p.slide(100, 0, 50);
    assert_eq!(p.button_commands().len(), 1);
}

/// Issue #106: a thumb holding the side of the pad plus two fingers is not a three-finger hand,
/// until that contact moves too.
#[test]
fn a_still_contact_on_the_side_edge_does_not_make_a_drag() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(500, 300), (600, 300), (20, 300)]);
    p.hold(100);
    p.slide_first(2, 100, 0, 50);
    assert!(p.button_commands().is_empty());
    p.slide(100, 0, 50);
    assert_eq!(p.button_commands().len(), 1);
}

/// Issue #102: a finger reported at (0, 0) for one report, both before and during a drag.
#[test]
fn a_report_at_the_corner_neither_starts_nor_disturbs_a_drag() {
    let mut p = Pipeline::new(linear_drag());
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(100);
    let glitch = |p: &mut Pipeline| {
        let real = p.hand[1];
        (p.hand[1].x, p.hand[1].y) = (0, 0);
        p.report_hand();
        p.hand[1] = real;
        p.report_hand();
    };
    glitch(&mut p);
    p.hold(50);
    assert!(p.button_commands().is_empty(), "a glitch is not travel");
    p.slide(100, 0, 50);
    let before = p.moved_px();
    glitch(&mut p);
    p.hold(50);
    assert_eq!(p.moved_px(), before);
    assert_eq!(p.button_commands().len(), 1);
}

/// A 100 ms gap in the reports of a pad that reports lifts does not drop a long drag, even with
/// no release delay.
#[test]
fn a_stalled_report_stream_does_not_drop_the_drag() {
    let mut p = Pipeline::new(no_delay());
    p.place(&[(500, 300)]);
    p.lift_all();
    p.idle(500);
    p.place(&[(200, 300), (300, 300), (400, 300)]);
    p.hold(250);
    p.slide(100, 0, 50);
    p.idle(100);
    p.slide(100, 0, 50);
    assert_eq!(p.button_commands().len(), 1);
}
