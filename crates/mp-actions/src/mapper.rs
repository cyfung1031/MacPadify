//! GestureEvent → OutputCommand. Runs on the engine thread right after the engine.

use std::sync::Arc;

use mp_config::{
    Action, AppRule, DeviceOverrides, DragStyle, FingerChoice, MouseButton, MouseClickKind,
    PageSwipe, Settings, Shell,
};
use mp_core::{Button, CommandBatch, Direction, LaunchCommand, Micros, OutputCommand, Vec2};
use mp_engine::{GestureEvent, GestureKind, Phase, RotateDir};

use crate::keys;
use crate::transfer::{self, FrameSmoother, SubpixelAccumulator};

/// Per-call context gathered by the agent. It borrows the foreground name, so building one per
/// event batch allocates nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct MapContext<'a> {
    /// Lower-case executable name of the foreground window, e.g. `"chrome.exe"`. `None` when
    /// unknown, or when no app rule exists to match it against.
    pub foreground_process: Option<&'a str>,
    /// DPI of the monitor under the cursor. Zero, negative or non-finite means unknown: the
    /// transfer curves then use `transfer::DEFAULT_DPI` (96).
    pub dpi: f32,
    /// Try-it sandbox: system-level actions are reported, not executed (UI_DESIGN.md §5).
    pub sandbox: bool,
    /// The Windows shell: a few system actions have another shortcut on Windows 10.
    pub shell: Shell,
    /// Settings of the touchpad the events came from, if it has any (SETTINGS_SPEC.md §7).
    /// Its drag speed and acceleration replace the global ones.
    pub device: Option<&'a DeviceOverrides>,
}

/// Mapper output for one event. `skipped` feeds the gesture log ("would run: Task View").
/// `commands` is inline (`CommandBatch`), so mapping a frame never allocates.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mapped {
    /// What to send, in order.
    pub commands: CommandBatch,
    /// The `Bindings` field a discrete gesture resolved to, if any.
    pub binding_key: Option<&'static str>,
    /// The action that binding holds for the foreground app.
    pub action: Option<Action>,
    /// The action is system-level and the Try-it sandbox reported it instead of running it.
    pub skipped_in_sandbox: bool,
}

/// Turns recognizer events into output commands. Holds the per-gesture state of the
/// continuous mappings (drag motion, sub-pixel remainders, the held drag button).
pub struct ActionMapper {
    settings: Arc<Settings>,
    /// Sub-pixel remainder of the drag motion.
    drag_px: SubpixelAccumulator,
    /// Reserved for the [P5] pointer/scroll mapping; cleared with the other state.
    pointer_px: SubpixelAccumulator,
    /// `dragging.smoothing_frames` window and the motion it still owes.
    drag_smooth: FrameSmoother,
    /// Timestamp of the previous drag event, for finger speed.
    drag_last_t: Option<Micros>,
    /// Finger speed (mm/ms) of the previous drag frame, reused when timestamps do not advance.
    drag_speed: f32,
    /// Button currently held by a three-finger drag (released on End/Cancel).
    drag_button: Option<Button>,
    /// A `dragging.move_cursor_only` drag is moving the cursor without a button.
    drag_moving: bool,
}

impl ActionMapper {
    /// A mapper for `settings`, holding nothing.
    pub fn new(settings: Arc<Settings>) -> Self {
        ActionMapper {
            settings,
            drag_px: SubpixelAccumulator::default(),
            pointer_px: SubpixelAccumulator::default(),
            drag_smooth: FrameSmoother::default(),
            drag_last_t: None,
            drag_speed: 0.0,
            drag_button: None,
            drag_moving: false,
        }
    }

    /// Uses `settings` from the next event on. Held buttons and gesture state are kept.
    pub fn set_settings(&mut self, settings: Arc<Settings>) {
        self.settings = settings;
    }

    /// Maps one engine event. An app rule with `disable_all` suppresses every gesture in that
    /// app. A drag in progress when such an app comes to the foreground is released on its first
    /// event there (Change, End or Cancel): the button goes up and the owed motion is dropped,
    /// not moved into the app. The drag stays released for the rest of that gesture, even if
    /// the app changes back; only a new `Begin` presses again.
    pub fn map(&mut self, ev: &GestureEvent, ctx: &MapContext<'_>) -> Mapped {
        if let Some(rule) = matching_rule(&self.settings.app_rules, ctx) {
            if rule.disable_all {
                return if matches!(ev.kind, GestureKind::Drag { .. }) {
                    self.release_suppressed_drag()
                } else {
                    Mapped::default()
                };
            }
        }
        match ev.kind {
            GestureKind::Drag { .. }
            | GestureKind::PointerMove { .. }
            | GestureKind::Scroll { .. }
            | GestureKind::Pinch { .. } => self.map_continuous(ev, ctx),
            _ => {
                let Some(mut key) = binding_key(&ev.kind, &self.settings) else {
                    return Mapped::default();
                };
                let mut action = resolve_action(key, &self.settings, ctx);
                // Look up owns the three-finger tap, but not when it has nothing to run here:
                // then the tap's own binding applies (SETTINGS_SPEC.md §6).
                if key == "look_up"
                    && matches!(ev.kind, GestureKind::Tap { .. })
                    && !action.is_effective()
                {
                    key = "tap_three";
                    action = resolve_action(key, &self.settings, ctx);
                }
                let system_level =
                    matches!(action, Action::System { name } if name.is_system_level());
                if ctx.sandbox && system_level {
                    return Mapped {
                        commands: CommandBatch::new(),
                        binding_key: Some(key),
                        action: Some(action),
                        skipped_in_sandbox: true,
                    };
                }
                Mapped {
                    commands: action_commands(&action, ctx.shell),
                    binding_key: Some(key),
                    action: Some(action),
                    skipped_in_sandbox: false,
                }
            }
        }
    }

