//! Who does a gesture while Windows' touchpad settings are not all as planned: a change failed and
//! waits for its retry, none may be made (`Originals::blocked`), or Windows may follow only after a
//! sign-out. The settings are then no guide,
//! so this goes by what Windows does. A gesture Windows still does is left to it, or both would do
//! it. Scrolling, pinch zoom and the secondary click are kept up by MacPadify until Windows has them
//! back, or nobody would do them. docs/WINDOWS_INTEGRATION.md §5.

use std::collections::BTreeSet;

use mp_config::{
    Action, DragStyle, Engine, FingerChoice, LookUp, PageSwipe, Settings, SystemPlan,
    SystemTouchpadKey as K,
};
use mp_engine::EngineConfig;
use mp_platform::SystemTouchpad;

use crate::system::{Does, Originals};

/// The Windows settings that decide who does a gesture.
const KEYS: [K; 8] = [
    K::PanEnabled,
    K::ZoomEnabled,
    K::TwoFingerTapEnabled,
    K::TapAndDragEnabled,
    K::ThreeFingerSlideEnabled,
    K::ThreeFingerTapEnabled,
    K::FourFingerSlideEnabled,
    K::FourFingerTapEnabled,
];

/// What nobody can do without. MacPadify keeps it up rather than let it go missing.
const BASICS: [K; 3] = [K::PanEnabled, K::ZoomEnabled, K::TwoFingerTapEnabled];

/// Where Windows is not as planned. Empty once the plan is in place and nothing waits for a sign-out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Handover {
    /// Windows still does these, though MacPadify was to.
    kept: BTreeSet<K>,
    /// Windows does not do these yet, though it was to.
    missing: BTreeSet<K>,
    /// The three-finger drag does not wait for the sign-out that takes the three-finger swipes from
    /// Windows: people have MacPadify for it.
    drags: bool,
}

/// What the engine does for Windows besides what the settings say. Separate from them, because no
/// choice of the user stands for it: pinch zoom without scrolling, and the secondary click of a
/// two-finger tap without smart zoom.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fallback {
    pub pinch: bool,
    pub secondary_tap: bool,
}

impl Fallback {
    /// `cfg` with this added.
    pub fn add_to(self, mut cfg: EngineConfig) -> EngineConfig {
        cfg.pinch |= self.pinch;
        cfg.secondary_tap |= self.secondary_tap;
        cfg
    }
}

/// Whether Windows is taken to do the gesture of `key`, which it was `wanted` to do or not to do.
/// `hook`: MacPadify can hold back what Windows scrolls.
fn does(key: K, known: Does, wanted: bool, hook: bool) -> bool {
    // Where it is not certain, MacPadify had better scroll: the hook sees to it that only one does.
    let guarded = key == K::PanEnabled && hook;
    match known {
        Does::Known(does) => does,
        Does::Unsettled {
            set,
            before: Some(before),
        } => before && (set || !guarded),
        // Nothing is known but the value. Something basic goes by that, so that it is not missing.
        // Any other gesture is Windows', because its action cannot be held back.
        Does::Unsettled { set, before: None } => match key {
            _ if guarded => false,
            _ if BASICS.contains(&key) => set,
            _ => true,
        },
        // Recorded means that MacPadify set it before, so it most likely is as it was wanted.
        // Otherwise nobody took it from Windows.
        Does::Unknown { recorded } => wanted || !(recorded || guarded),
    }
}

impl Handover {
    /// Compares Windows with `plan`. `placed`: everything is written, but some of it may wait for a
    /// sign-out. MacPadify then takes at once what it can hold back when Windows does it too, and
    /// keeps up what Windows may not do yet. A swipe or a tap stays with Windows until then, or one
    /// would do two things; only the three-finger drag starts at once. `restoring`: a key that left
    /// the plan goes back as well. `hook`: the mouse hook can be used.
    pub fn find(
        plan: &SystemPlan,
        placed: bool,
        restoring: bool,
        hook: bool,
        originals: &mut Originals,
        touchpad: &dyn SystemTouchpad,
    ) -> Handover {
        let mut h = Handover::default();
        for (key, known) in originals.does_windows(touchpad, &KEYS) {
            let wanted = match plan.0.get(&key) {
                Some(value) => *value != 0,
                None if originals.returns(key, restoring) => true,
                None => continue,
            };
            match (wanted, does(key, known, wanted, hook)) {
                (false, true) if !placed || !BASICS.contains(&key) => h.kept.insert(key),
                (true, false) => h.missing.insert(key),
                _ => continue,
            };
        }
        h.drags = placed && h.kept.contains(&K::ThreeFingerSlideEnabled);
        h
    }

