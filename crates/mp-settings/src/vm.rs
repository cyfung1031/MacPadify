//! View-model: Settings ⇄ `Bridge` properties. Option tables here are the single source of
//! truth for dropdown order (the markup only shows the labels Rust gives it).

use mp_config::system_plan::{
    DRAG_LOCK_READY, ENGINE_CLICK_READY, ENGINE_PINCH_READY, ENGINE_ROTATE_READY,
    ENGINE_THUMB_PINCH_READY, STRICT_PALM_READY,
};
use mp_config::*;
use slint::{ModelRc, SharedString, VecModel};

use crate::{BindingRow, Bridge};

// ───────────────────────────── option tables ─────────────────────────────

pub const LOOK_UP: &[(&str, LookUp)] = &[
    ("Off", LookUp::Off),
    ("Tap with three fingers", LookUp::ThreeFingerTap),
    ("Force click with one finger", LookUp::ForceClick),
];
pub const SECONDARY_CLICK: &[(&str, SecondaryClick)] = &[
    ("Off", SecondaryClick::Off),
    ("Click or tap with two fingers", SecondaryClick::TwoFinger),
    ("Click in bottom right corner", SecondaryClick::BottomRight),
    ("Click in bottom left corner", SecondaryClick::BottomLeft),
];
pub const ENGINE: &[(&str, Engine)] = &[
    ("Windows", Engine::Windows),
    ("MacPadify", Engine::Macpadify),
];
pub const PRESSURE: &[(&str, ClickPressure)] = &[
    ("Light", ClickPressure::Light),
    ("Medium", ClickPressure::Medium),
    ("Firm", ClickPressure::Firm),
];
pub const MOMENTUM: &[(&str, Momentum)] = &[
    ("Off", Momentum::Off),
    ("Short", Momentum::Short),
    ("Natural", Momentum::Natural),
    ("Long", Momentum::Long),
];
pub const PAGE_SWIPE: &[(&str, PageSwipe)] = &[
    ("Off", PageSwipe::Off),
    (
        "Scroll left or right with two fingers",
        PageSwipe::TwoFingerScroll,
    ),
    ("Swipe with three fingers", PageSwipe::Three),
    ("Swipe with two or three fingers", PageSwipe::TwoOrThree),
];
pub const FINGERS: &[(&str, FingerChoice)] = &[
    ("Off", FingerChoice::Off),
    ("Swipe with three fingers", FingerChoice::Three),
    ("Swipe with four fingers", FingerChoice::Four),
];
pub const DRAG_STYLE: &[(&str, DragStyle)] = &[
    ("Off", DragStyle::Off),
    ("Three finger drag", DragStyle::ThreeFinger),
    ("Double-tap and drag", DragStyle::DoubleTap),
    (
        "Double-tap and drag with drag lock",
        DragStyle::DoubleTapLock,
    ),
];
pub const DRAG_BUTTON: &[(&str, MouseButton)] = &[
    ("Primary", MouseButton::Left),
    ("Secondary", MouseButton::Right),
    ("Middle", MouseButton::Middle),
];
pub const PALM: &[(&str, PalmRejection)] = &[
    ("Off", PalmRejection::Off),
    ("Normal", PalmRejection::Normal),
    ("Strict", PalmRejection::Strict),
];
pub const LOG_LEVEL: &[(&str, LogLevel)] = &[
    ("Off", LogLevel::Off),
    ("Errors", LogLevel::Error),
    ("Warnings", LogLevel::Warn),
    ("Info", LogLevel::Info),
    ("Debug", LogLevel::Debug),
    ("Trace", LogLevel::Trace),
];

/// (binding key, row title). Main rows first; `EXTRA_BINDINGS` go under Fine tuning.
pub const MAIN_BINDINGS: &[(&str, &str)] = &[
    ("look_up", "Look up"),
    ("smart_zoom", "Smart zoom"),
    ("swipe_pages_right", "Swipe pages right"),
    ("swipe_pages_left", "Swipe pages left"),
    ("desktops_left", "Swipe desktops left"),
    ("desktops_right", "Swipe desktops right"),
    ("notification_center", "Notification Center"),
    ("mission_control", "Mission Control"),
    ("app_expose", "App Exposé"),
    ("launchpad", "Launchpad"),
    ("show_desktop", "Show Desktop"),
];
pub const EXTRA_BINDINGS: &[(&str, &str)] = &[
    ("tap_three", "Three-finger tap"),
    ("tap_four", "Four-finger tap"),
    ("click_three", "Three-finger click"),
    ("rotate_cw", "Rotate clockwise"),
    ("rotate_ccw", "Rotate counter-clockwise"),
    ("swipe_up_three", "Three-finger swipe up"),
    ("swipe_down_three", "Three-finger swipe down"),
    ("swipe_left_three", "Three-finger swipe left"),
    ("swipe_right_three", "Three-finger swipe right"),
    ("swipe_up_four", "Four-finger swipe up"),
    ("swipe_down_four", "Four-finger swipe down"),
    ("swipe_left_four", "Four-finger swipe left"),
    ("swipe_right_four", "Four-finger swipe right"),
];