    fn map_continuous(&mut self, ev: &GestureEvent, ctx: &MapContext<'_>) -> Mapped {
        let commands = match ev.kind {
            GestureKind::Drag { delta } => self.map_drag(ev, delta, ctx),
            // [P5] Pointer, scroll and pinch mapping is not implemented yet (GESTURE_ENGINE.md §6).
            // Until it lands these events are dropped here; the engine never panics on them.
            GestureKind::PointerMove { .. }
            | GestureKind::Scroll { .. }
            | GestureKind::Pinch { .. } => {
                log::debug!("[P5] continuous pointer/scroll/pinch event dropped (not mapped yet)");
                CommandBatch::new()
            }
            _ => CommandBatch::new(),
        };
        Mapped {
            commands,
            ..Mapped::default()
        }
    }

    /// Three-finger drag. Begin presses the logical `dragging.button`. Change moves the cursor:
    /// finger speed → `transfer::drag_px` (gain × acceleration × dpi) → `dragging.smoothing_frames`
    /// → sub-pixel rounding. End flushes the smoothing tail, then releases. Cancel releases at
    /// once and drops the tail (device lost, so the motion is no longer trustworthy).
    /// Change or End without a held button is ignored.
    fn map_drag(&mut self, ev: &GestureEvent, delta: Vec2, ctx: &MapContext<'_>) -> CommandBatch {
        match ev.phase {
            Phase::Begin => {
                let d = &self.settings.dragging;
                if d.style == DragStyle::Off {
                    return CommandBatch::new();
                }
                if d.move_cursor_only {
                    // Move only: let go of a button a previous drag still holds, press nothing.
                    let mut out = self.drain_drag_tail();
                    if let Some(held) = self.drag_button.take() {
                        out.push(OutputCommand::Button {
                            button: held,
                            down: false,
                        });
                    }
                    self.drag_moving = true;
                    self.reset_drag_motion(Some(ev.t));
                    return out;
                }
                self.drag_moving = false;
                let button = logical_button(d.button);
                // At most `MAX_TAIL_CHUNKS + 2` commands: the motion tail, the old button up, the
                // new button down.
                let mut out = CommandBatch::new();
                if self.drag_button != Some(button) {
                    if let Some(held) = self.drag_button {
                        out.extend(self.drain_drag_tail());
                        out.push(OutputCommand::Button {
                            button: held,
                            down: false,
                        });
                    }
                    out.push(OutputCommand::Button { button, down: true });
                    self.drag_button = Some(button);
                } else {
                    // Begin while already held (protocol repeat): keep the button, settle the old motion.
                    out.extend(self.drain_drag_tail());
                }
                self.reset_drag_motion(Some(ev.t));
                out
            }
            Phase::Change => {
                if self.drag_button.is_none() && !self.drag_moving {
                    return CommandBatch::new();
                }
                let d = &self.settings.dragging;
                let pad = ctx.device;
                let (cursor_speed, cursor_accel, frames) = (
                    pad.and_then(|o| o.dragging_cursor_speed)
                        .unwrap_or(d.cursor_speed),
                    pad.and_then(|o| o.dragging_cursor_acceleration)
                        .unwrap_or(d.cursor_acceleration),
                    usize::from(d.smoothing_frames),
                );
                let speed = self.frame_speed(ev.t, delta);
                let px = transfer::drag_px(delta, speed, cursor_speed, cursor_accel, ctx.dpi);
                let avg = self.drag_smooth.push(px, frames);
                let (dx, dy) = self.drag_px.push_px(avg);
                let mut out = CommandBatch::new();
                if dx != 0 || dy != 0 {
                    out.push(OutputCommand::Move { dx, dy });
                }
                out
            }
            Phase::End => {
                if std::mem::take(&mut self.drag_moving) {
                    let out = self.drain_drag_tail();
                    self.reset_drag_motion(None);
                    return out;
                }
                let Some(button) = self.drag_button.take() else {
                    self.reset_drag_motion(None);
                    return CommandBatch::new();
                };
                // At most `MAX_TAIL_CHUNKS + 1` commands: the motion tail and the button up.
                let mut out = self.drain_drag_tail();
                out.push(OutputCommand::Button {
                    button,
                    down: false,
                });
                self.reset_drag_motion(None);
                out
            }
            Phase::Cancel => {
                self.drag_moving = false;
                let Some(button) = self.drag_button.take() else {
                    self.reset_drag_motion(None);
                    return CommandBatch::new();
                };
                self.reset_drag_motion(None);
                one(OutputCommand::Button {
                    button,
                    down: false,
                })
            }
            Phase::Discrete => CommandBatch::new(),
        }
    }

    /// Finger speed (mm/ms) for a drag frame. Timestamps that do not advance (equal or
    /// earlier than the last event) reuse the previous frame's speed, so no division by zero.
    fn frame_speed(&mut self, t: Micros, delta: Vec2) -> f32 {
        let elapsed_us = self
            .drag_last_t
            .map_or(0, |last| t.0.saturating_sub(last.0));
        self.drag_last_t = Some(t);
        if elapsed_us > 0 {
            let speed = delta.length() / (elapsed_us as f32 / 1000.0);
            self.drag_speed = if speed.is_nan() { 0.0 } else { speed };
        }
        self.drag_speed
    }

