//! Zero-allocation regression for the per-frame path: `FrameAssembler` → `Engine` → `ActionMapper`.
//! ARCHITECTURE.md §11. Frames and timer ticks are driven exactly as `pipeline.rs` drives them.
//!
//! Allocations are counted per thread, so the test harness and parallel tests cannot disturb a
//! measurement. Every step is split into the allocations made by the mapper and those made
//! everywhere else (assembler and engine):
//! - the assembler and engine must allocate nothing on any step, discrete or not;
//! - the mapper must allocate nothing on a step whose engine output has no `Discrete` event;
//! - a step that emits a `Discrete` event (a swipe, a tap) may allocate in the mapper only. That is
//!   the one-shot cost of building a key chord (`parse_chord` and the `Keys` vector are owned by
//!   `OutputCommand`), not the per-frame path. The swipe test requires exactly one such step and a
//!   bounded number of mapper allocations, so it cannot pass vacuously.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use mp_actions::{ActionMapper, MapContext};
use mp_config::Settings;
use mp_core::{
    DeviceId, DeviceInfo, Frame, FrameAssembler, Micros, OutputCommand, RawContact, RawContacts,
    RawReport,
};
use mp_engine::{Engine, EngineConfig, GestureEvent, GestureKind, Phase};

/// Counts heap allocations made by the current thread.
mod counting {
    use super::*;

    thread_local! {
        static ALLOCS: Cell<usize> = const { Cell::new(0) };
    }

    pub struct Counting;

    // Test-only allocator hook: the one place this test needs `unsafe`.
    #[allow(unsafe_code)]
    // SAFETY: each method forwards to `System` with its arguments unchanged, so `System`'s
    // guarantees carry over. The only addition is a thread-local counter; `try_with` keeps it from
    // panicking during thread teardown, and it never allocates.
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

const DPI: f32 = 96.0;
const REPORT_MS: u64 = 8;
/// Most mapper allocations allowed for one `Discrete` step: building the key chord. The swipe in
/// `four_finger_swipe_allocates_only_for_its_one_shot_chord` measures 7 (`parse_chord`'s vectors and
/// the `Keys` vector). A regression that allocates per key or per frame exceeds this. Zero is
/// allowed (review PERF-04): precompiled chords should pass, and `keys == 1` already keeps the
/// test from passing vacuously.
const CHORD_ALLOC_BUDGET: usize = 8;

/// A zero count in the tests below means something only if the counter sees ordinary allocations.
fn assert_counter_is_live() {
    let before = counting::allocations();
    drop(std::hint::black_box(Vec::<u8>::with_capacity(16)));
    assert!(
        counting::allocations() > before,
        "counting allocator is not active"
    );
}

/// The whole pipeline for one device, with a virtual clock and a virtual hand on the pad.
struct Rig {
    asm: FrameAssembler,
    engine: Engine,
    mapper: ActionMapper,
    ctx: MapContext<'static>,
    now: Micros,
    hand: Vec<RawContact>,
    next_id: u32,
    frames: Vec<Frame>,
    events: Vec<GestureEvent>,
    /// Set when the current measured step produced a `Discrete` event.
    saw_discrete: bool,
    /// Allocations made inside `ActionMapper::map` during the current measured step.
    mapper_allocs: usize,
    discrete_steps: usize,
    /// Mapper allocations summed over all `Discrete` steps.
    discrete_mapper_allocs: usize,
    moves: usize,
    buttons: usize,
    keys: usize,
    wheels: usize,
    zooms: usize,
    desktop_steps: usize,
}

impl Rig {
    fn new(settings: Settings) -> Self {
        let device = DeviceInfo::mock();
        let silence = Micros::from_ms(u64::from(settings.advanced.finger_settle_ms));
        let cfg = EngineConfig::compile(&settings, &device);
        Rig {
            asm: FrameAssembler::new(device, silence),
            engine: Engine::new(cfg),
            mapper: ActionMapper::new(Arc::new(settings)),
            ctx: MapContext {
                dpi: DPI,
                ..MapContext::default()
            },
            now: Micros::from_ms(1_000),
            hand: Vec::with_capacity(8),
            next_id: 1,
            // Reserved up front: the hot path only ever reuses these.
            frames: Vec::with_capacity(8),
            events: Vec::with_capacity(16),
            saw_discrete: false,
            mapper_allocs: 0,
            discrete_steps: 0,
            discrete_mapper_allocs: 0,
            moves: 0,
            buttons: 0,
            keys: 0,
            wheels: 0,
            zooms: 0,
            desktop_steps: 0,
        }
    }

