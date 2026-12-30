//! OS boundary. Everything above this crate is pure; only `windows/` may use `unsafe`.
//! Trait table: docs/ARCHITECTURE.md §6. Win32 details: docs/WINDOWS_INTEGRATION.md.

#![warn(missing_docs)]

use std::collections::BTreeMap;

use crossbeam_channel::Sender;
use mp_config::{KeyChord, SystemPlan, SystemTouchpadKey};
use mp_core::{DeviceId, DeviceInfo, OutputCommand, RawReport};

pub mod backoff;
pub mod click_gate;
pub mod desktop_swipe;
pub mod hid;
pub mod hotkey_slot;
pub mod inject;
pub mod ipc;
pub mod lookup;
pub mod mock;
pub mod perf;
pub mod probe;
pub mod sid;
pub mod startup;
pub mod tiles;
// The one module allowed `unsafe` (workspace lint `unsafe_code = "deny"`, ARCHITECTURE §1).
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod windows;

#[derive(Debug, thiserror::Error)]
/// A platform operation failed.
pub enum Error {
    #[error("no precision touchpad found")]
    /// No precision touchpad is present.
    NoTouchpad,
    /// An OS call failed.
    #[error("{api} failed: {detail}")]
    Os {
        /// The API that failed.
        api: &'static str,
        /// What it reported.
        detail: String,
    },
    #[error("not supported on this system: {0}")]
    /// The operation has no implementation on this system.
    Unsupported(&'static str),
    #[error("user cancelled the elevation prompt")]
    /// The user dismissed the UAC prompt.
    ElevationCancelled,
    #[error("another program already uses this hotkey")]
    /// The hotkey belongs to another program. Trying again does not help until it lets go.
    HotkeyTaken,
    /// An entry that starts something else at sign-in has the name MacPadify's would have. It is
    /// left alone until the user decides ([`startup::Ownership`]).
    #[error("something else uses MacPadify's name at sign-in ({0})")]
    AutostartConflict(Box<startup::Conflict>),
}

/// Result of a platform operation.
pub type Result<T> = std::result::Result<T, Error>;

/// Process-wide monotonic clock shared by input stamping and engine ticks
/// (`Instant` is QueryPerformanceCounter on Windows).
pub fn now() -> mp_core::Micros {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    mp_core::Micros(
        EPOCH
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_micros() as u64,
    )
}

/// Release every mouse button MacPadify is holding, using only atomics and `SendInput`
/// (no locks, no allocation). Only for a process that is about to exit: the output thread presses
/// nothing after it. A panic the engine thread recovers from releases through the output thread
/// instead, in order with everything else. A crash must never leave the user with a stuck button.
pub fn emergency_release() {
    #[cfg(windows)]
    windows::sendinput::emergency_release();
}

/// Start a new agent after `--apply-elevation` changed the autostart mode. `elevated` starts
/// it through the elevated logon task (no UAC prompt); otherwise it starts through the shell,
/// so it runs unelevated even when the caller is elevated. Only Windows starts anything.
pub fn launch_agent(elevated: bool) -> Result<()> {
    #[cfg(windows)]
    return windows::autostart::launch_agent(elevated);
    #[cfg(not(windows))]
    {
        log::info!("launch_agent(elevated: {elevated}) does nothing on this platform");
        Ok(())
    }
}

/// Waits until the process `pid` has ended and returns its exit code. Unsupported off Windows.
pub fn wait_for_process(pid: u32) -> Result<u32> {
    #[cfg(windows)]
    return windows::elevation::wait_for_process(pid);
    #[cfg(not(windows))]
    {
        let _ = pid;
        Err(Error::Unsupported("waiting for a process"))
    }
}

/// The user this process runs as. Unsupported off Windows.
pub fn user_sid() -> Result<sid::UserSid> {
    #[cfg(windows)]
    {
        let text = windows::token::user_sid()?;
        sid::UserSid::parse(text).ok_or_else(|| Error::Os {
            api: "ConvertSidToStringSidW",
            detail: format!("unexpected user SID {text}"),
        })
    }
    #[cfg(not(windows))]
    Err(Error::Unsupported("user SID"))
}

/// The user signed in to the desktop session this process runs in. That is another one than
/// [`user_sid`] when the process was started with another account's credentials. An error when the
/// session has no user, or the account cannot be looked up; unsupported off Windows.
pub fn session_user_sid() -> Result<sid::UserSid> {
    #[cfg(windows)]
    {
        let text = windows::token::session_user_sid()?;
        sid::UserSid::parse(&text).ok_or_else(|| Error::Os {
            api: "ConvertSidToStringSidW",
            detail: format!("unexpected session user SID {text}"),
        })
    }
    #[cfg(not(windows))]
    Err(Error::Unsupported("session user SID"))
}

/// Lets any process take the foreground once: called just before asking the settings window
/// to show itself, or starting one. Windows lets a background process (the settings window)
/// bring itself to the front only when the process the user is working with (the agent, after
/// a tray click, or a second launch of the exe) hands its right over. Best effort.
pub fn allow_foreground_handoff() {
    #[cfg(windows)]
    windows::foreground::allow_any();
}

/// Opens `dir` in the file manager (Explorer), creating it first so a fresh data folder works.
/// Elsewhere (the mock platform's development loop) it only logs.
pub fn open_folder(dir: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| Error::Os {
        api: "create folder",
        detail: format!("{}: {e}", dir.display()),
    })?;
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(dir)
            .spawn()
            .map(drop)
            .map_err(|e| Error::Os {
                api: "explorer.exe",
                detail: e.to_string(),
            })
    }
    #[cfg(not(windows))]
    {
        log::info!("open folder {}", dir.display());
        Ok(())
    }
}