    /// Emits the smoothing tail and the sub-pixel remainder of the current drag. The tail can
    /// exceed one frame's `MAX_FRAME_PX` bound (see `FrameSmoother`), so it is split into
    /// bounded Moves (at most `MAX_TAIL_CHUNKS`) instead of being clamped: the total is kept.
    fn drain_drag_tail(&mut self) -> CommandBatch {
        let mut rest = self.drag_smooth.flush();
        let mut out = CommandBatch::new();
        for _ in 1..transfer::MAX_TAIL_CHUNKS {
            let chunk = Vec2::new(
                rest.x
                    .clamp(-transfer::MAX_FRAME_PX, transfer::MAX_FRAME_PX),
                rest.y
                    .clamp(-transfer::MAX_FRAME_PX, transfer::MAX_FRAME_PX),
            );
            rest = rest - chunk;
            let (dx, dy) = self.drag_px.push_px(chunk);
            if dx != 0 || dy != 0 {
                out.push(OutputCommand::Move { dx, dy });
            }
            if rest == Vec2::ZERO {
                break;
            }
        }
        if rest != Vec2::ZERO {
            log::debug!("drag tail beyond the proven bound dropped");
        }
        let (fx, fy) = self.drag_px.finish();
        match out.last_mut() {
            Some(OutputCommand::Move { dx, dy }) => {
                *dx += fx;
                *dy += fy;
            }
            _ if fx != 0 || fy != 0 => out.push(OutputCommand::Move { dx: fx, dy: fy }),
            _ => {}
        }
        out
    }

    /// Release of a drag whose app is disabled: the held button goes up, the motion tail is dropped.
    fn release_suppressed_drag(&mut self) -> Mapped {
        self.drag_moving = false;
        let commands = self
            .drag_button
            .take()
            .map(|button| OutputCommand::Button {
                button,
                down: false,
            })
            .into_iter()
            .collect();
        self.reset_drag_motion(None);
        Mapped {
            commands,
            ..Mapped::default()
        }
    }

    fn reset_drag_motion(&mut self, t: Option<Micros>) {
        self.drag_px.reset();
        self.drag_smooth.reset();
        self.drag_last_t = t;
        self.drag_speed = 0.0;
    }

    /// Stuck-button guard, called when the engine resets or the agent pauses.
    pub fn release_all(&mut self) -> CommandBatch {
        self.reset_drag_motion(None);
        self.pointer_px.reset();
        self.drag_button = None;
        self.drag_moving = false;
        one(OutputCommand::ReleaseAll)
    }
}

// A drag Begin that switches buttons is the largest batch: the whole tail, one up, one down.
const _: () = assert!(
    transfer::MAX_TAIL_CHUNKS + 2 <= mp_core::MAX_COMMANDS_PER_EVENT,
    "a command batch must hold a drag's whole motion tail plus a button switch"
);

/// A batch holding exactly `cmd`.
fn one(cmd: OutputCommand) -> CommandBatch {
    let mut b = CommandBatch::new();
    b.push(cmd);
    b
}

