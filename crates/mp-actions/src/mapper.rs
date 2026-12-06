//! GestureEvent → OutputCommand. Runs on the engine thread right after the engine.

use std::sync::Arc;

use mp_config::{Action, AppRule, FingerChoice, MouseButton, MouseClickKind, PageSwipe, Settings};
use mp_core::{Button, Direction, OutputCommand};
use mp_engine::{GestureEvent, GestureKind, RotateDir};

use crate::keys;
use crate::transfer::SubpixelAccumulator;

/// Per-call context gathered by the agent (cheap; ForegroundApp is cached).
#[derive(Debug, Clone, Default)]
pub struct MapContext {
    /// Lower-case executable name of the foreground window, e.g. `"chrome.exe"`.
    pub foreground_process: Option<String>,
    /// DPI of the monitor under the cursor.
    pub dpi: f32,
    /// Try-it sandbox: system-level actions are reported, not executed (UI_DESIGN.md §5).
    pub sandbox: bool,
}

/// Mapper output for one event. `skipped` feeds the gesture log ("would run: Task View").
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mapped {
    pub commands: Vec<OutputCommand>,
    pub binding_key: Option<&'static str>,
    pub action: Option<Action>,
    pub skipped_in_sandbox: bool,
}

pub struct ActionMapper {
    settings: Arc<Settings>,
    drag_px: SubpixelAccumulator,
    pointer_px: SubpixelAccumulator,
    /// Button currently held by a three-finger drag (released on End/Cancel).
    drag_button: Option<Button>,
}

impl ActionMapper {
    pub fn new(settings: Arc<Settings>) -> Self {
        ActionMapper {
            settings,
            drag_px: SubpixelAccumulator::default(),
            pointer_px: SubpixelAccumulator::default(),
            drag_button: None,
        }
    }

    pub fn set_settings(&mut self, settings: Arc<Settings>) {
        self.settings = settings;
    }

    pub fn map(&mut self, ev: &GestureEvent, ctx: &MapContext) -> Mapped {
        if let Some(rule) = matching_rule(&self.settings.app_rules, ctx) {
            if rule.disable_all && !matches!(ev.kind, GestureKind::Drag { .. }) {
                return Mapped::default();
            }
        }
        match ev.kind {
            GestureKind::Drag { .. }
            | GestureKind::PointerMove { .. }
            | GestureKind::Scroll { .. }
            | GestureKind::Pinch { .. } => self.map_continuous(ev, ctx),
            _ => {
                let Some(key) = binding_key(&ev.kind, &self.settings) else {
                    return Mapped::default();
                };
                let action = resolve_action(key, &self.settings, ctx);
                let system_level =
                    matches!(action, Action::System { name } if name.is_system_level());
                if ctx.sandbox && system_level {
                    return Mapped {
                        commands: Vec::new(),
                        binding_key: Some(key),
                        action: Some(action),
                        skipped_in_sandbox: true,
                    };
                }
                Mapped {
                    commands: action_commands(&action),
                    binding_key: Some(key),
                    action: Some(action),
                    skipped_in_sandbox: false,
                }
            }
        }
    }

    /// Drag: Begin → Button down (logical `dragging.button`), Change → Move with gain ×
    /// `transfer::drag_acceleration` × dpi and `dragging.smoothing_frames`, End/Cancel → Button up.
    /// PointerMove/Scroll/Pinch: GESTURE_ENGINE.md §6; natural scrolling inverts wheel sign.
    fn map_continuous(&mut self, ev: &GestureEvent, ctx: &MapContext) -> Mapped {
        let _ = (
            ev,
            ctx,
            &mut self.drag_px,
            &mut self.pointer_px,
            &mut self.drag_button,
        );
        todo!("[P1] ActionMapper::map_continuous — drag first, then [P5] pointer/scroll/pinch")
    }

    /// Stuck-button guard, called when the engine resets or the agent pauses.
    pub fn release_all(&mut self) -> Vec<OutputCommand> {
        self.drag_px.reset();
        self.pointer_px.reset();
        self.drag_button = None;
        vec![OutputCommand::ReleaseAll]
    }
}

fn matching_rule<'a>(rules: &'a [AppRule], ctx: &MapContext) -> Option<&'a AppRule> {
    let process = ctx.foreground_process.as_deref()?;
    rules
        .iter()
        .find(|r| r.process.eq_ignore_ascii_case(process))
}