pub fn index_of<T: PartialEq>(table: &[(&str, T)], v: &T) -> i32 {
    table.iter().position(|(_, x)| x == v).unwrap_or(0) as i32
}

pub fn value_at<T: Copy>(table: &[(&str, T)], i: i32, fallback: T) -> T {
    usize::try_from(i)
        .ok()
        .and_then(|i| table.get(i))
        .map(|(_, v)| *v)
        .unwrap_or(fallback)
}

/// Suffix of a choice the engine cannot do yet. A ComboBox cannot disable one entry, so the label
/// says it instead.
pub const LATER_SUFFIX: &str = " (later version)";

/// Subtitle of a row whose gesture the engine does not recognize yet.
pub const LATER_NOTE: &str =
    "Comes in a later version: MacPadify does not recognize this gesture yet";

/// [`labels`], with [`LATER_SUFFIX`] on the entries `ready` refuses.
fn marked_labels<T>(table: &[(&str, T)], ready: impl Fn(&T) -> bool) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(marked_label_texts(table, ready)))
}

fn marked_label_texts<T>(table: &[(&str, T)], ready: impl Fn(&T) -> bool) -> Vec<SharedString> {
    table
        .iter()
        .map(|(l, v)| {
            if ready(v) {
                SharedString::from(*l)
            } else {
                SharedString::from(format!("{l}{LATER_SUFFIX}"))
            }
        })
        .collect()
}

/// Whether the engine recognizes the gesture of binding `key` (a `Bindings` field name).
pub fn binding_ready(key: &str) -> bool {
    match key {
        "launchpad" | "show_desktop" => ENGINE_THUMB_PINCH_READY,
        "rotate_cw" | "rotate_ccw" => ENGINE_ROTATE_READY,
        "click_three" => ENGINE_CLICK_READY,
        _ => true,
    }
}

/// Drag lock behaves like the drag without it until it is built.
fn drag_style_ready(v: &DragStyle) -> bool {
    *v != DragStyle::DoubleTapLock || DRAG_LOCK_READY
}

/// Strict palm rejection behaves like normal until it is built.
fn palm_ready(v: &PalmRejection) -> bool {
    *v != PalmRejection::Strict || STRICT_PALM_READY
}

fn labels<T>(table: &[(&str, T)]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        table
            .iter()
            .map(|(l, _)| SharedString::from(*l))
            .collect::<Vec<_>>(),
    ))
}

// ───────────────────────────── actions ─────────────────────────────

/// The last picker entry stands for a key, mouse or launch action. The window cannot edit one yet
/// (ShortcutRecorder / app picker, TODO [P3]), so the entry says where it can be edited.
const CUSTOM_LABEL: &str = "Custom… (edit in settings.toml)";

/// Picker entries: "None", every SystemAction, then [`CUSTOM_LABEL`]. An action Windows has no
/// equivalent for is marked like every other choice that does nothing yet.
pub fn action_labels() -> Vec<String> {
    let mut v = vec!["None".to_string()];
    v.extend(SystemAction::ALL.iter().map(|a| system_action_label(*a)));
    v.push(CUSTOM_LABEL.into());
    v
}

pub fn system_action_label(a: SystemAction) -> String {
    let name = format!("{a:?}");
    let mut out = String::new();
    for (i, ch) in name.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    match a.chord() {
        Some(chord) => format!("{out} ({chord})"),
        None => format!("{out}{LATER_SUFFIX}"),
    }
}

pub fn action_index(a: &Action) -> i32 {
    match a {
        Action::None => 0,
        Action::System { name } => SystemAction::ALL
            .iter()
            .position(|x| x == name)
            .map_or(0, |i| i as i32 + 1),
        _ => SystemAction::ALL.len() as i32 + 1,
    }
}

/// `None` when "Custom…" was picked: the caller keeps the existing custom action.
pub fn action_from_index(i: i32) -> Option<Action> {
    match i {
        0 => Some(Action::None),
        i if i >= 1 && (i as usize) <= SystemAction::ALL.len() => {
            Some(Action::system(SystemAction::ALL[i as usize - 1]))
        }
        _ => None,
    }
}