// ───────────────────────────── input ─────────────────────────────

#[derive(Debug, Clone, PartialEq)]
// `Report` is produced per HID report; boxing it would heap-allocate on the input hot path (ARCHITECTURE.md §11).
#[allow(clippy::large_enum_variant)]
/// What the input thread delivers.
pub enum InputEvent {
    /// One HID report from a touchpad.
    Report(RawReport),
    /// A touchpad appeared, or its information changed.
    DeviceAdded(DeviceInfo),
    /// A touchpad went away.
    DeviceRemoved(DeviceId),
    /// Whether a connected device that may be a touchpad cannot be read. It is tried again; when
    /// it turns out to be a touchpad, a `DeviceAdded` comes first.
    DeviceUnavailable(bool),
}

/// Stops the source when dropped.
pub trait InputHandle: Send {}

/// Delivers touchpad input (Windows Raw Input; the mock replays a recording).
pub trait InputSource: Send {
    /// Spawn the input thread and deliver events to `sink`. The thread drops `sink` only when it
    /// ends, so a disconnected channel means that no input comes any more. It can be started
    /// again then, after the old handle was dropped; the touchpads present are reported afresh.
    fn start(&mut self, sink: Sender<InputEvent>) -> Result<Box<dyn InputHandle>>;
}

// ───────────────────────────── output ─────────────────────────────

/// Performs output commands (Windows `SendInput`; the mock logs them).
pub trait OutputSink: Send {
    /// Performs `cmds` in order.
    fn send(&mut self, cmds: &[OutputCommand]) -> Result<()>;
    /// Release every button and modifier we injected and still hold.
    fn release_all(&mut self) -> Result<()>;
}

// ───────────────────────────── suppression ─────────────────────────────

/// Which OS-generated (touchpad, non-injected) mouse events to swallow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SuppressPolicy {
    /// Swallow pointer motion the OS generates from the touchpad (MacPadify moves the pointer).
    pub pointer_motion: bool,
    /// Swallow wheel events the OS generates from the touchpad (MacPadify scrolls).
    pub wheel: bool,
    /// With `wheel`: let the wheel through while Ctrl is down. That is how Windows' pinch zoom
    /// reaches an app that knows no touchpad.
    pub pass_zoom: bool,
    /// Swallow the clicks the OS makes of the touchpad's button while the engine claims them
    /// ([`click_gate`]): a bottom-left press, a three-finger press, a drag with drag lock.
    pub clicks: bool,
}

impl SuppressPolicy {
    /// Nothing is suppressed, so no hook is needed.
    pub fn is_empty(&self) -> bool {
        *self == SuppressPolicy::default()
    }
}

/// Swallows OS-generated touchpad mouse events MacPadify replaces (a low-level mouse hook).
pub trait Suppressor: Send {
    /// Installing/removing the hook is lazy: an empty policy uninstalls it.
    fn set_policy(&mut self, policy: SuppressPolicy) -> Result<()>;
    /// A hook is installed.
    fn is_active(&self) -> bool;
}

// ───────────────────────────── system settings ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// What the system touchpad supports, which gates rows in the settings window.
pub struct SystemCapabilities {
    /// A precision touchpad is present.
    pub touchpad_present: bool,
    /// The pad has haptic feedback.
    pub haptics: bool,
    /// The pad reports click pressure (force click).
    pub click_force: bool,
    /// Settings changes apply without signing out.
    pub live_apply: bool,
}

/// Where a touchpad setting is read and written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TouchpadBackend {
    /// `SystemParametersInfoW` (Windows 11 24H2 and later): applies at once.
    Live,
    /// The PrecisionTouchPad registry values.
    Registry,
}

/// The current state of one touchpad setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// Where the value was read, and where it has to be written and restored.
    pub backend: TouchpadBackend,
    /// `None` when the registry has no value. A live setting always has one.
    pub value: Option<u32>,
}