/// Which `Bindings` field a discrete gesture triggers under the current settings.
pub fn binding_key(kind: &GestureKind, s: &Settings) -> Option<&'static str> {
    let g = &s.gestures;
    let owns = |choice: FingerChoice, fingers: u8| choice.fingers() == Some(fingers);
    Some(match *kind {
        GestureKind::Tap { fingers: 3 } => {
            if s.point_click.look_up == mp_config::LookUp::ThreeFingerTap {
                "look_up"
            } else {
                "tap_three"
            }
        }
        GestureKind::Tap { fingers: 4 } => "tap_four",
        GestureKind::DoubleTap { fingers: 2 } if s.scroll_zoom.smart_zoom => "smart_zoom",
        GestureKind::Click {
            kind: mp_engine::ClickKind::Middle,
        } => "click_three",
        GestureKind::Click {
            kind: mp_engine::ClickKind::Force,
        } => "look_up",
        GestureKind::Rotate {
            dir: RotateDir::Clockwise,
        } => "rotate_cw",
        GestureKind::Rotate {
            dir: RotateDir::CounterClockwise,
        } => "rotate_ccw",
        GestureKind::EdgeSwipeFromRight => "notification_center",
        GestureKind::ThumbPinch { inward: true } if g.launchpad => "launchpad",
        GestureKind::ThumbPinch { inward: false } if g.show_desktop => "show_desktop",
        GestureKind::PageSwipe {
            dir: Direction::Left,
            ..
        } => "swipe_pages_left",
        GestureKind::PageSwipe {
            dir: Direction::Right,
            ..
        } => "swipe_pages_right",
        GestureKind::Swipe { fingers, dir } => match dir {
            Direction::Left | Direction::Right if owns(g.swipe_between_desktops, fingers) => {
                if dir == Direction::Left {
                    "desktops_left"
                } else {
                    "desktops_right"
                }
            }
            Direction::Left | Direction::Right
                if fingers == 3
                    && matches!(
                        g.swipe_between_pages,
                        PageSwipe::Three | PageSwipe::TwoOrThree
                    ) =>
            {
                if dir == Direction::Left {
                    "swipe_pages_left"
                } else {
                    "swipe_pages_right"
                }
            }
            Direction::Up if owns(g.mission_control, fingers) => "mission_control",
            Direction::Down if owns(g.app_expose, fingers) => "app_expose",
            _ => match (fingers, dir) {
                (3, Direction::Up) => "swipe_up_three",
                (3, Direction::Down) => "swipe_down_three",
                (3, Direction::Left) => "swipe_left_three",
                (3, Direction::Right) => "swipe_right_three",
                (4, Direction::Up) => "swipe_up_four",
                (4, Direction::Down) => "swipe_down_four",
                (4, Direction::Left) => "swipe_left_four",
                (4, Direction::Right) => "swipe_right_four",
                _ => return None,
            },
        },
        _ => return None,
    })
}

/// App-rule override first, then the global binding.
pub fn resolve_action(key: &str, s: &Settings, ctx: &MapContext) -> Action {
    if let Some(a) = matching_rule(&s.app_rules, ctx).and_then(|r| r.bindings.get(key)) {
        return a.clone();
    }
    let b = &s.bindings;
    match key {
        "look_up" => &b.look_up,
        "smart_zoom" => &b.smart_zoom,
        "rotate_cw" => &b.rotate_cw,
        "rotate_ccw" => &b.rotate_ccw,
        "swipe_pages_left" => &b.swipe_pages_left,
        "swipe_pages_right" => &b.swipe_pages_right,
        "desktops_left" => &b.desktops_left,
        "desktops_right" => &b.desktops_right,
        "notification_center" => &b.notification_center,
        "mission_control" => &b.mission_control,
        "app_expose" => &b.app_expose,
        "launchpad" => &b.launchpad,
        "show_desktop" => &b.show_desktop,
        "tap_three" => &b.tap_three,
        "tap_four" => &b.tap_four,
        "click_three" => &b.click_three,
        "swipe_up_three" => &b.swipe_up_three,
        "swipe_down_three" => &b.swipe_down_three,
        "swipe_left_three" => &b.swipe_left_three,
        "swipe_right_three" => &b.swipe_right_three,
        "swipe_up_four" => &b.swipe_up_four,
        "swipe_down_four" => &b.swipe_down_four,
        "swipe_left_four" => &b.swipe_left_four,
        "swipe_right_four" => &b.swipe_right_four,
        _ => &Action::None,
    }
    .clone()
}