pub fn binding_mut<'a>(b: &'a mut Bindings, key: &str) -> Option<&'a mut Action> {
    Some(match key {
        "look_up" => &mut b.look_up,
        "smart_zoom" => &mut b.smart_zoom,
        "rotate_cw" => &mut b.rotate_cw,
        "rotate_ccw" => &mut b.rotate_ccw,
        "swipe_pages_left" => &mut b.swipe_pages_left,
        "swipe_pages_right" => &mut b.swipe_pages_right,
        "desktops_left" => &mut b.desktops_left,
        "desktops_right" => &mut b.desktops_right,
        "notification_center" => &mut b.notification_center,
        "mission_control" => &mut b.mission_control,
        "app_expose" => &mut b.app_expose,
        "launchpad" => &mut b.launchpad,
        "show_desktop" => &mut b.show_desktop,
        "tap_three" => &mut b.tap_three,
        "tap_four" => &mut b.tap_four,
        "click_three" => &mut b.click_three,
        "swipe_up_three" => &mut b.swipe_up_three,
        "swipe_down_three" => &mut b.swipe_down_three,
        "swipe_left_three" => &mut b.swipe_left_three,
        "swipe_right_three" => &mut b.swipe_right_three,
        "swipe_up_four" => &mut b.swipe_up_four,
        "swipe_down_four" => &mut b.swipe_down_four,
        "swipe_left_four" => &mut b.swipe_left_four,
        "swipe_right_four" => &mut b.swipe_right_four,
        _ => return None,
    })
}

/// Subtitle of a binding row: why its action does not run, or nothing.
fn binding_note(key: &str, s: &Settings) -> &'static str {
    let look_up_taps = s.point_click.look_up == LookUp::ThreeFingerTap;
    match key {
        _ if !binding_ready(key) => LATER_NOTE,
        "look_up" if !s.bindings.look_up.is_effective() => {
            "Windows has no Look Up, so the gesture stays with Windows. Pick an action to use it"
        }
        "tap_three" if look_up_taps && s.bindings.look_up.is_effective() => {
            "Look up uses the three-finger tap, so this action does not run"
        }
        _ => "",
    }
}

