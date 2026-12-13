//! OS boundary. Everything above this crate is pure; only `windows/` may use `unsafe`.
//! Trait table: docs/ARCHITECTURE.md §6. Win32 details: docs/WINDOWS_INTEGRATION.md.

use crossbeam_channel::Sender;
use mp_config::{KeyChord, SystemPlan, SystemTouchpadKey};
use mp_core::{DeviceId, DeviceInfo, OutputCommand, RawReport};

pub mod ipc;
pub mod mock;
pub mod perf;
// The one module allowed `unsafe` (workspace lint `unsafe_code = "deny"`, ARCHITECTURE §1).
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod windows;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no precision touchpad found")]
    NoTouchpad,
    #[error("{api} failed: {detail}")]
    Os { api: &'static str, detail: String },
    #[error("not supported on this system: {0}")]
    Unsupported(&'static str),
    #[error("user cancelled the elevation prompt")]
    ElevationCancelled,
}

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
/// (no locks, no allocation). Called from the panic hook and on session end, where the output
/// thread may be gone; a crash must never leave the user with a stuck button.
pub fn emergency_release() {
    #[cfg(windows)]
    windows::sendinput::emergency_release();
}

// ───────────────────────────── input ─────────────────────────────

#[derive(Debug, Clone, PartialEq)]
// `Report` is produced per HID report; boxing it would heap-allocate on the input hot path (ARCHITECTURE.md §11).
#[allow(clippy::large_enum_variant)]
pub enum InputEvent {
    Report(RawReport),
    DeviceAdded(DeviceInfo),
    DeviceRemoved(DeviceId),
}

/// Stops the source when dropped.
pub trait InputHandle: Send {}

pub trait InputSource: Send {
    /// Spawn the input thread and deliver events to `sink`. Called once.
    fn start(self: Box<Self>, sink: Sender<InputEvent>) -> Result<Box<dyn InputHandle>>;
}

// ───────────────────────────── output ─────────────────────────────

pub trait OutputSink: Send {
    fn send(&mut self, cmds: &[OutputCommand]) -> Result<()>;
    /// Release every button and modifier we injected and still hold.
    fn release_all(&mut self) -> Result<()>;
}

// ───────────────────────────── suppression ─────────────────────────────

/// Which OS-generated (touchpad, non-injected) mouse events to swallow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SuppressPolicy {
    pub pointer_motion: bool,
    pub wheel: bool,
    /// Swallow the OS left-click while the finger is in the bottom-left zone (we emit right-click).
    pub bottom_left_click: bool,
}

impl SuppressPolicy {
    pub fn is_empty(&self) -> bool {
        *self == SuppressPolicy::default()
    }
}

pub trait Suppressor: Send {
    /// Installing/removing the hook is lazy: an empty policy uninstalls it.
    fn set_policy(&mut self, policy: SuppressPolicy) -> Result<()>;
    fn is_active(&self) -> bool;
}

// ───────────────────────────── system settings ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SystemCapabilities {
    pub touchpad_present: bool,
    pub haptics: bool,
    pub click_force: bool,
    pub live_apply: bool,
}

pub trait SystemTouchpad: Send {
    fn capabilities(&self) -> Result<SystemCapabilities>;
    fn read(&self, key: SystemTouchpadKey) -> Result<Option<u32>>;
    /// Apply every key in the plan. Returns keys that need sign-out to take effect.
    fn apply(&mut self, plan: &SystemPlan) -> Result<Vec<SystemTouchpadKey>>;
    /// Delete the value of each key, returning it to "not set". Used for keys that had no value
    /// before MacPadify first wrote them, by restore and by `apply_plan` when a key leaves the
    /// plan. It must not write a default instead.
    fn remove(&mut self, keys: &[SystemTouchpadKey]) -> Result<()>;
}

// ───────────────────────────── lifecycle ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutostartMode {
    Off,
    User,
    /// Elevated logon task (one UAC prompt to install).
    Elevated,
}

pub trait Autostart: Send {
    /// An entry that launches a different executable path reports `Off`, so the agent
    /// re-registers it with the current path (a portable exe that was moved keeps working).
    fn mode(&self) -> Result<AutostartMode>;
    fn set_mode(&mut self, mode: AutostartMode) -> Result<()>;
}

pub trait Elevation: Send {
    fn is_elevated(&self) -> bool;
    /// Start `macpadify.exe --apply-elevation=<on|off>` elevated (UAC) and return.
    fn relaunch_elevated(&self, args: &[&str]) -> Result<()>;
}

pub trait ForegroundApp: Send {
    /// Lower-case executable file name of the foreground window's process.
    fn process_name(&mut self) -> Option<String>;
}

pub trait Displays: Send {
    /// DPI of the monitor under the cursor (96 = 100 %).
    fn dpi_at_cursor(&self) -> f32;
}

/// Everything the shell's hidden window reports: tray menu clicks and session/power changes
/// (`WM_WTSSESSION_CHANGE`, `WM_POWERBROADCAST`, `WM_QUERYENDSESSION`/`WM_ENDSESSION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    OpenSettings,
    TogglePaused,
    Quit,
    /// Lock screen / switch user: release held buttons and reset gestures.
    SessionLocked,
    SessionUnlocked,
    /// Sleep or hibernate: same as locked. Resume re-reads devices (pads re-enumerate).
    Suspend,
    Resume,
    /// Sign-out or shutdown: shut down synchronously before replying to `WM_ENDSESSION`.
    EndSession,
}

pub trait Tray: Send {
    fn show(&mut self, visible: bool) -> Result<()>;
    fn set_paused(&mut self, paused: bool) -> Result<()>;
    fn set_tooltip(&mut self, text: &str) -> Result<()>;
}

pub trait Hotkeys: Send {
    /// Register the global pause hotkey; `None` unregisters.
    fn set_pause_hotkey(&mut self, chord: Option<&KeyChord>) -> Result<()>;
}

pub enum InstanceRole {
    /// We are the agent.
    Primary,
    /// Another agent runs; caller should forward `OpenSettings` over IPC and exit.
    Secondary,
}

pub trait SingleInstance: Send {
    fn claim(&mut self) -> Result<InstanceRole>;
}

/// Everything the agent needs from the OS. `current()` picks the implementation.
pub struct Platform {
    pub input: Box<dyn InputSource>,
    pub output: Box<dyn OutputSink>,
    pub suppressor: Box<dyn Suppressor>,
    pub system_touchpad: Box<dyn SystemTouchpad>,
    pub autostart: Box<dyn Autostart>,
    pub elevation: Box<dyn Elevation>,
    pub foreground: Box<dyn ForegroundApp>,
    pub displays: Box<dyn Displays>,
    pub hotkeys: Box<dyn Hotkeys>,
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
