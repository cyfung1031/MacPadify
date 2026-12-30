//! View-model: Settings ⇄ `Bridge` properties. Option tables here are the single source of
//! truth for dropdown order (the markup only shows the labels Rust gives it).

use mp_config::*;
use mp_i18n::{t, tf, Lang};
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
    ("Mac-style", Engine::Macpadify),
];
/// MacPadify's pinch is no closer to a Mac than Windows', so it does not say so.
pub const PINCH_ENGINE: &[(&str, Engine)] = &[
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
/// `None` stands for any other choice of groups. Picking it changes nothing.
pub const PRESET: &[(&str, Option<Preset>)] = &[
    ("Three-finger drag only", Some(Preset::DragOnly)),
    ("Essentials", Some(Preset::Essentials)),
    ("Full Mac-style trackpad", Some(Preset::Full)),
    ("Custom", None),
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

/// The picker entries of a table, in the language of the window.
fn labels<T>(table: &[(&'static str, T)]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        table
            .iter()
            .map(|(l, _)| SharedString::from(t(l)))
            .collect::<Vec<_>>(),
    ))
}

// ───────────────────────────── actions ─────────────────────────────

/// The last picker entry stands for a key, mouse or launch action and opens the editor.
const CUSTOM_LABEL: &str = "Custom…";

/// First entry of a picker for one app: the action used everywhere else.
const INHERIT_LABEL: &str = "Same as everywhere";

/// Picker entries: "None", every SystemAction, then [`CUSTOM_LABEL`].
pub fn action_labels() -> Vec<String> {
    let shell = mp_platform::shell();
    let mut v = vec![t("None").to_string()];
    v.extend(
        SystemAction::ALL
            .iter()
            .map(|a| system_action_label(*a, shell)),
    );
    v.push(t(CUSTOM_LABEL).into());
    v
}

/// The action's name and the shortcut it has in `shell`.
pub fn system_action_label(a: SystemAction, shell: Shell) -> String {
    let name = system_action_name(a);
    let name = mp_i18n::language().translate(&name).unwrap_or(&name);
    match a.chord_in(shell) {
        Some(chord) => format!("{name} ({chord})"),
        None => name.to_owned(),
    }
}

/// The English name: `TaskView` → "Task View".
fn system_action_name(a: SystemAction) -> String {
    let name = format!("{a:?}");
    let mut out = String::new();
    for (i, ch) in name.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    out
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

/// Subtitle of a binding row: why its action does not run, or what a custom one does.
fn binding_note(key: &str, s: &Settings) -> String {
    let look_up_taps = s.point_click.look_up == LookUp::ThreeFingerTap;
    let action = binding_mut(&mut s.bindings.clone(), key).cloned();
    match (key, action) {
        ("tap_three", _) if look_up_taps && s.bindings.look_up.is_effective() => {
            t("Look up uses the three-finger tap, so this action does not run").into()
        }
        (_, Some(a)) => action_note(&a),
        _ => String::new(),
    }
}

/// What an action does that its picker entry does not say.
fn action_note(a: &Action) -> String {
    match a {
        Action::System {
            name: SystemAction::LookUp,
        } => t("Searches the web for the word under the pointer, in your browser").into(),
        Action::None | Action::System { .. } => String::new(),
        Action::Keys { chord } => tf("Sends {}", &[&chord.0]),
        Action::Mouse { button, kind } => {
            let name = t(MOUSE[index_of(MOUSE, button) as usize].0).to_lowercase();
            match kind {
                MouseClickKind::Click => tf("Clicks the {} button", &[&name]),
                MouseClickKind::DoubleClick => tf("Double-clicks the {} button", &[&name]),
            }
        }
        Action::Launch { path, args } if args.is_empty() => tf("Opens {}", &[path]),
        Action::Launch { path, args } => tf("Opens {}", &[&format!("{path} {}", join_args(args))]),
    }
}

fn is_custom(a: &Action) -> bool {
    !matches!(a, Action::None | Action::System { .. })
}

fn binding_rows(s: &Settings, table: &[(&'static str, &'static str)]) -> ModelRc<BindingRow> {
    let mut b = s.bindings.clone();
    let rows: Vec<BindingRow> = table
        .iter()
        .filter(|(key, _)| group_is_on(key, s))
        .map(|(key, title)| {
            let action = binding_mut(&mut b, key).cloned().unwrap_or_default();
            BindingRow {
                key: (*key).into(),
                title: t(title).into(),
                action: action_index(&action),
                custom: is_custom(&action),
                note: binding_note(key, s).into(),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

// ───────────────────────────── custom actions ─────────────────────────────

/// Kinds of custom action, in the order the editor lists them.
pub const ACTION_KIND: &[(&str, ActionKind)] = &[
    ("Keyboard shortcut", ActionKind::Keys),
    ("Mouse click", ActionKind::Mouse),
    ("Open a program, file or link", ActionKind::Launch),
];
pub const MOUSE: &[(&str, MouseButton)] = &[
    ("Primary", MouseButton::Left),
    ("Secondary", MouseButton::Right),
    ("Middle", MouseButton::Middle),
    ("Back", MouseButton::X1),
    ("Forward", MouseButton::X2),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Keys,
    Mouse,
    Launch,
}

/// What the action editor holds, one field per control, so switching the kind loses nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct EditorView {
    pub kind: ActionKind,
    pub chord: String,
    pub button: MouseButton,
    pub double: bool,
    pub path: String,
    pub args: String,
}

impl EditorView {
    /// The editor for `a`; an empty shortcut for an action that is not custom.
    pub fn of(a: &Action) -> EditorView {
        let mut v = EditorView {
            kind: ActionKind::Keys,
            chord: String::new(),
            button: MouseButton::Middle,
            double: false,
            path: String::new(),
            args: String::new(),
        };
        match a {
            Action::None | Action::System { .. } => {}
            Action::Keys { chord } => v.chord = chord.0.clone(),
            Action::Mouse { button, kind } => {
                v.kind = ActionKind::Mouse;
                v.button = *button;
                v.double = *kind == MouseClickKind::DoubleClick;
            }
            Action::Launch { path, args } => {
                v.kind = ActionKind::Launch;
                v.path = path.clone();
                v.args = join_args(args);
            }
        }
        v
    }

    /// The action this describes, or what is missing.
    pub fn action(&self) -> Result<Action, String> {
        match self.kind {
            ActionKind::Keys => {
                let chord = KeyChord::new(self.chord.trim());
                if chord.0.is_empty() {
                    return Err(t("Record a shortcut or type one, such as Ctrl+Shift+K").into());
                }
                chord.parse().map_err(|e| chord_error_text(&e))?;
                Ok(Action::Keys { chord })
            }
            ActionKind::Mouse => Ok(Action::Mouse {
                button: self.button,
                kind: if self.double {
                    MouseClickKind::DoubleClick
                } else {
                    MouseClickKind::Click
                },
            }),
            ActionKind::Launch => {
                // Explorer's "Copy as path" puts quotation marks around it.
                let path = self.path.trim().trim_matches('"').trim();
                if path.is_empty() {
                    return Err(t("Type the path of a program or file, or a web address").into());
                }
                Ok(Action::Launch {
                    path: path.into(),
                    args: split_args(&self.args),
                })
            }
        }
    }
}

/// Why a typed shortcut is none.
fn chord_error_text(e: &mp_config::chord::ChordError) -> String {
    use mp_config::chord::ChordError as E;
    match e {
        E::Empty => t("Record a shortcut or type one, such as Ctrl+Shift+K").into(),
        E::EmptyKey => t("A key is missing. The + key is written Plus").into(),
        E::UnknownKey(key) => tf("There is no key named {}", &[key]),
        E::TooManyKeys => t("Too many keys for one shortcut").into(),
    }
}

pub fn write_editor(b: &Bridge<'_>, v: &EditorView) {
    b.set_editor_kind(index_of(ACTION_KIND, &v.kind));
    b.set_editor_chord(v.chord.as_str().into());
    b.set_editor_button(index_of(MOUSE, &v.button));
    b.set_editor_double(v.double);
    b.set_editor_path(v.path.as_str().into());
    b.set_editor_args(v.args.as_str().into());
}

pub fn read_editor(b: &Bridge<'_>) -> EditorView {
    EditorView {
        kind: value_at(ACTION_KIND, b.get_editor_kind(), ActionKind::Keys),
        chord: b.get_editor_chord().into(),
        button: value_at(MOUSE, b.get_editor_button(), MouseButton::Middle),
        double: b.get_editor_double(),
        path: b.get_editor_path().into(),
        args: b.get_editor_args().into(),
    }
}

/// Splits arguments at spaces, except inside quotation marks. `""` is an empty argument.
fn split_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut arg: Option<String> = None;
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                arg.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => args.extend(arg.take()),
            c => arg.get_or_insert_default().push(c),
        }
    }
    args.extend(arg);
    args
}

/// The text [`split_args`] splits into `args`. (An argument that itself contains a quotation mark,
/// possible only in a file edited by hand, loses it when it is edited here.)
fn join_args(args: &[String]) -> String {
    let quoted = |a: &String| {
        if a.is_empty() || a.contains(char::is_whitespace) {
            format!("\"{a}\"")
        } else {
            a.clone()
        }
    };
    args.iter().map(quoted).collect::<Vec<_>>().join(" ")
}

/// Modifiers held with a recorded key.
#[derive(Debug, Clone, Copy, Default)]
pub struct Held {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

/// The chord for a key press in the shortcut recorder. `None` while only modifiers are down, and
/// for a key a shortcut cannot name: a character typed with Shift, for example, which another
/// keyboard layout has elsewhere.
pub fn recorded_chord(text: &str, held: Held) -> Option<String> {
    use slint::platform::Key;
    let named = [
        (Key::Tab, "Tab"),
        (Key::Backtab, "Tab"),
        (Key::Return, "Enter"),
        (Key::Escape, "Esc"),
        (Key::Space, "Space"),
        (Key::Backspace, "Backspace"),
        (Key::Delete, "Delete"),
        (Key::Insert, "Insert"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
        (Key::LeftArrow, "Left"),
        (Key::UpArrow, "Up"),
        (Key::RightArrow, "Right"),
        (Key::DownArrow, "Down"),
        (Key::Menu, "Menu"),
    ];
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let f1 = u32::from(char::from(Key::F1));
    let key = if let Some((_, name)) = named.iter().find(|(k, _)| char::from(*k) == c) {
        (*name).to_owned()
    } else if let Some(n) = u32::from(c).checked_sub(f1).filter(|n| *n < 24) {
        format!("F{}", n + 1)
    } else {
        c.to_string()
    };
    let mut chord = String::new();
    for (on, name) in [
        (held.ctrl, "Ctrl+"),
        (held.alt, "Alt+"),
        (held.shift, "Shift+"),
        (held.win, "Win+"),
    ] {
        if on {
            chord.push_str(name);
        }
    }
    chord.push_str(&key);
    // The canonical spelling, and only what can be sent.
    let strokes = KeyChord(chord).parse().ok()?;
    let keys: Vec<_> = strokes.iter().filter(|s| s.down).map(|s| s.vk).collect();
    mp_config::chord::hotkey(&strokes)?;
    mp_config::chord::format_chord(&keys)
}

// ───────────────────────────── app rules ─────────────────────────────

/// The program name an app rule needs, from what the user typed: a path loses its folders, and a
/// bare name gets `.exe`. `None` when it cannot be a file name.
pub fn process_name(text: &str) -> Option<String> {
    let text = text.trim().trim_matches('"');
    let name = text.rsplit(['\\', '/']).next()?.trim();
    if name.is_empty() || name.contains(['<', '>', ':', '"', '|', '?', '*']) {
        return None;
    }
    let has_exe = name.to_ascii_lowercase().ends_with(".exe");
    Some(if has_exe {
        name.to_owned()
    } else {
        format!("{name}.exe")
    })
}

/// Entries of a picker for one app.
fn app_action_labels() -> Vec<String> {
    let mut v = vec![t(INHERIT_LABEL).to_owned()];
    v.extend(action_labels());
    v
}

/// What an app's picker entry `i` stands for: the action used everywhere, an action of its own,
/// or the editor.
#[derive(Debug, PartialEq)]
pub enum AppPick {
    Inherit,
    Own(Action),
    Custom,
}

impl AppPick {
    pub fn from_index(i: i32) -> AppPick {
        match i {
            i if i <= 0 => AppPick::Inherit,
            i => action_from_index(i - 1).map_or(AppPick::Custom, AppPick::Own),
        }
    }
}

fn app_binding_rows(rule: &AppRule) -> ModelRc<BindingRow> {
    let rows: Vec<BindingRow> = MAIN_BINDINGS
        .iter()
        .chain(EXTRA_BINDINGS)
        .map(|(key, title)| {
            let own = rule.bindings.get(*key);
            BindingRow {
                key: (*key).into(),
                title: t(title).into(),
                action: own.map_or(0, |a| action_index(a) + 1),
                custom: own.is_some_and(is_custom),
                note: own.map(action_note).unwrap_or_default().into(),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

/// Shows the rules and the one picked (`app-rule-index`, moved into range).
pub fn write_app_rules(b: &Bridge<'_>, rules: &[AppRule]) {
    let names: Vec<SharedString> = rules.iter().map(|r| r.process.as_str().into()).collect();
    let last = rules.len().saturating_sub(1) as i32;
    let i = b.get_app_rule_index().clamp(0, last);
    b.set_app_rules(ModelRc::new(VecModel::from(names)));
    b.set_app_rule_index(i);
    let none = AppRule::default();
    let rule = rules.get(i as usize).unwrap_or(&none);
    b.set_app_disable_all(rule.disable_all);
    b.set_app_bindings(app_binding_rows(rule));
}

/// Adds a rule for `process` unless there is one, and returns its place.
pub fn add_app_rule(rules: &mut Vec<AppRule>, process: &str) -> usize {
    let same = |r: &AppRule| r.process.eq_ignore_ascii_case(process);
    rules.iter().position(same).unwrap_or_else(|| {
        rules.push(AppRule {
            process: process.to_owned(),
            ..AppRule::default()
        });
        rules.len() - 1
    })
}

// ───────────────────────────── gesture log ─────────────────────────────

/// What the log of Try it calls a gesture. `id` comes from the agent (`mp-agent`
/// `gesture_id`); one this window does not know is shown as it is.
pub fn gesture_text(id: &str) -> String {
    let mut parts = id.split(':');
    let (kind, a, b) = (parts.next(), parts.next(), parts.next());
    let text = match (kind.unwrap_or_default(), a, b) {
        ("pointer", ..) => t("Pointer"),
        ("tap", Some("2"), _) => t("Two-finger tap"),
        ("tap", Some("3"), _) => t("Three-finger tap"),
        ("tap", Some("4"), _) => t("Four-finger tap"),
        ("double_tap", ..) => t("Two-finger double tap"),
        ("click", Some("corner"), _) => t("Click in bottom left corner"),
        ("click", Some("three"), _) => t("Three-finger click"),
        ("click", Some("force"), _) => t("Force click with one finger"),
        ("scroll", ..) => t("Two-finger scroll"),
        ("pages", Some("left"), _) => t("Swipe pages left"),
        ("pages", Some("right"), _) => t("Swipe pages right"),
        ("pinch", ..) => t("Two-finger pinch"),
        ("rotate", Some("cw"), _) => t("Rotate clockwise"),
        ("rotate", Some("ccw"), _) => t("Rotate counter-clockwise"),
        ("swipe", Some("3"), Some("up")) => t("Three-finger swipe up"),
        ("swipe", Some("3"), Some("down")) => t("Three-finger swipe down"),
        ("swipe", Some("3"), Some("left")) => t("Three-finger swipe left"),
        ("swipe", Some("3"), Some("right")) => t("Three-finger swipe right"),
        ("swipe", Some("4"), Some("up")) => t("Four-finger swipe up"),
        ("swipe", Some("4"), Some("down")) => t("Four-finger swipe down"),
        ("swipe", Some("4"), Some("left")) => t("Four-finger swipe left"),
        ("swipe", Some("4"), Some("right")) => t("Four-finger swipe right"),
        ("edge", ..) => t("Swipe from the right edge"),
        ("thumb", Some("in"), _) => t("Pinch with thumb and three fingers"),
        ("thumb", Some("out"), _) => t("Spread with thumb and three fingers"),
        ("drag", Some("begin"), _) => t("Drag: picked up"),
        ("drag", Some("end"), _) => t("Drag: dropped"),
        _ => return id.to_owned(),
    };
    text.to_owned()
}

/// What the log says an action does.
pub fn action_text(a: &Action) -> String {
    match a {
        Action::None => String::new(),
        Action::System { name } => system_action_label(*name, mp_platform::shell()),
        custom => action_note(custom),
    }
}

// ───────────────────────────── language ─────────────────────────────

/// Picker entries: the system's language, then every language by its own name.
fn language_labels() -> Vec<SharedString> {
    let mut v = vec![SharedString::from(t("Same as Windows"))];
    v.extend(Lang::ALL.iter().map(|l| SharedString::from(l.name())));
    v
}

fn language_index(setting: &str) -> i32 {
    match Lang::from_tag(setting) {
        Some(lang) => lang as i32 + 1,
        None => 0,
    }
}

/// The setting for picker entry `i`. A tag such as `fr-CA`, or one MacPadify does not speak, stays
/// until another entry is picked.
fn language_at(i: i32, current: &str) -> String {
    if i == language_index(current) {
        return current.to_owned();
    }
    let lang = usize::try_from(i - 1).ok().and_then(|i| Lang::ALL.get(i));
    lang.map_or("system", |l| l.tag()).to_owned()
}

// ───────────────────────────── warnings ─────────────────────────────

/// The text for a warning message id, in the language of the window.
pub fn warning_text(message_id: &str) -> &'static str {
    match warning_id_text(message_id) {
        "" => "",
        text => t(text),
    }
}

/// The English text for a warning message id.
fn warning_id_text(message_id: &str) -> &'static str {
    match message_id {
        "warn-moved-to-four-fingers-drag" => {
            "Set to four fingers because Three finger drag uses three."
        }
        "warn-pages-two-fingers-drag" => "Set to two fingers because Three finger drag uses three.",
        "warn-pages-conflict-desktops" => "Three-finger horizontal swipes switch desktops.",
        "warn-binding-shadowed" => {
            "Another gesture uses this finger count and direction, so this action never runs."
        }
        "warn-windows-pending" => {
            "Windows' touchpad settings are not all changed yet. Until they are, gestures that Windows still does itself are left to it. MacPadify keeps trying."
        }
        "warn-hook-missing" => {
            "Not in effect: Windows did not let MacPadify watch the mouse, so Windows keeps doing this itself. MacPadify keeps trying."
        }
        "warn-windows-signout-basics" => {
            "Sign out of Windows and in again to finish. Until then MacPadify goes on with scrolling, pinch zoom or right-clicks that Windows may not do yet, even while it is off."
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
        "warn-settings-reset" => "The settings file was damaged and has been reset. Only the three-finger drag is on. Choose more in General.",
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

/// English template for an agent error id. `{}` stands for the
/// error's detail. `None` for an id this window does not know.
///
/// Some details are developer text (a panic message, a roadmap tag); their templates leave the
/// detail out, and it still reaches the log.
pub fn error_template(message_id: &str) -> Option<&'static str> {
    Some(match message_id {
        "err-settings-save" => "Couldn't save settings: {}",
        "err-windows-originals" => "The saved Windows touchpad originals need attention: {}",
        "err-engine-recovered" => {
            "MacPadify hit a problem and started its gestures again. Gestures in progress were cancelled."
        }
        "err-protocol-mismatch" => {
            "The settings window and MacPadify are different versions. Restart MacPadify."
        }
        "err-elevation" => "Couldn't restart MacPadify as administrator: {}",
        "err-not-implemented" => "This isn't available in this version of MacPadify yet.",
        "err-recording" => "Couldn't record: {}",
        "err-open-folder" => "Couldn't open the folder: {}",
        "err-settings-unresponsive" => "The settings window stopped responding and was closed.",
        "err-settings-open" => "A settings window is already open.",
        _ => return None,
    })
}

/// Status-line text for an agent error: its template with the detail filled in. An unknown id
/// still gives a sentence, with the detail when there is one, never the raw id alone.
pub fn error_text(message_id: &str, detail: &str) -> String {
    match error_template(message_id) {
        Some(template) => tf(template, &[detail]),
        None if detail.is_empty() => tf("MacPadify reported a problem ({}).", &[message_id]),
        None => tf("MacPadify reported a problem: {}", &[detail]),
    }
}

// ───────────────────────────── Settings ⇄ Bridge ─────────────────────────────

pub fn install_options(b: &Bridge<'_>) {
    b.set_language_options(ModelRc::new(VecModel::from(language_labels())));
    b.set_look_up_options(labels(LOOK_UP));
    b.set_secondary_click_options(labels(SECONDARY_CLICK));
    b.set_action_kind_options(labels(ACTION_KIND));
    b.set_mouse_options(labels(MOUSE));
    b.set_engine_options(labels(ENGINE));
    b.set_pinch_engine_options(labels(PINCH_ENGINE));
    b.set_pressure_options(labels(PRESSURE));
    b.set_momentum_options(labels(MOMENTUM));
    b.set_page_swipe_options(labels(PAGE_SWIPE));
    b.set_finger_options(labels(FINGERS));
    b.set_drag_style_options(labels(DRAG_STYLE));
    b.set_drag_button_options(labels(DRAG_BUTTON));
    b.set_preset_options(labels(PRESET));
    b.set_palm_options(labels(PALM));
    b.set_log_level_options(labels(LOG_LEVEL));
    let actions: Vec<SharedString> = action_labels().into_iter().map(Into::into).collect();
    b.set_action_options(ModelRc::new(VecModel::from(actions)));
    let actions: Vec<SharedString> = app_action_labels().into_iter().map(Into::into).collect();
    b.set_app_action_options(ModelRc::new(VecModel::from(actions)));
}

pub fn write(b: &Bridge<'_>, s: &Settings) {
    let g = &s.general;
    b.set_enabled(g.enabled);
    b.set_launch_at_login(g.launch_at_login);
    b.set_work_with_admin_apps(g.work_with_admin_apps);
    b.set_show_tray_icon(g.show_tray_icon);
    b.set_language(language_index(&g.language));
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

    b.set_use_point_click(s.point_click.enabled);
    b.set_use_scroll_zoom(s.scroll_zoom.enabled);
    b.set_use_more_gestures(s.gestures.enabled);
    b.set_use_dragging(uses_dragging(&s.dragging));
    b.set_preset(index_of(PRESET, &Preset::of(s)));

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
    b.set_pinch_engine(index_of(PINCH_ENGINE, &z.pinch_engine));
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

/// What the Dragging switch shows. The style `off`, from a file, is off as well.
fn uses_dragging(d: &Dragging) -> bool {
    d.enabled && d.style != DragStyle::Off
}

/// The Dragging switch was left at, or set to, `on`. Only a change of it changes anything.
fn use_dragging(d: &mut Dragging, on: bool) {
    if on != uses_dragging(d) {
        d.enabled = on;
        if on && d.style == DragStyle::Off {
            d.style = DragStyle::ThreeFinger;
        }
    }
}

/// Whether the gesture of binding `key` is one MacPadify looks for: its group is on.
fn group_is_on(key: &str, s: &Settings) -> bool {
    match key {
        "look_up" => s.point_click.enabled,
        "smart_zoom" => s.point_click.enabled && s.scroll_zoom.enabled,
        "rotate_cw" | "rotate_ccw" => s.scroll_zoom.enabled,
        _ => s.gestures.enabled,
    }
}

/// Read every edited property on top of `base` (keeps fields the UI does not show:
/// devices, actions and app rules, which have callbacks of their own; the administrator mode,
/// which is not an edit).
pub fn read(b: &Bridge<'_>, base: &Settings) -> Settings {
    let mut s = base.clone();
    let u = |v: i32| v.max(0) as u32;

    let g = &mut s.general;
    g.enabled = b.get_enabled();
    g.launch_at_login = b.get_launch_at_login();
    g.show_tray_icon = b.get_show_tray_icon();
    g.language = language_at(b.get_language(), &g.language);
    g.manage_windows_gestures = b.get_manage_windows_gestures();
    g.restore_windows_gestures_on_exit = b.get_restore_windows_gestures_on_exit();
    let hotkey = b.get_pause_hotkey().trim().to_string();
    g.pause_hotkey = (!hotkey.is_empty()).then_some(KeyChord(hotkey));
    g.log_level = value_at(LOG_LEVEL, b.get_log_level(), g.log_level);

    s.point_click.enabled = b.get_use_point_click();
    s.scroll_zoom.enabled = b.get_use_scroll_zoom();
    s.gestures.enabled = b.get_use_more_gestures();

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
    z.pinch_engine = value_at(PINCH_ENGINE, b.get_pinch_engine(), z.pinch_engine);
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
    use_dragging(d, b.get_use_dragging());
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

/// What the DEVICES rows show for one touchpad: its overrides, with the global speeds and
/// acceleration filled in where it has none, so a slider turned on starts at the global value.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceView {
    pub name: String,
    pub enabled: bool,
    pub three_finger_drag: bool,
    pub custom_tracking_speed: bool,
    pub tracking_speed: f32,
    pub custom_drag_speed: bool,
    pub drag_speed: f32,
    pub custom_drag_acceleration: bool,
    pub drag_acceleration: f32,
}

impl DeviceView {
    pub fn of(o: Option<&DeviceOverrides>, s: &Settings) -> DeviceView {
        let global = &s.dragging;
        let d = DeviceOverrides::default();
        let o = o.unwrap_or(&d);
        DeviceView {
            name: o.name.clone().unwrap_or_default(),
            enabled: o.enabled,
            three_finger_drag: o.three_finger_drag,
            custom_tracking_speed: o.tracking_speed.is_some(),
            tracking_speed: o.tracking_speed.unwrap_or(s.point_click.tracking_speed),
            custom_drag_speed: o.dragging_cursor_speed.is_some(),
            drag_speed: o.dragging_cursor_speed.unwrap_or(global.cursor_speed),
            custom_drag_acceleration: o.dragging_cursor_acceleration.is_some(),
            drag_acceleration: o
                .dragging_cursor_acceleration
                .unwrap_or(global.cursor_acceleration),
        }
    }

    /// The overrides this view stands for. `None` when nothing differs from the defaults: no entry
    /// is stored then.
    pub fn overrides(&self) -> Option<DeviceOverrides> {
        let name = self.name.trim();
        let o = DeviceOverrides {
            name: (!name.is_empty()).then(|| name.to_owned()),
            enabled: self.enabled,
            three_finger_drag: self.three_finger_drag,
            tracking_speed: self.custom_tracking_speed.then_some(self.tracking_speed),
            dragging_cursor_speed: self.custom_drag_speed.then_some(self.drag_speed),
            dragging_cursor_acceleration: self
                .custom_drag_acceleration
                .then_some(self.drag_acceleration),
        };
        (o != DeviceOverrides::default()).then_some(o)
    }
}

pub fn write_device(b: &Bridge<'_>, v: &DeviceView) {
    b.set_device_name(v.name.as_str().into());
    b.set_device_enabled(v.enabled);
    b.set_device_three_finger_drag(v.three_finger_drag);
    b.set_device_custom_tracking_speed(v.custom_tracking_speed);
    b.set_device_tracking_speed(v.tracking_speed);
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
        custom_tracking_speed: b.get_device_custom_tracking_speed(),
        tracking_speed: b.get_device_tracking_speed(),
        custom_drag_speed: b.get_device_custom_drag_speed(),
        drag_speed: b.get_device_drag_speed(),
        custom_drag_acceleration: b.get_device_custom_drag_acceleration(),
        drag_acceleration: b.get_device_drag_acceleration(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing in the window is announced for a later version (finding: full-featured first).
    #[test]
    fn no_choice_is_put_off_to_a_later_version() {
        let look_up = system_action_label(SystemAction::LookUp, Shell::Windows11);
        assert_eq!(look_up, "Look Up");
        let ui = [
            include_str!("../ui/app.slint"),
            include_str!("../ui/panes/point_click.slint"),
            include_str!("../ui/panes/scroll_zoom.slint"),
            include_str!("../ui/panes/gestures.slint"),
            include_str!("../ui/panes/dragging.slint"),
            include_str!("../ui/panes/general.slint"),
        ];
        for text in ui {
            for promise in ["later version", "Coming soon", "(preview)"] {
                assert!(!text.contains(promise), "{promise}");
            }
        }
    }

    /// Review finding 7: the picker names the shortcut that the shell really has.
    #[test]
    fn the_notification_centre_is_labelled_with_the_shortcut_of_the_shell() {
        let label = |shell| system_action_label(SystemAction::NotificationCenter, shell);
        assert_eq!(label(Shell::Windows10), "Notification Center (Win+A)");
        assert_eq!(label(Shell::Windows11), "Notification Center (Win+N)");
    }

    #[test]
    fn binding_notes_say_who_has_the_tap_and_what_a_custom_action_does() {
        let mut s = Settings::default();
        assert!(binding_note("look_up", &s).contains("Searches the web"));
        assert!(binding_note("tap_three", &s).contains("does not run"));
        assert_eq!(binding_note("launchpad", &s), "");
        s.bindings.look_up = Action::None;
        s.bindings.tap_three = Action::Keys {
            chord: KeyChord::new("Ctrl+K"),
        };
        assert_eq!(binding_note("tap_three", &s), "Sends Ctrl+K");
        s.bindings.tap_three = Action::Mouse {
            button: MouseButton::X1,
            kind: MouseClickKind::DoubleClick,
        };
        assert_eq!(
            binding_note("tap_three", &s),
            "Double-clicks the back button"
        );
    }

    #[test]
    fn the_editor_round_trips_every_custom_action() {
        for a in [
            Action::Keys {
                chord: KeyChord::new("Ctrl+Shift+Esc"),
            },
            Action::Mouse {
                button: MouseButton::X2,
                kind: MouseClickKind::DoubleClick,
            },
            Action::Launch {
                path: r"C:\Program Files\App\app.exe".into(),
                args: vec!["--new".into(), "two words".into(), String::new()],
            },
        ] {
            assert_eq!(EditorView::of(&a).action(), Ok(a.clone()));
            assert!(is_custom(&a) && action_from_index(action_index(&a)).is_none());
        }
    }

    #[test]
    fn the_editor_refuses_what_would_do_nothing() {
        let mut v = EditorView::of(&Action::None);
        assert!(v.action().is_err(), "no shortcut yet");
        v.chord = "Ctrl+Nope".into();
        assert!(v.action().unwrap_err().contains("Nope"));
        v.kind = ActionKind::Launch;
        v.path = " \"\" ".into();
        assert!(v.action().is_err());
        v.path = "\"C:\\My apps\\a.exe\"".into();
        let Ok(Action::Launch { path, args }) = v.action() else {
            panic!()
        };
        assert_eq!((path.as_str(), args.len()), ("C:\\My apps\\a.exe", 0));
    }

    #[test]
    fn the_recorder_names_keys_as_settings_do() {
        use slint::platform::Key;
        let key = |k: Key| char::from(k).to_string();
        let ctrl = Held {
            ctrl: true,
            ..Held::default()
        };
        let shift = Held {
            shift: true,
            ..Held::default()
        };
        let all = Held {
            ctrl: true,
            alt: true,
            shift: true,
            win: true,
        };
        for (text, held, want) in [
            ("k".to_owned(), ctrl, Some("Ctrl+K")),
            ("K".to_owned(), shift, Some("Shift+K")),
            (key(Key::Backtab), shift, Some("Shift+Tab")),
            (key(Key::LeftArrow), all, Some("Ctrl+Alt+Shift+Win+Left")),
            (key(Key::F12), Held::default(), Some("F12")),
            (" ".to_owned(), ctrl, Some("Ctrl+Space")),
            ("/".to_owned(), ctrl, Some("Ctrl+/")),
            // Only modifiers so far, and characters no key is named after.
            (key(Key::Control), ctrl, None),
            (key(Key::Shift), shift, None),
            ("!".to_owned(), shift, None),
            ("é".to_owned(), ctrl, None),
            (String::new(), ctrl, None),
        ] {
            assert_eq!(recorded_chord(&text, held).as_deref(), want, "{text:?}");
        }
    }

    #[test]
    fn a_rule_is_made_from_a_name_or_a_path_and_only_once() {
        for (text, want) in [
            ("photoshop", Some("photoshop.exe")),
            (" Photoshop.EXE ", Some("Photoshop.EXE")),
            ("\"C:\\Apps\\a b.exe\"", Some("a b.exe")),
            ("", None),
            ("C:\\Apps\\", None),
            ("what?", None),
        ] {
            assert_eq!(process_name(text).as_deref(), want, "{text:?}");
        }
        let mut rules = Vec::new();
        assert_eq!(add_app_rule(&mut rules, "a.exe"), 0);
        assert_eq!(add_app_rule(&mut rules, "b.exe"), 1);
        assert_eq!(add_app_rule(&mut rules, "A.EXE"), 0);
        assert_eq!(rules.len(), 2);
    }

    #[test]
    fn an_apps_picker_has_one_more_entry_than_the_global_one() {
        let labels = app_action_labels();
        assert_eq!(labels.len(), action_labels().len() + 1);
        assert_eq!(AppPick::from_index(0), AppPick::Inherit);
        assert_eq!(AppPick::from_index(1), AppPick::Own(Action::None));
        for (i, a) in SystemAction::ALL.iter().enumerate() {
            let own = AppPick::Own(Action::system(*a));
            assert_eq!(AppPick::from_index(i as i32 + 2), own);
        }
        let last = labels.len() as i32 - 1;
        assert_eq!(AppPick::from_index(last), AppPick::Custom);
    }

    #[test]
    fn a_touchpad_without_overrides_shows_the_global_drag_and_stores_nothing() {
        let mut global = Settings::default();
        global.dragging.cursor_speed = 0.3;
        global.dragging.cursor_acceleration = 0.7;
        global.point_click.tracking_speed = 0.8;
        let v = DeviceView::of(None, &global);
        assert!(v.enabled && v.three_finger_drag);
        assert!(!v.custom_drag_speed && !v.custom_drag_acceleration);
        assert_eq!((v.drag_speed, v.drag_acceleration), (0.3, 0.7));
        assert!(!v.custom_tracking_speed && v.tracking_speed == 0.8);
        assert_eq!(v.overrides(), None, "untouched: no entry");
    }

    #[test]
    fn touchpad_rows_round_trip() {
        let base = DeviceOverrides {
            name: Some("Desk pad".into()),
            enabled: false,
            tracking_speed: Some(0.2),
            dragging_cursor_speed: Some(0.9),
            dragging_cursor_acceleration: None,
            three_finger_drag: false,
        };
        let v = DeviceView::of(Some(&base), &Settings::default());
        assert_eq!(v.overrides(), Some(base.clone()));

        let mut cleared = v.clone();
        cleared.name = "  ".into();
        cleared.custom_drag_speed = false;
        let o = cleared.overrides().expect("still differs");
        assert_eq!(o.name, None, "blank name: the device name");
        assert_eq!(o.dragging_cursor_speed, None, "the global speed again");
        assert_eq!(o.tracking_speed, Some(0.2));
    }

    /// Text that is looked up by a value, which the search through the sources in `mp-i18n` does
    /// not see.
    #[test]
    fn tables_warnings_errors_and_previews_are_translated() {
        let mut texts: Vec<String> = vec![CUSTOM_LABEL.into(), INHERIT_LABEL.into()];
        fn table<T>(texts: &mut Vec<String>, table: &[(&str, T)]) {
            texts.extend(table.iter().map(|(l, _)| (*l).to_owned()));
        }
        table(&mut texts, LOOK_UP);
        table(&mut texts, SECONDARY_CLICK);
        table(&mut texts, ENGINE);
        table(&mut texts, PINCH_ENGINE);
        table(&mut texts, PRESSURE);
        table(&mut texts, MOMENTUM);
        table(&mut texts, PAGE_SWIPE);
        table(&mut texts, FINGERS);
        table(&mut texts, DRAG_STYLE);
        table(&mut texts, DRAG_BUTTON);
        table(&mut texts, PALM);
        table(&mut texts, PRESET);
        table(&mut texts, LOG_LEVEL);
        table(&mut texts, ACTION_KIND);
        table(&mut texts, MOUSE);
        let titles = MAIN_BINDINGS.iter().chain(EXTRA_BINDINGS);
        texts.extend(titles.map(|(_, title)| (*title).to_owned()));
        texts.extend(SystemAction::ALL.iter().map(|a| system_action_name(*a)));
        // The ids in the source of this file.
        let source = include_str!("vm.rs");
        let mut ids = 0;
        for id in source.split('"').filter(|s| !s.contains(' ')) {
            let text = if id.starts_with("warn-") {
                warning_id_text(id)
            } else {
                error_template(id).unwrap_or_default()
            };
            if !text.is_empty() {
                ids += 1;
                texts.push(text.to_owned());
            }
        }
        assert!(ids >= 30, "{ids}");
        texts.extend(crate::previews::captions().map(str::to_owned));
        let mut missing = Vec::new();
        for lang in &Lang::ALL[1..] {
            for text in &texts {
                match lang.translate(text) {
                    Some(t) => assert_eq!(t.contains("{}"), text.contains("{}"), "{t}"),
                    None => missing.push(format!("{lang:?}: {text}")),
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "{}", missing.join("\n"));
    }

    #[test]
    fn a_language_tag_stays_until_another_language_is_picked() {
        assert_eq!(language_labels().len(), Lang::ALL.len() + 1);
        for (setting, index) in [("system", 0), ("en-US", 1), ("fr-CA", 2), ("de-DE", 0)] {
            assert_eq!(language_index(setting), index, "{setting}");
            assert_eq!(language_at(index, setting), setting);
        }
        assert_eq!(language_at(5, "fr-CA"), "zh-TW");
        assert_eq!(language_at(0, "fr-CA"), "system");
        assert_eq!(language_at(99, "fr-CA"), "system");
    }

    #[test]
    fn the_log_names_gestures_and_actions() {
        assert_eq!(gesture_text("swipe:4:up"), "Four-finger swipe up");
        assert_eq!(gesture_text("something:new"), "something:new");
        assert_eq!(action_text(&Action::None), "");
        let a = Action::system(SystemAction::TaskView);
        assert_eq!(action_text(&a), "Task View (Win+Tab)");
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

    /// The switch keeps the style, brings a style back where the file says `off`, and leaves such a
    /// file alone while nobody touches it.
    #[test]
    fn the_dragging_switch() {
        let of = |enabled, style| Dragging {
            enabled,
            style,
            ..Dragging::default()
        };
        use DragStyle::{DoubleTapLock, Off, ThreeFinger};
        for (before, on, after) in [
            (of(true, DoubleTapLock), false, of(false, DoubleTapLock)),
            (of(false, DoubleTapLock), true, of(true, DoubleTapLock)),
            (of(true, Off), false, of(true, Off)),
            (of(true, Off), true, of(true, ThreeFinger)),
            (of(false, Off), true, of(true, ThreeFinger)),
        ] {
            let mut d = before.clone();
            use_dragging(&mut d, on);
            assert_eq!(d, after, "{before:?} to {on}");
        }
    }

    /// The pickers of a group that is off would do nothing.
    #[test]
    fn actions_are_offered_only_for_gestures_in_use() {
        let keys = |s: &Settings| -> Vec<&str> {
            let all = MAIN_BINDINGS.iter().chain(EXTRA_BINDINGS);
            all.map(|(key, _)| *key)
                .filter(|key| group_is_on(key, s))
                .collect()
        };
        let mut s = Settings::default();
        assert_eq!(keys(&s).len(), 24);
        s.gestures.enabled = false;
        assert_eq!(
            keys(&s),
            ["look_up", "smart_zoom", "rotate_cw", "rotate_ccw"]
        );
        s.point_click.enabled = false;
        assert_eq!(keys(&s), ["rotate_cw", "rotate_ccw"]);
        s.scroll_zoom.enabled = false;
        assert!(keys(&s).is_empty());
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