fn binding_rows(s: &Settings, table: &[(&str, &str)]) -> ModelRc<BindingRow> {
    let mut b = s.bindings.clone();
    let rows: Vec<BindingRow> = table
        .iter()
        .map(|(key, title)| BindingRow {
            key: (*key).into(),
            title: (*title).into(),
            action: binding_mut(&mut b, key).map_or(0, |a| action_index(a)),
            note: binding_note(key, s).into(),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

// ───────────────────────────── warnings (i18n stub) ─────────────────────────────

/// English text for warning message ids. TODO [P6]: Fluent files in i18n/.
pub fn warning_text(message_id: &str) -> &'static str {
    match message_id {
        "warn-moved-to-four-fingers-drag" => {
            "Set to four fingers because Three finger drag uses three."
        }
        "warn-pages-two-fingers-drag" => "Set to two fingers because Three finger drag uses three.",
        "warn-pages-conflict-desktops" => "Three-finger horizontal swipes switch desktops.",
        "warn-binding-shadowed" => {
            "Another gesture uses this finger count and direction, so this action never runs."
        }
        "warn-zoom-macpadify-pinch" => {
            "Windows pinch zoom is off because the MacPadify scroll engine owns pinch."
        }
        "warn-windows-pending" => {
            "Windows' touchpad settings are not all changed yet. MacPadify keeps trying."
        }
        "warn-windows-signout" => {
            "Sign out of Windows and in again if a gesture still does what Windows set: some touchpad changes only take effect then."
        }
        "warn-autostart-pending" => {
            "The entry that starts MacPadify at sign-in could not be fully changed. MacPadify keeps trying; an entry made with administrator rights can only be removed with them."
        }
        "warn-hotkey-invalid" => {
            "Not used: a shortcut needs exactly one key besides Ctrl, Alt, Shift and Win."
        }
        "warn-hotkey-taken" => {
            "Another program already uses this shortcut. The previous one still works."
        }
        "warn-hotkey-failed" => "Windows did not accept this shortcut yet. MacPadify keeps trying.",
        "warn-admin-not-running" => {
            "Not in effect: MacPadify runs without administrator rights. Switch this off and on again."
        }
        "warn-autostart-conflict" => {
            "Something else starts at sign-in under MacPadify's name, so MacPadify left it alone."
        }
        "warn-admin-still-running" => {
            "MacPadify still runs with administrator rights. To drop them, quit it from the tray and start it again."
        }
        "warn-settings-damaged" => {
            "The settings file is damaged and could not be backed up, so MacPadify is off and changes nothing in Windows. The file is unchanged. Delete old settings.toml.bad files in the data folder, then try again."
        }
        "warn-settings-moved" => {
            "The settings file was damaged and is kept as settings.toml.bad, but a new one can't be written. MacPadify is off and changes nothing in Windows."
        }
        "warn-settings-reset" => "Settings file was unreadable and has been reset.",
        "warn-settings-unreadable" => {
            "The settings file can't be read, so MacPadify is off and changes nothing in Windows."
        }
        "warn-settings-newer" => {
            "The settings were saved by a newer MacPadify, so this one is off and changes nothing in Windows. The file is unchanged."
        }
        "warn-settings-unwritable" => {
            "Settings can't be saved in the data folder. Changes last until MacPadify quits."
        }
        _ => "",
    }
}

/// English template for an agent error id, as in `i18n/en-US.ftl`. `{ $detail }` stands for the
/// error's detail. `None` for an id this window does not know.
///
/// Some details are developer text (a panic message, a roadmap tag); their templates leave the
/// detail out, and it still reaches the log.
pub fn error_template(message_id: &str) -> Option<&'static str> {
    Some(match message_id {
        "err-settings-save" => "Couldn't save settings: { $detail }",
        "err-windows-originals" => {
            "The saved Windows touchpad originals need attention: { $detail }"
        }
        "err-engine-recovered" => {
            "The gesture engine hit a problem and restarted. Gestures in progress were cancelled."
        }
        "err-protocol-mismatch" => {
            "The settings window and MacPadify are different versions. Restart MacPadify."
        }
        "err-elevation" => "Couldn't restart MacPadify as administrator: { $detail }",
        "err-not-implemented" => "This isn't available in this version of MacPadify yet.",
        "err-recording" => "Couldn't record: { $detail }",
        "err-open-folder" => "Couldn't open the folder: { $detail }",
        "err-settings-unresponsive" => "The settings window stopped responding and was closed.",
        "err-settings-open" => "A settings window is already open.",
        _ => return None,
    })
}

/// Status-line text for an agent error: its template with the detail filled in. An unknown id
/// still gives a sentence, with the detail when there is one, never the raw id alone.
pub fn error_text(message_id: &str, detail: &str) -> String {
    match error_template(message_id) {
        Some(t) => t.replace("{ $detail }", detail),
        None if detail.is_empty() => format!("MacPadify reported a problem ({message_id})."),
        None => format!("MacPadify reported a problem: {detail}"),
    }
}

// ───────────────────────────── Settings ⇄ Bridge ─────────────────────────────

pub fn install_options(b: &Bridge<'_>) {
    b.set_look_up_options(marked_labels(LOOK_UP, |v| {
        *v != LookUp::ForceClick || ENGINE_CLICK_READY
    }));
    b.set_secondary_click_options(marked_labels(SECONDARY_CLICK, |v| {
        *v != SecondaryClick::BottomLeft || ENGINE_CLICK_READY
    }));
    b.set_pinch_ready(ENGINE_PINCH_READY);
    b.set_rotate_ready(ENGINE_ROTATE_READY);
    b.set_thumb_pinch_ready(ENGINE_THUMB_PINCH_READY);
    b.set_engine_options(labels(ENGINE));
    b.set_pointer_engine_ready(mp_config::system_plan::ENGINE_POINTER_READY);
    b.set_scroll_engine_ready(mp_config::system_plan::ENGINE_SCROLL_READY);
    b.set_pressure_options(labels(PRESSURE));
    b.set_momentum_options(labels(MOMENTUM));
    b.set_page_swipe_options(labels(PAGE_SWIPE));
    b.set_finger_options(labels(FINGERS));
    b.set_drag_style_options(marked_labels(DRAG_STYLE, drag_style_ready));
    b.set_drag_button_options(labels(DRAG_BUTTON));
    b.set_palm_options(marked_labels(PALM, palm_ready));
    b.set_log_level_options(labels(LOG_LEVEL));
    let actions: Vec<SharedString> = action_labels().into_iter().map(Into::into).collect();
    b.set_action_options(ModelRc::new(VecModel::from(actions)));
}

pub fn write(b: &Bridge<'_>, s: &Settings) {
    let g = &s.general;
    b.set_enabled(g.enabled);
    b.set_launch_at_login(g.launch_at_login);
    b.set_work_with_admin_apps(g.work_with_admin_apps);
    b.set_show_tray_icon(g.show_tray_icon);
    b.set_language(g.language.as_str().into());
    b.set_manage_windows_gestures(g.manage_windows_gestures);
    b.set_restore_windows_gestures_on_exit(g.restore_windows_gestures_on_exit);
    b.set_pause_hotkey(
        g.pause_hotkey
            .as_ref()
            .map(|c| c.0.as_str())
            .unwrap_or("")
            .into(),
    );
    b.set_log_level(index_of(LOG_LEVEL, &g.log_level));

    let p = &s.point_click;
    b.set_tracking_speed(p.tracking_speed);
    b.set_pointer_engine(index_of(ENGINE, &p.pointer_engine));
    b.set_acceleration(p.acceleration);
    b.set_click_pressure(index_of(PRESSURE, &p.click_pressure));
    b.set_force_click_haptics(p.force_click_haptics);
    b.set_haptic_intensity(p.haptic_intensity);
    b.set_look_up(index_of(LOOK_UP, &p.look_up));
    b.set_secondary_click(index_of(SECONDARY_CLICK, &p.secondary_click));
    b.set_tap_to_click(p.tap_to_click);
    b.set_ignore_when_mouse_present(p.ignore_when_mouse_present);

    let z = &s.scroll_zoom;
    b.set_natural_scrolling(z.natural_scrolling);
    b.set_scroll_engine(index_of(ENGINE, &z.scroll_engine));
    b.set_scroll_speed(z.scroll_speed);
    b.set_momentum(index_of(MOMENTUM, &z.momentum));
    b.set_zoom_in_out(z.zoom_in_out);
    b.set_smart_zoom(z.smart_zoom);
    b.set_rotate(z.rotate);

    let ge = &s.gestures;
    b.set_swipe_between_pages(index_of(PAGE_SWIPE, &ge.swipe_between_pages));
    b.set_swipe_between_desktops(index_of(FINGERS, &ge.swipe_between_desktops));
    b.set_notification_center(ge.notification_center);
    b.set_mission_control(index_of(FINGERS, &ge.mission_control));
    b.set_app_expose(index_of(FINGERS, &ge.app_expose));
    b.set_launchpad(ge.launchpad);
    b.set_show_desktop(ge.show_desktop);
    b.set_bindings(binding_rows(s, MAIN_BINDINGS));
    b.set_extra_bindings(binding_rows(s, EXTRA_BINDINGS));

    let d = &s.dragging;
    b.set_drag_style(index_of(DRAG_STYLE, &d.style));
    b.set_drag_button(index_of(DRAG_BUTTON, &d.button));
    b.set_release_delay_ms(d.release_delay_ms as i32);
    b.set_drag_cursor_speed(d.cursor_speed);
    b.set_drag_cursor_acceleration(d.cursor_acceleration);
    b.set_drag_start_distance_mm(d.start_distance_mm);
    b.set_drag_continue_with_two(d.continue_with_two_fingers);
    b.set_drag_continue_with_one(d.continue_with_one_finger);
    b.set_drag_move_cursor_only(d.move_cursor_only);
    b.set_drag_max_jump_mm(d.max_jump_mm);
    b.set_drag_smoothing_frames(d.smoothing_frames.into());

    let a = &s.advanced;
    b.set_tap_max_duration_ms(a.tap_max_duration_ms as i32);
    b.set_tap_max_travel_mm(a.tap_max_travel_mm);
    b.set_double_tap_window_ms(a.double_tap_window_ms as i32);
    b.set_finger_settle_ms(a.finger_settle_ms as i32);
    b.set_swipe_min_distance_mm(a.swipe_min_distance_mm);
    b.set_swipe_direction_ratio(a.swipe_direction_ratio);
    b.set_edge_zone_mm(a.edge_zone_mm);
    b.set_pinch_min_scale(a.pinch_min_scale);
    b.set_rotate_min_deg(a.rotate_min_deg);
    b.set_palm_rejection(index_of(PALM, &a.palm_rejection));
    b.set_thumb_zone_mm(a.thumb_zone_mm);
    b.set_gesture_cooldown_ms(a.gesture_cooldown_ms as i32);
}

/// Read every edited property on top of `base` (keeps fields the UI does not show:
/// devices, app rules, custom actions; the administrator mode, which is not an edit).
pub fn read(b: &Bridge<'_>, base: &Settings) -> Settings {
    let mut s = base.clone();
    let u = |v: i32| v.max(0) as u32;

    let g = &mut s.general;
    g.enabled = b.get_enabled();
    g.launch_at_login = b.get_launch_at_login();
    g.show_tray_icon = b.get_show_tray_icon();
    g.language = b.get_language().to_string();
    g.manage_windows_gestures = b.get_manage_windows_gestures();
    g.restore_windows_gestures_on_exit = b.get_restore_windows_gestures_on_exit();
    let hotkey = b.get_pause_hotkey().trim().to_string();
    g.pause_hotkey = (!hotkey.is_empty()).then_some(KeyChord(hotkey));
    g.log_level = value_at(LOG_LEVEL, b.get_log_level(), g.log_level);

    let p = &mut s.point_click;
    p.tracking_speed = b.get_tracking_speed();
    p.pointer_engine = value_at(ENGINE, b.get_pointer_engine(), p.pointer_engine);
    p.acceleration = b.get_acceleration();
    p.click_pressure = value_at(PRESSURE, b.get_click_pressure(), p.click_pressure);
    p.force_click_haptics = b.get_force_click_haptics();
    p.haptic_intensity = b.get_haptic_intensity();
    p.look_up = value_at(LOOK_UP, b.get_look_up(), p.look_up);
    p.secondary_click = value_at(SECONDARY_CLICK, b.get_secondary_click(), p.secondary_click);
    p.tap_to_click = b.get_tap_to_click();
    p.ignore_when_mouse_present = b.get_ignore_when_mouse_present();

    let z = &mut s.scroll_zoom;
    z.natural_scrolling = b.get_natural_scrolling();
    z.scroll_engine = value_at(ENGINE, b.get_scroll_engine(), z.scroll_engine);
    z.scroll_speed = b.get_scroll_speed();
    z.momentum = value_at(MOMENTUM, b.get_momentum(), z.momentum);
    z.zoom_in_out = b.get_zoom_in_out();
    z.smart_zoom = b.get_smart_zoom();
    z.rotate = b.get_rotate();

    let ge = &mut s.gestures;
    ge.swipe_between_pages = value_at(
        PAGE_SWIPE,
        b.get_swipe_between_pages(),
        ge.swipe_between_pages,
    );
    ge.swipe_between_desktops = value_at(
        FINGERS,
        b.get_swipe_between_desktops(),
        ge.swipe_between_desktops,
    );
    ge.notification_center = b.get_notification_center();
    ge.mission_control = value_at(FINGERS, b.get_mission_control(), ge.mission_control);
    ge.app_expose = value_at(FINGERS, b.get_app_expose(), ge.app_expose);
    ge.launchpad = b.get_launchpad();
    ge.show_desktop = b.get_show_desktop();

    let d = &mut s.dragging;
    d.style = value_at(DRAG_STYLE, b.get_drag_style(), d.style);
    d.button = value_at(DRAG_BUTTON, b.get_drag_button(), d.button);
    d.release_delay_ms = u(b.get_release_delay_ms());
    d.cursor_speed = b.get_drag_cursor_speed();
    d.cursor_acceleration = b.get_drag_cursor_acceleration();
    d.start_distance_mm = b.get_drag_start_distance_mm();
    d.continue_with_two_fingers = b.get_drag_continue_with_two();
    d.continue_with_one_finger = b.get_drag_continue_with_one();
    d.move_cursor_only = b.get_drag_move_cursor_only();
    d.max_jump_mm = b.get_drag_max_jump_mm();
    d.smoothing_frames = b.get_drag_smoothing_frames().clamp(1, 10) as u8;

    let a = &mut s.advanced;
    a.tap_max_duration_ms = u(b.get_tap_max_duration_ms());
    a.tap_max_travel_mm = b.get_tap_max_travel_mm();
    a.double_tap_window_ms = u(b.get_double_tap_window_ms());
    a.finger_settle_ms = u(b.get_finger_settle_ms());
    a.swipe_min_distance_mm = b.get_swipe_min_distance_mm();
    a.swipe_direction_ratio = b.get_swipe_direction_ratio();
    a.edge_zone_mm = b.get_edge_zone_mm();
    a.pinch_min_scale = b.get_pinch_min_scale();
    a.rotate_min_deg = b.get_rotate_min_deg();
    a.palm_rejection = value_at(PALM, b.get_palm_rejection(), a.palm_rejection);
    a.thumb_zone_mm = b.get_thumb_zone_mm();
    a.gesture_cooldown_ms = u(b.get_gesture_cooldown_ms());
    s
}

// ───────────────────────────── one touchpad ─────────────────────────────

/// What the DEVICES rows show for one touchpad: its overrides, with the global drag speed and
/// acceleration filled in where it has none, so a slider turned on starts at the global value.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceView {
    pub name: String,
    pub enabled: bool,
    pub three_finger_drag: bool,
    pub custom_drag_speed: bool,
    pub drag_speed: f32,
    pub custom_drag_acceleration: bool,
    pub drag_acceleration: f32,
}