/// What [`SystemTouchpad::read`] found out about each key it was asked for.
pub type Readings = BTreeMap<SystemTouchpadKey, Result<Reading>>;

/// Registry values that were changed, each with the value before (`None`: there was none).
pub type Changes = Vec<(SystemTouchpadKey, Option<u32>)>;

/// The Windows touchpad settings (SPI and the PrecisionTouchPad registry values).
pub trait SystemTouchpad: Send {
    /// What the system supports.
    fn capabilities(&self) -> Result<SystemCapabilities>;
    /// The current value of each key, all read from one snapshot, and where each value lives.
    /// Each key has its own result: one that cannot be read hides none of the others.
    fn read(&self, keys: &[SystemTouchpadKey]) -> Readings;
    /// Writes every key of `plan` to `backend`, and nowhere else. Fails, with nothing written
    /// there, when `backend` is unavailable, or a live value is outside its documented range. A
    /// registry value that cannot be written does not keep the others from it; the first error is
    /// returned. `changed` gets what was changed in a way that may need a sign-out to take effect,
    /// with the value before, also when this fails. What Windows confirmed is in effect, and is
    /// neither there nor in [`SystemTouchpad::at_sign_in`].
    fn apply(
        &mut self,
        backend: TouchpadBackend,
        plan: &SystemPlan,
        changed: &mut Changes,
    ) -> Result<()>;
    /// Delete the registry value of each key, returning it to "not set". Used for keys that had
    /// no value before MacPadify first wrote them. It must not write a default instead. Errors and
    /// `changed` are as for [`SystemTouchpad::apply`].
    fn remove(&mut self, keys: &[SystemTouchpadKey], changed: &mut Changes) -> Result<()>;
    /// What each registry value was when it was first changed since the user signed in, by this
    /// process or an earlier one: what Windows may still go by.
    /// Such a value is not changed when this cannot be recorded, see
    /// [`SystemTouchpad::change_unrecorded`].
    fn at_sign_in(&self) -> Result<BTreeMap<SystemTouchpadKey, Option<u32>>>;
    /// From now on values are changed even if [`SystemTouchpad::at_sign_in`] cannot be recorded. For
    /// the restore before MacPadify quits or is removed: what is not restored then stays changed.
    fn change_unrecorded(&mut self);
}

// ───────────────────────────── lifecycle ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// How MacPadify starts at sign-in.
pub enum AutostartMode {
    /// It does not.
    Off,
    /// A per-user Run entry.
    User,
    /// Elevated logon task (one UAC prompt to install).
    Elevated,
}

/// Starting MacPadify at sign-in.
pub trait Autostart: Send {
    /// An entry that launches a different executable path reports `Off`, so the agent
    /// re-registers it with the current path (a portable exe that was moved keeps working).
    fn mode(&self) -> Result<AutostartMode>;
    /// Whether a logon task of this installation is there, also one from before it was moved
    /// ([`startup::owns_task`]). Removing it needs elevation.
    fn owns_task(&self, ownership: &startup::Ownership) -> Result<bool>;
    /// Makes `mode` the only entry and verifies it; changes nothing when it already is, and no
    /// entry that is not this installation's by `ownership`. An error means an entry may be left
    /// behind.
    fn set_mode(&mut self, mode: AutostartMode, ownership: &startup::Ownership) -> Result<()>;
}

/// Waits for a started helper to end and returns its exit code. It blocks, so call it on a thread
/// of its own. An error when Windows does not let this process watch the helper.
pub type HelperExit = Box<dyn FnOnce() -> Result<u32> + Send>;

/// Administrator rights, for working with elevated apps.
pub trait Elevation: Send {
    /// This process runs elevated.
    fn is_elevated(&self) -> bool;
    /// The user the agent runs as, for the elevated helper to compare itself with.
    fn user_sid(&self) -> Result<sid::UserSid>;
    /// Start `macpadify.exe --apply-elevation=<on|off> --for-user=<SID>` elevated (UAC) and
    /// return once it runs. The prompt may be answered with another account; the helper then runs as
    /// that one.
    fn relaunch_elevated(&self, args: &[&str]) -> Result<HelperExit>;
}

/// The app in front, for per-app rules.
pub trait ForegroundApp: Send {
    /// Lower-case executable file name of the foreground window's process.
    fn process_name(&mut self) -> Option<String>;
}

/// Monitor information for DPI-aware motion.
pub trait Displays: Send {
    /// DPI of the monitor under the cursor (96 = 100 %).
    fn dpi_at_cursor(&self) -> f32;
}

/// Tells whether the user started typing while a drag's release delay runs. Apps ignore shortcuts
/// such as Ctrl+C while a mouse button is held, so the button must not wait then. Used only
/// during that delay; it never tells which key it was.
pub trait KeyWatch: Send {
    /// Starts a watch: keys already down do not count.
    fn start(&mut self);
    /// A key went down since the last call (or since `start`).
    fn pressed(&mut self) -> bool;
}