    /// Whether MacPadify has to keep up something basic that Windows does not do yet.
    pub fn needs_basics(&self) -> bool {
        BASICS.iter().any(|key| self.missing.contains(key))
    }

    /// Whether MacPadify scrolls in Windows' place.
    pub fn scrolls(&self) -> bool {
        self.missing.contains(&K::PanEnabled)
    }

    /// `s` without what Windows still does.
    pub fn leave(&self, mut s: Settings) -> Settings {
        for key in &self.kept {
            match key {
                K::PanEnabled => s.scroll_zoom.scroll_engine = Engine::Windows,
                K::ZoomEnabled => s.scroll_zoom.pinch_engine = Engine::Windows,
                // Windows clicks at the first of two taps.
                K::TwoFingerTapEnabled => s.scroll_zoom.smart_zoom = false,
                K::TapAndDragEnabled if s.dragging.style == DragStyle::DoubleTapLock => {
                    s.dragging.style = DragStyle::DoubleTap;
                }
                // The drag has all three-finger swipes to itself.
                K::ThreeFingerSlideEnabled
                    if self.drags && s.dragging.style == DragStyle::ThreeFinger => {}
                K::ThreeFingerSlideEnabled => leave_slides(&mut s, FingerChoice::Three),
                K::FourFingerSlideEnabled => leave_slides(&mut s, FingerChoice::Four),
                K::ThreeFingerTapEnabled => {
                    if s.point_click.look_up == LookUp::ThreeFingerTap {
                        s.point_click.look_up = LookUp::Off;
                    }
                    unbind(&mut s, &["tap_three"]);
                }
                K::FourFingerTapEnabled => unbind(&mut s, &["tap_four"]),
                _ => {}
            }
        }
        s
    }

    /// `s` with the scrolling that Windows does not do yet. Pinch zoom stays with whoever does it; what
    /// Windows does not do yet is in [`Self::fallback`].
    pub fn keep_up(&self, mut s: Settings) -> Settings {
        if self.scrolls() {
            s.scroll_zoom.enabled = true;
            s.scroll_zoom.scroll_engine = Engine::Macpadify;
            if !mp_config::engine_takes_pinch(&s) {
                s.scroll_zoom.pinch_engine = Engine::Windows;
                s.scroll_zoom.zoom_in_out = !self.missing.contains(&K::ZoomEnabled);
            }
        }
        s
    }

    /// What else the engine has to do.
    pub fn fallback(&self) -> Fallback {
        Fallback {
            pinch: self.missing.contains(&K::ZoomEnabled),
            secondary_tap: self.missing.contains(&K::TwoFingerTapEnabled),
        }
    }
}

/// `s` with every group of features off, but MacPadify itself on: the start for
/// [`Handover::keep_up`] where Windows is to have everything.
pub fn nothing_of(s: &Settings) -> Settings {
    let mut s = s.clone();
    s.general.enabled = true;
    s.point_click.enabled = false;
    s.scroll_zoom.enabled = false;
    s.gestures.enabled = false;
    s.dragging.enabled = false;
    s.in_effect()
}

/// No swipe or drag with this many fingers.
fn leave_slides(s: &mut Settings, fingers: FingerChoice) {
    let g = &mut s.gestures;
    for choice in [
        &mut g.swipe_between_desktops,
        &mut g.mission_control,
        &mut g.app_expose,
    ] {
        if *choice == fingers {
            *choice = FingerChoice::Off;
        }
    }
    if fingers == FingerChoice::Four {
        let keys = [
            "swipe_up_four",
            "swipe_down_four",
            "swipe_left_four",
            "swipe_right_four",
        ];
        return unbind(s, &keys);
    }
    g.swipe_between_pages = match g.swipe_between_pages {
        PageSwipe::Three => PageSwipe::Off,
        PageSwipe::TwoOrThree => PageSwipe::TwoFingerScroll,
        other => other,
    };
    if s.dragging.style == DragStyle::ThreeFinger {
        s.dragging.style = DragStyle::Off;
    }
    let keys = [
        "swipe_up_three",
        "swipe_down_three",
        "swipe_left_three",
        "swipe_right_three",
    ];
    unbind(s, &keys);
}