impl DeviceView {
    pub fn of(o: Option<&DeviceOverrides>, global: &Dragging) -> DeviceView {
        let d = DeviceOverrides::default();
        let o = o.unwrap_or(&d);
        DeviceView {
            name: o.name.clone().unwrap_or_default(),
            enabled: o.enabled,
            three_finger_drag: o.three_finger_drag,
            custom_drag_speed: o.dragging_cursor_speed.is_some(),
            drag_speed: o.dragging_cursor_speed.unwrap_or(global.cursor_speed),
            custom_drag_acceleration: o.dragging_cursor_acceleration.is_some(),
            drag_acceleration: o
                .dragging_cursor_acceleration
                .unwrap_or(global.cursor_acceleration),
        }
    }

    /// The overrides this view stands for, `base` keeping what the rows do not show (the
    /// tracking speed). `None` when nothing differs from the defaults: no entry is stored then.
    pub fn overrides(&self, base: Option<&DeviceOverrides>) -> Option<DeviceOverrides> {
        let name = self.name.trim();
        let o = DeviceOverrides {
            name: (!name.is_empty()).then(|| name.to_owned()),
            enabled: self.enabled,
            three_finger_drag: self.three_finger_drag,
            dragging_cursor_speed: self.custom_drag_speed.then_some(self.drag_speed),
            dragging_cursor_acceleration: self
                .custom_drag_acceleration
                .then_some(self.drag_acceleration),
            ..base.cloned().unwrap_or_default()
        };
        (o != DeviceOverrides::default()).then_some(o)
    }
}