/// Everything the shell's hidden window reports: tray menu clicks and session/power changes
/// (`WM_WTSSESSION_CHANGE`, `WM_POWERBROADCAST`, `WM_QUERYENDSESSION`/`WM_ENDSESSION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// Open the settings window.
    OpenSettings,
    /// Pause or resume gestures.
    TogglePaused,
    /// Quit MacPadify.
    Quit,
    /// Lock screen / switch user: release held buttons and reset gestures.
    SessionLocked,
    /// The session is unlocked or switched back to.
    SessionUnlocked,
    /// Sleep or hibernate: same as locked. Resume re-reads devices (pads re-enumerate).
    Suspend,
    /// Woke from sleep or hibernation.
    Resume,
    /// Sign-out or shutdown: shut down synchronously before replying to `WM_ENDSESSION`.
    EndSession,
}

/// What the notification-area icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrayState {
    /// Gestures run.
    #[default]
    Active,
    /// Paused for now; the menu and the hotkey resume.
    Paused,
    /// Switched off in the settings: only the settings window switches it on again.
    Off,
}

/// The notification-area icon.
pub trait Tray: Send {
    /// Shows or hides the icon.
    fn show(&mut self, visible: bool) -> Result<()>;
    /// Shows whether gestures run.
    fn set_state(&mut self, state: TrayState) -> Result<()>;
    /// Sets the hover text.
    fn set_tooltip(&mut self, text: &str) -> Result<()>;
}

/// The global pause hotkey.
pub trait Hotkeys: Send {
    /// Register the global pause hotkey; `None` unregisters.
    fn set_pause_hotkey(&mut self, chord: Option<&KeyChord>) -> Result<()>;
}

/// The Windows shell the agent runs in. Windows 10 and 11 give some system actions different
/// shortcuts.
pub fn shell() -> mp_config::Shell {
    #[cfg(windows)]
    return windows::shell::current();
    #[cfg(not(windows))]
    mp_config::Shell::Windows11
}

/// The tag of the language Windows shows its own windows in, such as `fr-FR`. Empty when unknown.
pub fn ui_language() -> String {
    #[cfg(windows)]
    return windows::shell::ui_language();
    #[cfg(not(windows))]
    std::env::var("LANG").unwrap_or_default()
}

/// Whether the user turned Windows' animation effects off.
pub fn reduce_motion() -> bool {
    #[cfg(windows)]
    return windows::shell::reduce_motion();
    #[cfg(not(windows))]
    std::env::var_os("MACPADIFY_REDUCE_MOTION").is_some()
}

/// Whether this process is the agent.
pub enum InstanceRole {
    /// We are the agent.
    Primary,
    /// Another agent runs; caller should forward `OpenSettings` over IPC and exit.
    Secondary,
}

/// At most one agent per user session.
pub trait SingleInstance: Send {
    /// Claims the agent role, or reports that another process holds it.
    fn claim(&mut self) -> Result<InstanceRole>;
}

/// Everything the agent needs from the OS. `current()` picks the implementation.
pub struct Platform {
    /// Touchpad input.
    pub input: Box<dyn InputSource>,
    /// Mouse and keyboard output.
    pub output: Box<dyn OutputSink>,
    /// Suppression of OS touchpad mouse events.
    pub suppressor: Box<dyn Suppressor>,
    /// Windows touchpad settings.
    pub system_touchpad: Box<dyn SystemTouchpad>,
    /// Start at sign-in.
    pub autostart: Box<dyn Autostart>,
    /// Elevation.
    pub elevation: Box<dyn Elevation>,
    /// The foreground app.
    pub foreground: Box<dyn ForegroundApp>,
    /// Display DPI.
    pub displays: Box<dyn Displays>,
    /// Key presses during a drag's release delay.
    pub keys: Box<dyn KeyWatch>,
    /// The pause hotkey.
    pub hotkeys: Box<dyn Hotkeys>,
    /// The single-instance lock.
    pub instance: Box<dyn SingleInstance>,
    /// The tray runs its own hidden-window thread and reports clicks on the given channel.
    pub tray_factory: TrayFactory,
}

/// Builds the tray icon; called once by the agent with the channel its clicks are sent on.
pub type TrayFactory = Box<dyn FnOnce(Sender<TrayCommand>) -> Result<Box<dyn Tray>> + Send>;

/// Windows bundle on Windows, mock bundle elsewhere (macOS dev loop, docs/TESTING.md §1).
pub fn current(options: &mock::MockOptions) -> Platform {
    #[cfg(windows)]
    if !options.force_mock {
        return windows::platform();
    }
    mock::platform(options)
}