/// Clears these bindings, in the app rules too.
fn unbind(s: &mut Settings, keys: &[&str]) {
    for key in keys {
        let b = &mut s.bindings;
        let action = match *key {
            "tap_three" => &mut b.tap_three,
            "tap_four" => &mut b.tap_four,
            "swipe_up_three" => &mut b.swipe_up_three,
            "swipe_down_three" => &mut b.swipe_down_three,
            "swipe_left_three" => &mut b.swipe_left_three,
            "swipe_right_three" => &mut b.swipe_right_three,
            "swipe_up_four" => &mut b.swipe_up_four,
            "swipe_down_four" => &mut b.swipe_down_four,
            "swipe_left_four" => &mut b.swipe_left_four,
            "swipe_right_four" => &mut b.swipe_right_four,
            _ => unreachable!("not a binding of a gesture Windows has: {key}"),
        };
        *action = Action::None;
        for rule in &mut s.app_rules {
            rule.bindings.remove(*key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_config::{AppRule, SystemAction};
    use mp_core::DeviceInfo;

    fn kept(keys: &[K]) -> Handover {
        Handover {
            kept: keys.iter().copied().collect(),
            ..Handover::default()
        }
    }

    fn missing(keys: &[K]) -> Handover {
        Handover {
            missing: keys.iter().copied().collect(),
            ..Handover::default()
        }
    }

    fn compiled(s: &Settings) -> EngineConfig {
        EngineConfig::compile(s, &DeviceInfo::mock())
    }

    /// Settings that use every gesture Windows has too, some only by an app rule.
    fn greedy() -> Settings {
        let copy = || Action::system(SystemAction::Copy);
        let mut s = Settings::default();
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        s.scroll_zoom.pinch_engine = Engine::Macpadify;
        s.bindings.tap_four = copy();
        s.bindings.swipe_up_four = copy();
        s.gestures.swipe_between_pages = PageSwipe::TwoOrThree;
        let keys = [
            "tap_three",
            "tap_four",
            "swipe_left_three",
            "swipe_down_four",
        ];
        s.app_rules = vec![AppRule {
            process: "a.exe".into(),
            bindings: keys.map(|k| (k.to_string(), copy())).into(),
            ..AppRule::default()
        }];
        s
    }

    /// For each key alone: with it kept, the plan has no reason to take it, so the engine does not
    /// do it either, and nothing else is given up.
    #[test]
    fn exactly_what_windows_still_does_is_left_to_it() {
        let mut lock = greedy();
        lock.dragging.style = DragStyle::DoubleTapLock;
        for s in [greedy(), lock] {
            let before = SystemPlan::from_settings(&s).0;
            for key in KEYS {
                let after = SystemPlan::from_settings(&kept(&[key]).leave(s.clone())).0;
                if before.get(&key) == Some(&0) {
                    let drags =
                        key == K::TapAndDragEnabled && s.dragging.style != DragStyle::DoubleTapLock;
                    assert!(drags || after.get(&key) != Some(&0), "{key:?}");
                }
                for other in KEYS {
                    if other != key {
                        assert_eq!(after.get(&other), before.get(&other), "{key:?} {other:?}");
                    }
                }
            }
        }
        let all = compiled(&kept(&KEYS).leave(greedy()));
        assert!(!all.scroll && !all.pinch && !all.secondary_tap && !all.smart_zoom);
        assert!(!all.three_finger_drag && all.swipe_fingers.is_empty());
        assert!(!all.tap_three_finger && !all.tap_four_finger && !all.page_swipe_three);
        assert!(
            all.edge_swipe && all.thumb_pinch,
            "Windows has no such gesture"
        );
        assert!(!compiled(&kept(&[K::ZoomEnabled]).leave(greedy())).pinch);
    }

    /// Scrolling and pinch zoom are two Windows settings, so each can be left on its own.
    #[test]
    fn pinch_zoom_is_kept_when_only_scrolling_is_left_to_windows() {
        let run = |keys: &[K]| {
            let h = kept(keys);
            h.fallback().add_to(compiled(&h.leave(greedy())))
        };
        let c = run(&[K::PanEnabled]);
        assert!(!c.scroll && c.pinch);
        assert!(!run(&[K::PanEnabled, K::ZoomEnabled]).pinch);
        let mut s = greedy();
        s.scroll_zoom.zoom_in_out = false;
        assert!(
            !compiled(&kept(&[K::PanEnabled]).leave(s)).pinch,
            "zoom is off"
        );
        // The other way round: Windows was to scroll and does not yet.
        let mut s = Settings::default();
        s.scroll_zoom.pinch_engine = Engine::Macpadify;
        let c = compiled(&missing(&[K::PanEnabled]).keep_up(s));
        assert!(c.scroll && c.pinch);
        let c = compiled(&missing(&[K::PanEnabled]).keep_up(Settings::default()));
        assert!(c.scroll && !c.pinch && c.windows_pinch);
    }

    /// Changed in the registry, Windows may follow only after a sign-out: what it did before is left
    /// to it. Scrolling is safe with MacPadify as long as the hook holds back Windows'.
    #[test]
    fn an_uncertain_gesture_has_one_owner() {
        let swipe = K::ThreeFingerSlideEnabled;
        let pan = K::PanEnabled;
        let taken = Does::Unsettled {
            set: false,
            before: Some(true),
        };
        assert!(does(swipe, taken, false, true));
        assert!(!does(pan, taken, false, true), "the hook holds it back");
        assert!(does(pan, taken, true, false), "no hook");
        let back = Does::Unsettled {
            set: true,
            before: Some(false),
        };
        assert!(!does(pan, back, true, true), "kept up until it is certain");
        assert!(!does(K::ZoomEnabled, back, true, true));

        // The record of what was before cannot be read.
        for set in [true, false] {
            let lost = Does::Unsettled { set, before: None };
            for key in [
                swipe,
                K::FourFingerSlideEnabled,
                K::ThreeFingerTapEnabled,
                K::FourFingerTapEnabled,
                K::TapAndDragEnabled,
            ] {
                assert!(does(key, lost, false, true), "{key:?} {set}");
            }
            assert!(!does(pan, lost, false, true), "with the hook");
            for key in BASICS {
                assert_eq!(does(key, lost, false, false), set, "{key:?}");
                assert_eq!(does(key, lost, true, false), set, "{key:?}");
            }
        }

        let unknown = |recorded| Does::Unknown { recorded };
        assert!(!does(pan, unknown(false), false, true));
        assert!(does(pan, unknown(false), false, false));
        assert!(does(swipe, unknown(false), false, true), "never taken");
        assert!(!does(swipe, unknown(true), false, true), "taken before");
        assert!(does(pan, unknown(true), true, true));
    }

    /// Switched off altogether, MacPadify goes on with just what Windows does not do yet.
    #[test]
    fn the_basics_are_kept_up_and_nothing_else() {
        let mut off = Settings::default();
        off.general.enabled = false;
        off.bindings.smart_zoom = Action::None;
        let run = |h: &Handover| {
            let c = compiled(&h.keep_up(nothing_of(&off))).basics();
            h.fallback().add_to(c)
        };

        let h = missing(&[K::PanEnabled]);
        assert!(h.needs_basics());
        let c = run(&h);
        assert!(c.scroll && !c.pinch && !c.secondary_tap && !c.pointer);

        let h = missing(&[K::PanEnabled, K::ZoomEnabled, K::TwoFingerTapEnabled]);
        let c = run(&h);
        assert!(c.scroll && c.pinch && c.secondary_tap && !c.pointer);

        let h = missing(&[K::TwoFingerTapEnabled]);
        let c = run(&h);
        assert!(!c.scroll && !c.pinch && c.secondary_tap);

        let h = missing(&[K::ZoomEnabled]);
        assert!(h.needs_basics());
        let c = run(&h);
        assert!(!c.scroll && c.pinch && !c.secondary_tap);

        let h = missing(&[K::ThreeFingerSlideEnabled]);
        assert!(!h.needs_basics(), "nobody needs these at once");
    }
}