    /// Runs one step and classifies its allocations as described in the module docs.
    fn measured(&mut self, step: impl FnOnce(&mut Rig)) {
        self.saw_discrete = false;
        self.mapper_allocs = 0;
        let before = counting::allocations();
        step(self);
        let total = counting::allocations() - before;
        let outside = total - self.mapper_allocs;
        assert_eq!(
            outside, 0,
            "assembler or engine allocated {outside} time(s) at {:?}",
            self.now
        );
        if self.saw_discrete {
            self.discrete_steps += 1;
            self.discrete_mapper_allocs += self.mapper_allocs;
        } else {
            assert_eq!(
                self.mapper_allocs, 0,
                "per-frame mapping at {:?} allocated {} time(s)",
                self.now, self.mapper_allocs
            );
        }
    }

    /// Maps every engine event of the step. Only counts; nothing is collected.
    fn map_events(&mut self) {
        for ev in self.events.drain(..) {
            // A followed swipe looks up its binding when it begins.
            let begins = matches!(ev.kind, GestureKind::Follow { .. }) && ev.phase == Phase::Begin;
            if ev.phase == Phase::Discrete || begins {
                self.saw_discrete = true;
            }
            let before = counting::allocations();
            let mapped = self.mapper.map(&ev, &self.ctx);
            self.mapper_allocs += counting::allocations() - before;
            for c in &mapped.commands {
                match c {
                    OutputCommand::Move { .. } => self.moves += 1,
                    OutputCommand::Button { .. } => self.buttons += 1,
                    OutputCommand::Keys(_) => self.keys += 1,
                    OutputCommand::Wheel { .. } => self.wheels += 1,
                    OutputCommand::Zoom { .. } => self.zooms += 1,
                    OutputCommand::DesktopSwipe(_) => self.desktop_steps += 1,
                    _ => {}
                }
            }
        }
    }

    fn feed_frames(&mut self) {
        for frame in self.frames.drain(..) {
            self.engine.on_frame(&frame, &mut self.events);
        }
        self.map_events();
    }

    /// Fires every assembler and engine deadline up to and including `t`, earliest first.
    fn fire_timers_until(&mut self, t: Micros) {
        loop {
            let asm_due = self.asm.next_deadline().filter(|d| *d <= t);
            let eng_due = self.engine.next_deadline().filter(|d| *d <= t);
            match (asm_due, eng_due) {
                (None, None) => return,
                (Some(a), Some(e)) if e < a => self.measured(|r| {
                    r.engine.on_tick(e, &mut r.events);
                    r.map_events();
                }),
                (Some(a), _) => self.measured(|r| {
                    r.asm.on_tick(a, &mut r.frames);
                    r.feed_frames();
                }),
                (None, Some(e)) => self.measured(|r| {
                    r.engine.on_tick(e, &mut r.events);
                    r.map_events();
                }),
            }
        }
    }

    /// Sends the current hand as one parallel report at `now`, then advances the clock.
    fn report_hand(&mut self) {
        self.fire_timers_until(self.now);
        let mut contacts = RawContacts::new();
        for c in &self.hand {
            contacts.push(*c);
        }
        let report = RawReport {
            device: DeviceId(1),
            t: self.now,
            scan_time: None,
            contact_count: Some(contacts.len() as u32),
            contacts,
            button: false,
        };
        self.measured(|r| {
            r.asm.push(&report, &mut r.frames);
            r.feed_frames();
        });
        self.now = self.now + Micros::from_ms(REPORT_MS);
    }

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

    fn hold(&mut self, ms: u64) {
        for _ in 0..(ms / REPORT_MS).max(1) {
            self.report_hand();
        }
    }