/// Commands for a discrete action. Unparseable custom chords are logged and dropped
/// (the UI's ShortcutRecorder only produces valid ones).
pub fn action_commands(action: &Action) -> Vec<OutputCommand> {
    match action {
        Action::None => Vec::new(),
        Action::System { name } => match name.chord().map(keys::parse_chord) {
            Some(Ok(strokes)) => vec![OutputCommand::Keys(strokes)],
            Some(Err(e)) => {
                log::error!("chord for {name:?} invalid: {e}");
                Vec::new()
            }
            None => Vec::new(),
        },
        Action::Keys { chord } => match keys::parse_chord(&chord.0) {
            Ok(strokes) => vec![OutputCommand::Keys(strokes)],
            Err(e) => {
                log::warn!("ignoring shortcut {:?}: {e}", chord.0);
                Vec::new()
            }
        },
        Action::Mouse { button, kind } => {
            let button = logical_button(*button);
            let clicks = if *kind == MouseClickKind::DoubleClick {
                2
            } else {
                1
            };
            (0..clicks)
                .flat_map(|_| {
                    [
                        OutputCommand::Button { button, down: true },
                        OutputCommand::Button {
                            button,
                            down: false,
                        },
                    ]
                })
                .collect()
        }
        Action::Launch { path, args } => vec![OutputCommand::Launch {
            path: path.clone(),
            args: args.clone(),
        }],
    }
}

pub fn logical_button(b: MouseButton) -> Button {
    match b {
        MouseButton::Left => Button::Primary,
        MouseButton::Right => Button::Secondary,
        MouseButton::Middle => Button::Middle,
        MouseButton::X1 => Button::X1,
        MouseButton::X2 => Button::X2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_engine::Phase;

    fn discrete(kind: GestureKind) -> GestureEvent {
        GestureEvent {
            t: mp_core::Micros(0),
            phase: Phase::Discrete,
            kind,
        }
    }

    #[test]
    fn default_four_finger_up_is_task_view() {
        let s = Settings::default();
        assert_eq!(
            binding_key(
                &GestureKind::Swipe {
                    fingers: 4,
                    dir: Direction::Up
                },
                &s
            ),
            Some("mission_control")
        );
        let mut m = ActionMapper::new(Arc::new(s));
        let out = m.map(
            &discrete(GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Up,
            }),
            &MapContext::default(),
        );
        assert_eq!(out.commands.len(), 1);
        assert!(matches!(&out.commands[0], OutputCommand::Keys(k) if k.len() == 4));
    }

    #[test]
    fn sandbox_skips_system_level_actions() {
        let mut m = ActionMapper::new(Arc::new(Settings::default()));
        let ctx = MapContext {
            sandbox: true,
            ..Default::default()
        };
        let out = m.map(&discrete(GestureKind::EdgeSwipeFromRight), &ctx);
        assert!(out.skipped_in_sandbox);
        assert!(out.commands.is_empty());
    }

    #[test]
    fn app_rule_overrides_and_disables() {
        let mut s = Settings::default();
        let mut rule = AppRule {
            process: "Game.exe".into(),
            ..Default::default()
        };
        rule.bindings.insert("show_desktop".into(), Action::None);
        s.app_rules.push(rule);
        let ctx = MapContext {
            foreground_process: Some("game.exe".into()),
            ..Default::default()
        };
        assert_eq!(resolve_action("show_desktop", &s, &ctx), Action::None);
        s.app_rules[0].disable_all = true;
        let mut m = ActionMapper::new(Arc::new(s));
        assert_eq!(
            m.map(&discrete(GestureKind::Tap { fingers: 3 }), &ctx),
            Mapped::default()
        );
    }

    #[test]
    fn three_finger_horizontal_without_owner_uses_generic_binding() {
        let s = Settings::default();
        assert_eq!(
            binding_key(
                &GestureKind::Swipe {
                    fingers: 3,
                    dir: Direction::Left
                },
                &s
            ),
            Some("swipe_left_three")
        );
    }
}