fn matching_rule<'a>(rules: &'a [AppRule], ctx: &MapContext<'_>) -> Option<&'a AppRule> {
    mp_config::matching_rule(rules, ctx.foreground_process?)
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
pub fn resolve_action(key: &str, s: &Settings, ctx: &MapContext<'_>) -> Action {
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

/// Commands for a discrete action in `shell`. Unparseable custom chords are logged and dropped
/// (the UI's ShortcutRecorder only produces valid ones).
pub fn action_commands(action: &Action, shell: Shell) -> CommandBatch {
    match action {
        Action::None => CommandBatch::new(),
        Action::System { name } => match name.chord_in(shell).map(keys::parse_chord) {
            Some(Ok(strokes)) => one(OutputCommand::Keys(strokes)),
            Some(Err(e)) => {
                log::error!("chord for {name:?} invalid: {e}");
                CommandBatch::new()
            }
            None => CommandBatch::new(),
        },
        Action::Keys { chord } => match keys::parse_chord(&chord.0) {
            Ok(strokes) => one(OutputCommand::Keys(strokes)),
            Err(e) => {
                log::warn!("ignoring shortcut {:?}: {e}", chord.0);
                CommandBatch::new()
            }
        },
        Action::Mouse { button, kind } => {
            let button = logical_button(*button);
            // Up to two clicks of two commands each: the batch's full capacity.
            let clicks = if *kind == MouseClickKind::DoubleClick {
                2
            } else {
                1
            };
            let mut out = CommandBatch::new();
            for _ in 0..clicks {
                out.push(OutputCommand::Button { button, down: true });
                out.push(OutputCommand::Button {
                    button,
                    down: false,
                });
            }
            out
        }
        Action::Launch { path, args } => one(OutputCommand::Launch(Box::new(LaunchCommand {
            path: path.clone(),
            args: args.clone(),
        }))),
    }
}

/// The output button for a settings button. Left and right are logical: the sink resolves
/// swapped buttons.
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

    fn discrete(kind: GestureKind) -> GestureEvent {
        GestureEvent {
            t: mp_core::Micros(0),
            phase: Phase::Discrete,
            kind,
        }
    }

    /// Win+N does nothing on Windows 10: its Action Center opens with Win+A.
    #[test]
    fn the_notification_centre_opens_with_the_shortcut_of_each_shell() {
        let action = Action::system(mp_config::SystemAction::NotificationCenter);
        for (shell, chord) in [(Shell::Windows10, "Win+A"), (Shell::Windows11, "Win+N")] {
            let want = keys::parse_chord(chord).unwrap();
            assert_eq!(
                action_commands(&action, shell).first(),
                Some(&OutputCommand::Keys(want)),
                "{shell:?}"
            );
        }
        assert_eq!(Shell::from_build("19045"), Shell::Windows10);
        assert_eq!(Shell::from_build("22000"), Shell::Windows11);
        assert_eq!(Shell::from_build("?"), Shell::Windows11);
    }

    /// Drag event at `t_us` microseconds with a finger delta in mm.
    fn drag(phase: Phase, t_us: u64, dx: f32, dy: f32) -> GestureEvent {
        GestureEvent {
            t: Micros(t_us),
            phase,
            kind: GestureKind::Drag {
                delta: Vec2::new(dx, dy),
            },
        }
    }

    /// Settings where drag motion is exactly `mm × dpi / 25.4` (gain 1×, linear acceleration, no smoothing).
    fn linear_settings() -> Settings {
        let mut s = Settings::default();
        s.dragging.cursor_speed = 0.5;
        s.dragging.cursor_acceleration = 0.0;
        s.dragging.smoothing_frames = 1;
        s
    }

    fn ctx_dpi(dpi: f32) -> MapContext<'static> {
        MapContext {
            dpi,
            ..Default::default()
        }
    }

    /// Drives the mapper with `events`, collecting every command in order.
    fn run(
        m: &mut ActionMapper,
        events: &[GestureEvent],
        ctx: &MapContext<'_>,
    ) -> Vec<OutputCommand> {
        events.iter().flat_map(|e| m.map(e, ctx).commands).collect()
    }

    fn total_move(cmds: &[OutputCommand]) -> (i64, i64) {
        cmds.iter().fold((0, 0), |(x, y), c| match c {
            OutputCommand::Move { dx, dy } => (x + i64::from(*dx), y + i64::from(*dy)),
            _ => (x, y),
        })
    }

    fn button(b: Button, down: bool) -> OutputCommand {
        OutputCommand::Button { button: b, down }
    }

    /// MP-12: an unavailable Look up falls back to `tap_three`; a custom one keeps the tap.
    #[test]
    fn a_three_finger_tap_runs_look_up_or_falls_back_to_tap_three() {
        let tap = discrete(GestureKind::Tap { fingers: 3 });
        let copy = Action::system(mp_config::SystemAction::Copy);
        let paste = Action::system(mp_config::SystemAction::Paste);
        let mut s = Settings::default();
        s.bindings.tap_three = copy.clone();
        let mapped = ActionMapper::new(Arc::new(s.clone())).map(&tap, &ctx_dpi(96.0));
        assert_eq!(mapped.binding_key, Some("tap_three"));
        assert_eq!(mapped.action, Some(copy));
        assert!(!mapped.commands.is_empty());

        s.bindings.look_up = paste.clone();
        let mapped = ActionMapper::new(Arc::new(s)).map(&tap, &ctx_dpi(96.0));
        assert_eq!(mapped.binding_key, Some("look_up"));
        assert_eq!(mapped.action, Some(paste));
    }

    #[test]
    fn drag_begin_presses_and_end_releases_the_default_button() {
        let mut m = ActionMapper::new(Arc::new(Settings::default()));
        let ctx = ctx_dpi(96.0);
        assert_eq!(
            run(&mut m, &[drag(Phase::Begin, 0, 0.0, 0.0)], &ctx),
            vec![button(Button::Primary, true)]
        );
        assert_eq!(
            run(&mut m, &[drag(Phase::End, 10_000, 0.0, 0.0)], &ctx),
            vec![button(Button::Primary, false)]
        );
    }

    /// `move_cursor_only`: the drag moves the cursor and never presses a button.
    #[test]
    fn a_move_only_drag_moves_without_a_button() {
        let mut s = linear_settings();
        s.dragging.move_cursor_only = true;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = ctx_dpi(96.0);
        let out = run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 8_000, 25.4, 0.0),
                drag(Phase::End, 16_000, 0.0, 0.0),
            ],
            &ctx,
        );
        assert!(
            !out.iter()
                .any(|c| matches!(c, OutputCommand::Button { .. })),
            "{out:?}"
        );
        assert_eq!(total_move(&out), (96, 0));
        // After the End, a stray Change moves nothing.
        assert!(run(&mut m, &[drag(Phase::Change, 24_000, 5.0, 0.0)], &ctx).is_empty());
    }

    #[test]
    fn drag_uses_the_logical_button_from_settings() {
        let mut s = Settings::default();
        s.dragging.button = mp_config::MouseButton::Right;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = ctx_dpi(96.0);
        assert_eq!(
            run(&mut m, &[drag(Phase::Begin, 0, 0.0, 0.0)], &ctx),
            vec![button(Button::Secondary, true)]
        );
        assert_eq!(
            run(&mut m, &[drag(Phase::End, 1, 0.0, 0.0)], &ctx),
            vec![button(Button::Secondary, false)]
        );
    }

    #[test]
    fn drag_change_moves_by_mm_times_dpi_over_25_4() {
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        let ctx = ctx_dpi(25.4); // 1 mm = 1 px
        let out = run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 10_000, 10.0, -4.0),
            ],
            &ctx,
        );
        assert_eq!(
            out,
            vec![
                button(Button::Primary, true),
                OutputCommand::Move { dx: 10, dy: -4 }
            ]
        );
    }

    #[test]
    fn drag_gain_scales_motion_at_the_slider_ends() {
        for (speed, expected) in [(0.0f32, 5), (1.0, 20)] {
            let mut s = linear_settings();
            s.dragging.cursor_speed = speed;
            let mut m = ActionMapper::new(Arc::new(s));
            let out = run(
                &mut m,
                &[
                    drag(Phase::Begin, 0, 0.0, 0.0),
                    drag(Phase::Change, 10_000, 10.0, 0.0),
                ],
                &ctx_dpi(25.4),
            );
            assert_eq!(total_move(&out), (expected, 0), "cursor_speed {speed}");
        }
    }

    #[test]
    fn a_touchpads_drag_speed_and_acceleration_replace_the_global_ones() {
        let drag_x = |s: Settings, pad: Option<&DeviceOverrides>| {
            let mut m = ActionMapper::new(Arc::new(s));
            let ctx = MapContext {
                device: pad,
                ..ctx_dpi(25.4)
            };
            let out = run(
                &mut m,
                &[
                    drag(Phase::Begin, 0, 0.0, 0.0),
                    drag(Phase::Change, 10_000, 10.0, 0.0),
                ],
                &ctx,
            );
            total_move(&out).0
        };
        let fast = DeviceOverrides {
            dragging_cursor_speed: Some(1.0),
            ..DeviceOverrides::default()
        };
        assert_eq!(drag_x(linear_settings(), None), 10);
        assert_eq!(drag_x(linear_settings(), Some(&fast)), 20);
        assert_eq!(
            drag_x(linear_settings(), Some(&DeviceOverrides::default())),
            10,
            "no override: the global speed"
        );

        let mut accelerated = linear_settings();
        accelerated.dragging.cursor_acceleration = 1.0;
        let linear_pad = DeviceOverrides {
            dragging_cursor_acceleration: Some(0.0),
            ..DeviceOverrides::default()
        };
        assert_ne!(drag_x(accelerated.clone(), None), 10);
        assert_eq!(drag_x(accelerated, Some(&linear_pad)), 10);
    }

    #[test]
    fn drag_sub_pixel_motion_is_not_lost_and_is_delivered_on_end() {
        // 0.3 px per frame, 10 frames: 3 px in total, none of it dropped.
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        let ctx = ctx_dpi(25.4);
        let mut events = vec![drag(Phase::Begin, 0, 0.0, 0.0)];
        events.extend((1..=10).map(|i| drag(Phase::Change, i * 10_000, 0.3, 0.0)));
        events.push(drag(Phase::End, 110_000, 0.0, 0.0));
        let out = run(&mut m, &events, &ctx);
        assert_eq!(total_move(&out), (3, 0));
        assert_eq!(
            out.last(),
            Some(&button(Button::Primary, false)),
            "release is the final command"
        );
    }

    #[test]
    fn drag_slow_motion_below_one_pixel_produces_no_empty_moves() {
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        let ctx = ctx_dpi(25.4);
        let out = run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 10_000, 0.2, 0.0),
                drag(Phase::Change, 20_000, 0.2, 0.0),
            ],
            &ctx,
        );
        assert!(out
            .iter()
            .all(|c| !matches!(c, OutputCommand::Move { dx: 0, dy: 0 })));
        assert_eq!(out, vec![button(Button::Primary, true)]);
    }

    #[test]
    fn drag_end_flushes_the_smoothing_tail() {
        let mut s = linear_settings();
        s.dragging.smoothing_frames = 4;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = ctx_dpi(25.4);
        let on_change = run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 10_000, 8.0, 0.0),
            ],
            &ctx,
        );
        assert_eq!(
            total_move(&on_change),
            (2, 0),
            "first frame of a 4-frame average"
        );
        let on_end = run(&mut m, &[drag(Phase::End, 20_000, 0.0, 0.0)], &ctx);
        assert_eq!(
            on_end,
            vec![
                OutputCommand::Move { dx: 6, dy: 0 },
                button(Button::Primary, false)
            ]
        );
    }

    #[test]
    fn drag_cancel_releases_without_flushing_the_tail() {
        let mut s = linear_settings();
        s.dragging.smoothing_frames = 4;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = ctx_dpi(25.4);
        run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 10_000, 8.0, 0.0),
            ],
            &ctx,
        );
        assert_eq!(
            run(&mut m, &[drag(Phase::Cancel, 20_000, 0.0, 0.0)], &ctx),
            vec![button(Button::Primary, false)]
        );
    }

    #[test]
    fn drag_change_and_end_without_begin_are_ignored() {
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        let ctx = ctx_dpi(25.4);
        assert!(run(
            &mut m,
            &[
                drag(Phase::Change, 1, 5.0, 5.0),
                drag(Phase::End, 2, 0.0, 0.0)
            ],
            &ctx
        )
        .is_empty());
        assert!(run(&mut m, &[drag(Phase::Cancel, 3, 0.0, 0.0)], &ctx).is_empty());
    }

    #[test]
    fn drag_is_ignored_when_dragging_style_is_off() {
        let mut s = linear_settings();
        s.dragging.style = DragStyle::Off;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = ctx_dpi(25.4);
        assert!(run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 1, 5.0, 0.0)
            ],
            &ctx
        )
        .is_empty());
    }

    #[test]
    fn drag_begin_while_held_with_same_button_does_not_press_twice() {
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        let ctx = ctx_dpi(25.4);
        run(&mut m, &[drag(Phase::Begin, 0, 0.0, 0.0)], &ctx);
        assert!(run(&mut m, &[drag(Phase::Begin, 1, 0.0, 0.0)], &ctx).is_empty());
        assert_eq!(
            run(&mut m, &[drag(Phase::End, 2, 0.0, 0.0)], &ctx),
            vec![button(Button::Primary, false)]
        );
    }

    #[test]
    fn drag_begin_after_button_change_releases_the_old_button_first() {
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        let ctx = ctx_dpi(25.4);
        run(&mut m, &[drag(Phase::Begin, 0, 0.0, 0.0)], &ctx);
        let mut s = linear_settings();
        s.dragging.button = mp_config::MouseButton::Middle;
        m.set_settings(Arc::new(s));
        let out = run(&mut m, &[drag(Phase::Begin, 1, 0.0, 0.0)], &ctx);
        assert_eq!(
            out,
            vec![button(Button::Primary, false), button(Button::Middle, true)]
        );
        assert_eq!(
            run(&mut m, &[drag(Phase::End, 2, 0.0, 0.0)], &ctx),
            vec![button(Button::Middle, false)]
        );
    }

    #[test]
    fn drag_button_switch_with_pending_motion_fills_three_commands() {
        // Worst drag Begin: motion tail, old button up, new button down. Must fit the batch.
        let mut s = linear_settings();
        s.dragging.smoothing_frames = 2;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = ctx_dpi(25.4);
        run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 1_000, 4.0, 0.0),
            ],
            &ctx,
        );
        let mut s2 = linear_settings();
        s2.dragging.button = mp_config::MouseButton::Right;
        m.set_settings(Arc::new(s2));
        let mapped = m.map(&drag(Phase::Begin, 2_000, 0.0, 0.0), &ctx);
        assert_eq!(mapped.commands.len(), 3, "{:?}", mapped.commands);
        assert_eq!(mapped.commands[1], button(Button::Primary, false));
        assert_eq!(mapped.commands[2], button(Button::Secondary, true));
    }

    #[test]
    fn double_click_is_two_down_up_pairs() {
        let double = Action::Mouse {
            button: mp_config::MouseButton::Left,
            kind: MouseClickKind::DoubleClick,
        };
        let cmds = action_commands(&double, Shell::default());
        assert_eq!(cmds.len(), 4, "two down/up pairs");
        assert_eq!(cmds[0], button(Button::Primary, true));
        assert_eq!(cmds[1], button(Button::Primary, false));
        assert_eq!(cmds[2], button(Button::Primary, true));
        assert_eq!(cmds[3], button(Button::Primary, false));
    }

    #[test]
    fn drag_begin_with_held_button_flushes_the_old_tail_before_release() {
        let mut s = linear_settings();
        s.dragging.smoothing_frames = 2;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = ctx_dpi(25.4);
        run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 1_000, 4.0, 0.0),
            ],
            &ctx,
        );
        let mut s2 = linear_settings();
        s2.dragging.button = mp_config::MouseButton::Right;
        m.set_settings(Arc::new(s2));
        let out = run(&mut m, &[drag(Phase::Begin, 2_000, 0.0, 0.0)], &ctx);
        assert_eq!(
            total_move(&out),
            (2, 0),
            "old motion delivered before its button goes up"
        );
        assert_eq!(out.last(), Some(&button(Button::Secondary, true)));
    }

    #[test]
    fn drag_zero_dpi_falls_back_to_96_dpi() {
        let events = [
            drag(Phase::Begin, 0, 0.0, 0.0),
            drag(Phase::Change, 10_000, 10.0, 0.0),
        ];
        let mut a = ActionMapper::new(Arc::new(linear_settings()));
        let mut b = ActionMapper::new(Arc::new(linear_settings()));
        let from_zero = run(&mut a, &events, &ctx_dpi(0.0));
        let from_96 = run(&mut b, &events, &ctx_dpi(96.0));
        assert_eq!(from_zero, from_96);
        assert_eq!(
            total_move(&from_96),
            (37, 0),
            "10 mm at 96 dpi, truncated per frame"
        );
    }

    #[test]
    fn drag_faster_motion_accelerates_more_than_slow_motion() {
        let mut s = Settings::default();
        s.dragging.cursor_acceleration = 1.0;
        s.dragging.cursor_speed = 0.5;
        let ctx = ctx_dpi(25.4);
        let mut slow = ActionMapper::new(Arc::new(s.clone()));
        let mut fast = ActionMapper::new(Arc::new(s));
        // Same 10 mm delta: 10 ms elapsed (fast, 1 mm/ms) versus 1000 ms (slow, 0.01 mm/ms).
        let slow_out = run(
            &mut slow,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 1_000_000, 10.0, 0.0),
            ],
            &ctx,
        );
        let fast_out = run(
            &mut fast,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 10_000, 10.0, 0.0),
            ],
            &ctx,
        );
        assert!(
            total_move(&fast_out).0 > total_move(&slow_out).0,
            "fast {fast_out:?} slow {slow_out:?}"
        );
    }

    #[test]
    fn drag_timestamps_that_do_not_advance_reuse_the_previous_speed() {
        let mut s = Settings::default();
        s.dragging.cursor_acceleration = 1.0;
        let ctx = ctx_dpi(25.4);
        // Equal and backwards timestamps must neither divide by zero nor produce NaN motion.
        let mut m = ActionMapper::new(Arc::new(s));
        let out = run(
            &mut m,
            &[
                drag(Phase::Begin, 5_000, 0.0, 0.0),
                drag(Phase::Change, 5_000, 4.0, 0.0),
                drag(Phase::Change, 1_000, 4.0, 0.0),
                drag(Phase::Change, 20_000, 4.0, 0.0),
            ],
            &ctx,
        );
        assert!(total_move(&out).0 > 0);
    }

    #[test]
    fn drag_nan_delta_is_dropped_and_the_next_frame_still_moves() {
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        let ctx = ctx_dpi(25.4);
        run(&mut m, &[drag(Phase::Begin, 0, 0.0, 0.0)], &ctx);
        assert!(run(
            &mut m,
            &[drag(Phase::Change, 10_000, f32::NAN, f32::NAN)],
            &ctx
        )
        .is_empty());
        assert_eq!(
            total_move(&run(&mut m, &[drag(Phase::Change, 20_000, 3.0, 0.0)], &ctx)),
            (3, 0)
        );
    }

    #[test]
    fn drag_infinite_delta_is_clamped_and_never_panics() {
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        let ctx = ctx_dpi(25.4);
        run(&mut m, &[drag(Phase::Begin, 0, 0.0, 0.0)], &ctx);
        let out = run(
            &mut m,
            &[drag(
                Phase::Change,
                10_000,
                f32::INFINITY,
                f32::NEG_INFINITY,
            )],
            &ctx,
        );
        let (x, y) = total_move(&out);
        assert!(x > 0 && y < 0, "{out:?}");
        assert!(x <= transfer::MAX_FRAME_PX as i64 && y >= -(transfer::MAX_FRAME_PX as i64));
        assert_eq!(
            total_move(&run(&mut m, &[drag(Phase::Change, 20_000, 1.0, 0.0)], &ctx)),
            (1, 0)
        );
    }

    #[test]
    fn drag_release_all_forgets_the_held_button_and_pending_motion() {
        let mut s = linear_settings();
        s.dragging.smoothing_frames = 4;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = ctx_dpi(25.4);
        run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 10_000, 8.0, 0.0),
            ],
            &ctx,
        );
        assert_eq!(m.release_all().as_slice(), [OutputCommand::ReleaseAll]);
        assert!(
            run(&mut m, &[drag(Phase::End, 20_000, 0.0, 0.0)], &ctx).is_empty(),
            "nothing left to release"
        );
    }

    #[test]
    fn app_rule_disable_all_suppresses_drag_but_end_still_releases() {
        let mut s = linear_settings();
        s.app_rules.push(AppRule {
            process: "game.exe".into(),
            disable_all: true,
            ..Default::default()
        });
        let mut m = ActionMapper::new(Arc::new(s));
        let game = MapContext {
            foreground_process: Some("GAME.exe"),
            dpi: 25.4,
            shell: Shell::default(),
            sandbox: false,
            device: None,
        };
        let desktop = ctx_dpi(25.4);
        assert!(run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 1, 5.0, 0.0)
            ],
            &game
        )
        .is_empty());
        // Drag started on the desktop, then the user switched into the disabled app: the first
        // event there releases (review ACT-02), not only the End.
        run(&mut m, &[drag(Phase::Begin, 10, 0.0, 0.0)], &desktop);
        assert_eq!(
            run(&mut m, &[drag(Phase::Change, 20, 5.0, 0.0)], &game),
            vec![button(Button::Primary, false)]
        );
        assert!(run(&mut m, &[drag(Phase::End, 30, 0.0, 0.0)], &game).is_empty());
    }

    #[test]
    fn disabled_app_mid_drag_releases_and_stays_released_until_a_new_begin() {
        let mut s = linear_settings();
        s.dragging.smoothing_frames = 4;
        s.app_rules.push(AppRule {
            process: "game.exe".into(),
            disable_all: true,
            ..Default::default()
        });
        let mut m = ActionMapper::new(Arc::new(s));
        let desktop = ctx_dpi(25.4);
        let game = MapContext {
            foreground_process: Some("game.exe"),
            ..ctx_dpi(25.4)
        };
        run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 10_000, 8.0, 0.0),
            ],
            &desktop,
        );
        assert_eq!(
            run(&mut m, &[drag(Phase::Change, 20_000, 1.0, 0.0)], &game),
            vec![button(Button::Primary, false)],
            "released at once, owed tail dropped"
        );
        // Back to the desktop before End: no motion, no re-press, no stale tail.
        assert!(run(
            &mut m,
            &[
                drag(Phase::Change, 30_000, 4.0, 0.0),
                drag(Phase::End, 40_000, 0.0, 0.0)
            ],
            &desktop
        )
        .is_empty());
        // A new gesture works normally.
        assert_eq!(
            run(&mut m, &[drag(Phase::Begin, 50_000, 0.0, 0.0)], &desktop),
            vec![button(Button::Primary, true)]
        );
    }

    #[test]
    fn clamped_drag_motion_is_conserved_through_the_smoothing_tail() {
        // Review ACT-01: N = 10, ten maximal equal frames, both signs, End and Cancel.
        let max = transfer::MAX_FRAME_PX as i64;
        for sign in [1.0f32, -1.0] {
            for end in [Phase::End, Phase::Cancel] {
                let mut s = linear_settings();
                s.dragging.smoothing_frames = 10;
                s.dragging.cursor_speed = 1.0; // 2× gain: the clamp must apply after it
                s.dragging.cursor_acceleration = 1.0;
                let mut m = ActionMapper::new(Arc::new(s));
                let ctx = ctx_dpi(25.4);
                let mut events = vec![drag(Phase::Begin, 0, 0.0, 0.0)];
                for k in 1..=10u64 {
                    events.push(drag(Phase::Change, k * 8_000, sign * 1.0e6, 0.0));
                }
                events.push(drag(end, 90_000, 0.0, 0.0));
                let out = run(&mut m, &events, &ctx);
                for c in &out {
                    if let OutputCommand::Move { dx, .. } = c {
                        assert!(i64::from(*dx).abs() <= max + 1, "{dx}");
                    }
                }
                assert_eq!(
                    out.last(),
                    Some(&button(Button::Primary, false)),
                    "release is last"
                );
                let (x, _) = total_move(&out);
                if end == Phase::End {
                    assert_eq!(x, sign as i64 * 10 * max, "every clamped pixel delivered");
                } else {
                    assert!(x.abs() < 10 * max, "Cancel drops the tail on purpose");
                }
            }
        }
    }

    #[test]
    fn button_switch_after_a_maximal_tail_fits_one_batch() {
        // The largest batch: a held drag with the longest smoothing tail, then a Begin with a
        // different button (tail, old up, new down). It must fit `CommandBatch` and keep order.
        let mut s = linear_settings();
        s.dragging.smoothing_frames = 10;
        s.dragging.cursor_speed = 1.0;
        s.dragging.cursor_acceleration = 1.0;
        let mut m = ActionMapper::new(Arc::new(s.clone()));
        let ctx = ctx_dpi(25.4);
        let mut events = vec![drag(Phase::Begin, 0, 0.0, 0.0)];
        for k in 1..=10u64 {
            events.push(drag(Phase::Change, k * 8_000, 1.0e6, 0.0));
        }
        run(&mut m, &events, &ctx);
        s.dragging.button = mp_config::MouseButton::Right;
        m.set_settings(Arc::new(s));
        let cmds = m.map(&drag(Phase::Begin, 90_000, 0.0, 0.0), &ctx).commands;
        let n = cmds.len();
        assert!(n <= mp_core::MAX_COMMANDS_PER_EVENT);
        assert!(n >= 4, "a split tail, then the switch: {cmds:?}");
        assert!(cmds[..n - 2]
            .iter()
            .all(|c| matches!(c, OutputCommand::Move { .. })));
        assert_eq!(cmds[n - 2], button(Button::Primary, false));
        assert_eq!(cmds[n - 1], button(Button::Secondary, true));
    }

    #[test]
    fn app_rule_disable_all_drops_the_owed_tail_on_end() {
        // Smoothing lag from frames before the switch must not move the cursor inside the app.
        let mut s = linear_settings();
        s.dragging.smoothing_frames = 4;
        s.app_rules.push(AppRule {
            process: "game.exe".into(),
            disable_all: true,
            ..Default::default()
        });
        let mut m = ActionMapper::new(Arc::new(s));
        let desktop = ctx_dpi(25.4);
        let game = MapContext {
            foreground_process: Some("game.exe"),
            ..ctx_dpi(25.4)
        };
        let before = run(
            &mut m,
            &[
                drag(Phase::Begin, 0, 0.0, 0.0),
                drag(Phase::Change, 10_000, 8.0, 0.0),
            ],
            &desktop,
        );
        assert_eq!(total_move(&before), (2, 0), "lag is owed before the switch");
        assert_eq!(
            run(&mut m, &[drag(Phase::End, 20_000, 0.0, 0.0)], &game),
            vec![button(Button::Primary, false)],
            "End in the disabled app releases without moving"
        );
    }

    #[test]
    fn continuous_pointer_scroll_and_pinch_are_dropped_without_panic() {
        let mut m = ActionMapper::new(Arc::new(Settings::default()));
        let ctx = ctx_dpi(96.0);
        let kinds = [
            GestureKind::PointerMove {
                delta: Vec2::new(1.0, 1.0),
            },
            GestureKind::Scroll {
                delta: Vec2::new(1.0, -1.0),
                momentum: false,
            },
            GestureKind::Pinch { scale: 1.2 },
        ];
        for kind in kinds {
            for phase in [
                Phase::Begin,
                Phase::Change,
                Phase::End,
                Phase::Cancel,
                Phase::Discrete,
            ] {
                let out = m.map(
                    &GestureEvent {
                        t: Micros(1),
                        phase,
                        kind,
                    },
                    &ctx,
                );
                assert_eq!(out, Mapped::default(), "{kind:?} {phase:?}");
            }
        }
    }

    #[test]
    fn drag_discrete_phase_produces_nothing() {
        let mut m = ActionMapper::new(Arc::new(linear_settings()));
        assert_eq!(
            m.map(&drag(Phase::Discrete, 0, 3.0, 0.0), &ctx_dpi(96.0)),
            Mapped::default()
        );
    }

    #[test]
    fn random_drag_sequences_stay_balanced_and_deliver_all_motion_on_end() {
        // Seeded property loop: random segments (Begin … Change* … End), random deltas, random
        // timestamps (including backwards steps) and random smoothing windows.
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        for _ in 0..300 {
            let mut s = linear_settings();
            s.dragging.smoothing_frames = 1 + (next() % 10) as u8;
            let mut m = ActionMapper::new(Arc::new(s));
            let ctx = ctx_dpi(25.4);
            let mut t: u64 = 0;
            for _ in 0..(1 + next() % 4) {
                t += u64::from(next() % 50_000);
                let mut segment = Vec::new();
                let (mut want_x, mut want_y) = (0.0f32, 0.0f32);
                let mut got = Vec::new();
                got.extend(m.map(&drag(Phase::Begin, t, 0.0, 0.0), &ctx).commands);
                for _ in 0..(next() % 40) {
                    // Backwards timestamps are allowed; the mapper must not care.
                    t = if next() % 8 == 0 {
                        t.saturating_sub(u64::from(next() % 3000))
                    } else {
                        t + u64::from(next() % 20_000)
                    };
                    let (dx, dy) = (
                        (next() % 2001) as f32 / 100.0 - 10.0,
                        (next() % 2001) as f32 / 100.0 - 10.0,
                    );
                    want_x += dx;
                    want_y += dy;
                    segment.push(drag(Phase::Change, t, dx, dy));
                }
                for e in &segment {
                    got.extend(m.map(e, &ctx).commands);
                }
                t += 1;
                got.extend(m.map(&drag(Phase::End, t, 0.0, 0.0), &ctx).commands);
                let (gx, gy) = total_move(&got);
                assert!(
                    (gx as f32 - want_x).abs() <= 0.5 + 1e-2,
                    "x: want {want_x} got {gx}"
                );
                assert!(
                    (gy as f32 - want_y).abs() <= 0.5 + 1e-2,
                    "y: want {want_y} got {gy}"
                );
                let downs = got
                    .iter()
                    .filter(|c| matches!(c, OutputCommand::Button { down: true, .. }))
                    .count();
                let ups = got
                    .iter()
                    .filter(|c| matches!(c, OutputCommand::Button { down: false, .. }))
                    .count();
                assert_eq!(
                    (downs, ups),
                    (1, 1),
                    "each segment presses and releases exactly once"
                );
            }
            assert!(run(&mut m, &[drag(Phase::End, t + 1, 0.0, 0.0)], &ctx_dpi(25.4)).is_empty());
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

    /// Two rules name the same process (case differs). The first one listed decides: a
    /// `disable_all` rule listed first silences the app, a live rule listed first fires.
    #[test]
    fn duplicate_process_rules_first_one_decides() {
        let swipe = discrete(GestureKind::Swipe {
            fingers: 4,
            dir: Direction::Up,
        });
        let ctx = MapContext {
            foreground_process: Some("x.exe"),
            ..Default::default()
        };
        let live = AppRule {
            process: "x.exe".into(),
            disable_all: false,
            bindings: std::collections::BTreeMap::from([(
                "swipe_up_four".to_owned(),
                Action::Keys {
                    chord: mp_config::KeyChord::new("Ctrl+Shift+Esc"),
                },
            )]),
        };
        let silenced = AppRule {
            process: "X.EXE".into(),
            disable_all: true,
            ..Default::default()
        };
        let settings = |rules: Vec<AppRule>| {
            let mut s = Settings::default();
            // Keep Task View and the other 4-finger choices out of the way of the binding.
            s.gestures.mission_control = FingerChoice::Off;
            s.gestures.app_expose = FingerChoice::Off;
            s.gestures.swipe_between_desktops = FingerChoice::Off;
            s.app_rules = rules;
            s
        };
        let mut shadowed =
            ActionMapper::new(Arc::new(settings(vec![silenced.clone(), live.clone()])));
        assert!(shadowed.map(&swipe, &ctx).commands.is_empty());
        let mut first = ActionMapper::new(Arc::new(settings(vec![live, silenced])));
        assert_eq!(first.map(&swipe, &ctx).commands.len(), 1);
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
            foreground_process: Some("game.exe"),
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