    fn slide(&mut self, dx: i32, dy: i32, steps: i32) {
        for _ in 0..steps {
            for c in &mut self.hand {
                c.x += dx / steps;
                c.y += dy / steps;
            }
            self.report_hand();
        }
    }

    /// The first finger goes left and the second right, by `step` each per report.
    fn spread(&mut self, step: i32, steps: i32) {
        for _ in 0..steps {
            self.hand[0].x -= step;
            self.hand[1].x += step;
            self.report_hand();
        }
    }

    fn lift_all(&mut self) {
        for c in &mut self.hand {
            c.tip = false;
        }
        self.report_hand();
        self.hand.clear();
    }

    fn idle(&mut self, ms: u64) {
        self.now = self.now + Micros::from_ms(ms);
        self.fire_timers_until(self.now);
    }
}

/// Three fingers, 30 mm slide, lift, then the 500 ms release delay. Nothing discrete happens, so
/// every step, including the Begin, Change and End frames and the release timer, must be
/// allocation-free.
#[test]
fn three_finger_drag_does_not_allocate_per_frame() {
    assert_counter_is_live();
    let mut s = Settings::default();
    s.dragging.cursor_acceleration = 0.0;
    let mut r = Rig::new(s);
    r.place(&[(200, 300), (300, 300), (400, 300)]);
    r.hold(100);
    r.slide(300, 0, 100);
    r.lift_all();
    r.idle(600);

    assert_eq!(r.discrete_steps, 0, "a drag emits no discrete event");
    assert!(r.moves > 0, "the drag moved the cursor");
    assert_eq!(r.buttons, 2, "one press and one release");
}

/// Pointing, scrolling with momentum and pinching run on every report, so none may allocate.
#[test]
fn macpadifys_own_pointer_scroll_and_pinch_do_not_allocate() {
    assert_counter_is_live();
    let mut s = Settings::default();
    s.point_click.pointer_engine = mp_config::Engine::Macpadify;
    s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
    s.scroll_zoom.pinch_engine = mp_config::Engine::Macpadify;
    let mut r = Rig::new(s);
    r.place(&[(400, 300)]);
    r.slide(200, 50, 50);
    r.lift_all();
    assert!(r.moves > 0, "the pointer moved");
    r.idle(1_000);
    r.place(&[(400, 200), (600, 200)]);
    r.slide(0, 200, 25);
    r.lift_all();
    r.idle(3_000);
    let scrolled = r.wheels;
    assert!(scrolled > 25, "it scrolled and coasted: {scrolled}");
    r.place(&[(450, 300), (550, 300)]);
    r.hold(40);
    r.spread(2, 100);
    r.lift_all();
    r.idle(1_000);
    assert!(r.zooms > 0, "it zoomed");
    assert_eq!(r.discrete_steps, 0);
}

/// Four-finger swipe left (desktop switch by default). The touch frames before and after the
/// gesture is recognized are allocation-free. The one step that emits the Discrete swipe may
/// allocate in the mapper (see the module docs).
#[test]
fn four_finger_swipe_allocates_only_for_its_one_shot_chord() {
    assert_counter_is_live();
    let mut r = Rig::new(Settings::default());
    r.place(&[(400, 320), (500, 320), (600, 320), (700, 320)]);
    r.hold(60);
    r.slide(-240, 0, 80);
    r.lift_all();
    r.idle(600);
    assert!(r.desktop_steps > 50, "the desktops follow every report");
    assert_eq!(r.discrete_mapper_allocs, 0, "no shortcut");

    let mut s = Settings::default();
    s.bindings.app_expose = mp_config::Action::Keys {
        chord: mp_config::KeyChord::new("Win+Tab"),
    };
    let mut r = Rig::new(s);
    r.place(&[(400, 320), (500, 320), (600, 320), (700, 320)]);
    r.hold(60);
    r.slide(0, 240, 80);
    r.lift_all();
    r.idle(600);
    assert_eq!(r.discrete_steps, 1, "exactly one swipe");
    assert_eq!(r.keys, 1, "the swipe sent its bound chord");
    assert!(
        r.discrete_mapper_allocs <= CHORD_ALLOC_BUDGET,
        "the one-shot chord should allocate in the mapper, within budget: got {}",
        r.discrete_mapper_allocs
    );
}