pub fn write_device(b: &Bridge<'_>, v: &DeviceView) {
    b.set_device_name(v.name.as_str().into());
    b.set_device_enabled(v.enabled);
    b.set_device_three_finger_drag(v.three_finger_drag);
    b.set_device_custom_drag_speed(v.custom_drag_speed);
    b.set_device_drag_speed(v.drag_speed);
    b.set_device_custom_drag_acceleration(v.custom_drag_acceleration);
    b.set_device_drag_acceleration(v.drag_acceleration);
}

pub fn read_device(b: &Bridge<'_>) -> DeviceView {
    DeviceView {
        name: b.get_device_name().to_string(),
        enabled: b.get_device_enabled(),
        three_finger_drag: b.get_device_three_finger_drag(),
        custom_drag_speed: b.get_device_custom_drag_speed(),
        drag_speed: b.get_device_drag_speed(),
        custom_drag_acceleration: b.get_device_custom_drag_acceleration(),
        drag_acceleration: b.get_device_drag_acceleration(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gestures_the_engine_cannot_recognize_are_marked() {
        assert_eq!(binding_ready("launchpad"), ENGINE_THUMB_PINCH_READY);
        assert_eq!(binding_ready("show_desktop"), ENGINE_THUMB_PINCH_READY);
        assert_eq!(binding_ready("rotate_cw"), ENGINE_ROTATE_READY);
        assert_eq!(binding_ready("click_three"), ENGINE_CLICK_READY);
        assert!(binding_ready("mission_control"));
        for (key, _) in MAIN_BINDINGS.iter().chain(EXTRA_BINDINGS) {
            let mut b = Bindings::default();
            assert!(binding_mut(&mut b, key).is_some(), "{key} is a binding");
        }

        let look_up = marked_label_texts(LOOK_UP, |v| *v != LookUp::ForceClick);
        assert_eq!(look_up[0], "Off");
        assert!(look_up[2].ends_with(LATER_SUFFIX));
        assert_eq!(look_up.len(), LOOK_UP.len());
    }

    /// MP-30: a choice that behaves like another one says so, and keeps its place in the list.
    #[test]
    fn choices_without_an_effect_of_their_own_are_marked() {
        let marked = |labels: Vec<SharedString>| -> Vec<usize> {
            let later = |l: &SharedString| l.ends_with(LATER_SUFFIX);
            (0..labels.len()).filter(|i| later(&labels[*i])).collect()
        };
        let drag = marked_label_texts(DRAG_STYLE, drag_style_ready);
        assert_eq!(
            marked(drag),
            [index_of(DRAG_STYLE, &DragStyle::DoubleTapLock) as usize]
        );
        let palm = marked_label_texts(PALM, palm_ready);
        assert_eq!(
            marked(palm),
            [index_of(PALM, &PalmRejection::Strict) as usize]
        );
        let actions = action_labels().into_iter().map(Into::into).collect();
        let look_up = action_index(&Action::system(SystemAction::LookUp)) as usize;
        assert_eq!(marked(actions), [look_up]);
        for a in SystemAction::ALL {
            assert_eq!(
                system_action_label(*a).ends_with(LATER_SUFFIX),
                !a.is_available()
            );
        }
    }

    #[test]
    fn binding_notes_explain_who_owns_the_three_finger_tap() {
        let mut s = Settings::default();
        assert!(binding_note("look_up", &s).contains("stays with Windows"));
        assert_eq!(binding_note("tap_three", &s), "");
        s.bindings.look_up = Action::system(SystemAction::Search);
        assert_eq!(binding_note("look_up", &s), "");
        assert!(binding_note("tap_three", &s).contains("does not run"));
        assert_eq!(binding_note("launchpad", &s), LATER_NOTE);
    }

    #[test]
    fn a_touchpad_without_overrides_shows_the_global_drag_and_stores_nothing() {
        let global = Dragging {
            cursor_speed: 0.3,
            cursor_acceleration: 0.7,
            ..Dragging::default()
        };
        let v = DeviceView::of(None, &global);
        assert!(v.enabled && v.three_finger_drag);
        assert!(!v.custom_drag_speed && !v.custom_drag_acceleration);
        assert_eq!((v.drag_speed, v.drag_acceleration), (0.3, 0.7));
        assert_eq!(v.overrides(None), None, "untouched: no entry");
    }

    #[test]
    fn touchpad_rows_round_trip_and_keep_what_they_do_not_show() {
        let base = DeviceOverrides {
            name: Some("Desk pad".into()),
            enabled: false,
            tracking_speed: Some(0.2),
            dragging_cursor_speed: Some(0.9),
            dragging_cursor_acceleration: None,
            three_finger_drag: false,
        };
        let v = DeviceView::of(Some(&base), &Dragging::default());
        assert_eq!(v.overrides(Some(&base)), Some(base.clone()));

        let mut cleared = v.clone();
        cleared.name = "  ".into();
        cleared.custom_drag_speed = false;
        let o = cleared.overrides(Some(&base)).expect("still differs");
        assert_eq!(o.name, None, "blank name: the device name");
        assert_eq!(o.dragging_cursor_speed, None, "the global speed again");
        assert_eq!(o.tracking_speed, Some(0.2), "not shown, so kept");
    }

    /// `key = value` pairs of the Fluent file, comments and blank lines skipped.
    fn ftl_entries() -> Vec<(String, String)> {
        include_str!("../i18n/en-US.ftl")
            .lines()
            .filter(|l| !l.trim_start().starts_with('#') && l.contains(" = "))
            .map(|l| {
                let (k, v) = l.split_once(" = ").expect("key = value");
                (k.trim().to_owned(), v.trim().to_owned())
            })
            .collect()
    }

    #[test]
    fn warning_and_error_texts_match_the_fluent_file() {
        let entries = ftl_entries();
        let mut checked = 0;
        for (k, v) in &entries {
            if k.starts_with("warn-") {
                assert_eq!(warning_text(k), v, "{k}");
                checked += 1;
            } else if k.starts_with("err-") {
                assert_eq!(error_template(k), Some(v.as_str()), "{k}");
                checked += 1;
            }
        }
        assert!(checked >= 10, "the Fluent file was read");
    }

    #[test]
    fn every_error_the_agent_sends_has_text() {
        for id in [
            "err-settings-save",
            "err-windows-originals",
            "err-engine-recovered",
            "err-protocol-mismatch",
            "err-elevation",
            "err-not-implemented",
            mp_ipc::protocol::ERR_SETTINGS_UNRESPONSIVE,
            crate::SETTINGS_OPEN_ERROR,
        ] {
            assert!(error_template(id).is_some(), "{id} has no text");
            assert!(
                ftl_entries().iter().any(|(k, _)| k == id),
                "{id} is missing from en-US.ftl"
            );
        }
    }

    #[test]
    fn error_text_fills_in_the_detail_or_leaves_out_developer_text() {
        assert_eq!(
            error_text("err-settings-save", "disk full"),
            "Couldn't save settings: disk full"
        );
        let recovered = error_text("err-engine-recovered", "index out of bounds");
        assert!(!recovered.contains("index out of bounds"));
        assert!(!error_text("err-not-implemented", "[P2] recording").contains("[P2]"));
    }

    #[test]
    fn unknown_error_is_a_sentence_not_a_raw_id() {
        assert_eq!(
            error_text("err-new", "something broke"),
            "MacPadify reported a problem: something broke"
        );
        assert_eq!(
            error_text("err-new", ""),
            "MacPadify reported a problem (err-new)."
        );
    }

    #[test]
    fn every_binding_key_resolves() {
        let mut b = Bindings::default();
        for (key, _) in MAIN_BINDINGS.iter().chain(EXTRA_BINDINGS) {
            assert!(binding_mut(&mut b, key).is_some(), "{key}");
        }
        assert_eq!(
            MAIN_BINDINGS.len() + EXTRA_BINDINGS.len(),
            24,
            "one row per Bindings field"
        );
    }

    #[test]
    fn shadowed_binding_warning_has_text() {
        // mp-config emits this id for a binding that a gesture setting hides; without an arm the
        // settings window shows an empty note.
        assert_eq!(
            warning_text("warn-binding-shadowed"),
            "Another gesture uses this finger count and direction, so this action never runs."
        );
    }

    #[test]
    fn action_index_roundtrip() {
        for &a in SystemAction::ALL {
            let action = Action::system(a);
            assert_eq!(action_from_index(action_index(&action)), Some(action));
        }
        assert_eq!(action_from_index(0), Some(Action::None));
        let custom = Action::Keys {
            chord: KeyChord::new("Ctrl+K"),
        };
        assert_eq!(action_from_index(action_index(&custom)), None);
        assert_eq!(action_labels().len(), SystemAction::ALL.len() + 2);
    }

    #[test]
    fn option_tables_cover_defaults() {
        let s = Settings::default();
        assert_eq!(
            value_at(
                DRAG_STYLE,
                index_of(DRAG_STYLE, &s.dragging.style),
                DragStyle::Off
            ),
            s.dragging.style
        );
        assert_eq!(
            value_at(FINGERS, 99, FingerChoice::Four),
            FingerChoice::Four
        );
    }
}
