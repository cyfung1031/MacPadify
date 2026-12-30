//! Main thread: owns settings (single writer), clients, status; routes everything via channels.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender, TrySendError};
use mp_config::{
    normalize, KeyChord, LoadHealth, Loaded, Paths, Settings, SettingsStore, SystemPlan, Warning,
};
use mp_core::{CommandBatch, DeviceId, DeviceInfo, DeviceKey};
use mp_i18n::{tf, Lang};
use mp_ipc::{
    AgentState, AgentStatus, AgentToUi, Capabilities, StartupAction, StartupConflict, UiToAgent,
    PROTOCOL_VERSION,
};
use mp_platform::backoff::Backoff;
use mp_platform::startup::{Conflict, Slot};
use mp_platform::{
    Autostart, AutostartMode, Elevation, HelperExit, Hotkeys, InputSource, OutputSink, Platform,
    SingleInstance, SuppressPolicy, Suppressor, SystemTouchpad, Tray, TrayCommand, TrayState,
};

use crate::autostart::Registration;
use crate::engine_thread::EngineThread;
use crate::handover::{self, Fallback, Handover};
use crate::ipc_server::{Closer, LINGER};
use crate::msg::{AgentMsg, ClientId, EngineCtl, RunMode};
use crate::system::Originals;

/// Bursts of edits (a slider drag) become one disk write.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
/// How long the helper that restarts the agent in the other administrator mode may take to stop
/// this one. After that the change has failed and the settings window shows the old mode again. A
/// helper that ends earlier says so at once (`AgentMsg::HelperEnded`); this is the fallback.
const ADMIN_SWITCH_WAIT: Duration = Duration::from_secs(20);
/// Reported to each settings window that connects while the originals file cannot be used.
const ORIGINALS_ERROR: &str = "err-windows-originals";
/// Per-client outgoing queue. Streaming messages (frames, gestures) are dropped when it is full;
/// a client that cannot take a control message is disconnected and reconnects to a fresh `Welcome`.
pub(crate) const CLIENT_QUEUE: usize = 64;
/// How long a started settings window may take to connect before another may be started. A
/// window that never connects (the process failed) must not block the tray for ever.
const SETTINGS_START_WAIT: Duration = Duration::from_secs(10);
/// How often the output thread retries an injection that failed (a release still owed), while
/// no new output arrives.
const OUTPUT_RETRY: Duration = Duration::from_millis(250);

/// How long the output thread keeps retrying its last release when the agent stops. Windows
/// refuses injection while an elevated window is in front (UIPI); a few seconds gives the user's
/// focus change a chance and stays inside [`SHUTDOWN_BUDGET`].
const FINAL_RELEASE_WAIT: Duration = Duration::from_secs(3);
/// Longest the whole shutdown takes, from one deadline that every step shares. At sign-out Windows
/// waits for the tray window, which waits 5 s for the agent; the rest is margin. Windows' settings
/// come first, because a button is released by the output thread at the same time.
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(4);
/// An input source that ran this long before it ended is started again at once; one that ends
/// sooner is failing, and is started again after a growing delay.
const INPUT_STABLE: Duration = Duration::from_secs(60);
/// The haptic capabilities are read again this long after the touchpads changed, because Windows
/// may report a new touchpad before it has read its features.
const CAPABILITIES_SETTLE: Duration = Duration::from_secs(2);
/// Pause between final release attempts.
const FINAL_RELEASE_STEP: Duration = Duration::from_millis(100);

/// Releases every button and key the sink still holds, retrying every `step` for up to `wait`.
/// Returns whether the release went through; a final failure is logged with what the user can do.
fn final_release(output: &mut dyn OutputSink, wait: Duration, step: Duration) -> bool {
    let deadline = Instant::now() + wait;
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        match output.release_all() {
            Ok(()) => {
                if attempts > 1 {
                    log::info!("final release went through after {attempts} attempts");
                }
                return true;
            }
            Err(e) if Instant::now() + step > deadline => {
                log::error!(
                    "could not release held mouse buttons or keys before exiting ({attempts} \
                     attempts): {e}. If a button or key seems held, press and release it."
                );
                return false;
            }
            Err(_) => std::thread::sleep(step),
        }
    }
}

/// Engine → output thread. Backpressure instead of unbounded growth if `SendInput` stalls.
const OUTPUT_QUEUE: usize = 256;
/// Input → engine thread: about 2 s of reports of one touchpad.
const INPUT_QUEUE: usize = 256;
/// The agent thread's inbox (engine, IPC, tray). Bounded so a stalled agent thread cannot grow
/// memory without limit: the engine thread drops visualizer frames and gesture-log entries when
/// it is full and never blocks on it (what must arrive, it offers again); IPC readers and the tray
/// forwarder wait, which slows their sources. About 1 s of visualizer frames (at most 60 a
/// second). The channel allocates every slot up front, so the size is memory the agent always uses.
const AGENT_QUEUE: usize = 64;

/// How a client's connection ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Goodbye {
    /// What is queued is still sent, and the client gets [`LINGER`] to read it.
    AfterQueue,
    /// The client does not read: its connection is cut, also under a write in progress.
    Now,
}

struct Client {
    tx: Sender<AgentToUi>,
    closer: Closer,
    /// Completed a valid `Hello`, i.e. a settings window. A one-shot `OpenSettings` launcher
    /// never does; a `Quit` launcher does but disconnects at once.
    window: bool,
    session: crate::session::Session,
    frames: bool,
    gestures: bool,
    /// The Try-it sheet is open on this connection; `true` inside when it still performs system
    /// actions. Part of the session, so it ends with the window however that goes away.
    sandbox: Option<bool>,
}

/// What the OS-facing parts should hold for the current settings.
struct Desired {
    plan: SystemPlan,
    autostart: AutostartMode,
    hotkey: Option<KeyChord>,
    tray: bool,
}

/// What was last pushed to the OS, part by part, so an edit only touches the parts it changed
/// (no registry writes or hook reinstalls while a slider is dragged). A part is forgotten before
/// it is changed and recorded only after that succeeded, so after a failure, which may have
/// changed half of it, the next attempt always runs, also when the old value is wanted again.
#[derive(Default)]
struct Applied {
    /// The plan, and whether keys that had left it were restored.
    plan: Option<(SystemPlan, bool)>,
    autostart: Option<AutostartMode>,
    hotkey: Option<Option<KeyChord>>,
    tray: Option<bool>,
    policy: Option<SuppressPolicy>,
    activity: Option<TrayState>,
    /// What the engine was told to do, and the settings it was told to go by.
    mode: Option<RunMode>,
    engine: Option<(Arc<Settings>, Fallback)>,
}

/// The earlier of two wake-up times, or the one that is set; `None` when neither is.
pub(crate) fn next_wake(save_due: Option<Instant>, deadline: Option<Instant>) -> Option<Instant> {
    match (save_due, deadline) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

pub struct App {
    store: SettingsStore,
    originals: Originals,
    settings: Arc<Settings>,
    /// Notes from loading and normalizing the settings.
    warnings: Vec<Warning>,
    /// Notes about settings that are not in effect in Windows (yet), by setting row.
    effect_warnings: BTreeMap<&'static str, &'static str>,
    /// Whether `settings` are the user's own. Nothing outside this process is changed otherwise.
    health: LoadHealth,
    /// Paused from the tray, the hotkey or the settings window. Only means something while
    /// `general.enabled` is on.
    user_paused: bool,
    /// A touchpad could be read since the agent started, so taking gestures from Windows makes
    /// sense. Never reset: touchpads re-enumerate on resume, and that must not write settings.
    pad_seen: bool,
    /// The settings keys of the touchpads connected now, or last while there is none.
    known_pads: Vec<DeviceKey>,
    /// A possible touchpad cannot be read now, also while another one works.
    pad_unreadable: bool,
    /// The helper that changes the administrator mode was started and may stop this agent until
    /// then.
    admin_switch_until: Option<Instant>,
    devices: Vec<DeviceInfo>,
    status: AgentStatus,
    capabilities: Capabilities,
    clients: HashMap<ClientId, Client>,
    /// A settings window was started and has not connected yet, until this instant.
    settings_launch_until: Option<Instant>,
    /// The connected window's answer to the last `Activate`, awaited until its deadline.
    activate: crate::activate::ActivateWait,
    /// Starts a settings window process (`launch_settings_ui`). A field so tests can count.
    launch_settings: fn(),
    /// This agent's own inbox, for threads that wait for something on its behalf.
    inbox: Sender<AgentMsg>,
    engine: Sender<EngineCtl>,
    /// Engine first, then output: joined in that order so the final release-all is sent.
    threads: Vec<JoinHandle<()>>,
    applied: Applied,
    /// Next settings save attempt. Set while settings are not on disk.
    save_due: Option<Instant>,
    save_backoff: Backoff,
    /// Next attempt to apply the side effects that failed last time.
    retry_due: Option<Instant>,
    side_backoff: Backoff,
    system_touchpad: Box<dyn SystemTouchpad>,
    autostart: Box<dyn Autostart>,
    /// Tells this installation's autostart entries from others.
    registration: Registration,
    /// The entry at sign-in the window shows (`status.startup_conflict`), and the last id given.
    startup_conflict: Option<Conflict>,
    startup_conflict_id: u64,
    /// What the user approved, for the next change only.
    approved_startup: Option<Conflict>,
    elevation: Box<dyn Elevation>,
    suppressor: Box<dyn Suppressor>,
    /// The mouse hook could not be installed, so what needs it is left to Windows until it can.
    hook_failed: bool,
    /// Where Windows' touchpad settings are not as planned (yet).
    handover: Handover,
    hotkeys: Box<dyn Hotkeys>,
    tray: Box<dyn Tray>,
    input_source: Box<dyn InputSource>,
    input: Option<Box<dyn mp_platform::InputHandle>>,
    /// When the input source was started last.
    input_started: Instant,
    /// Next attempt to start the input source again after it ended by itself.
    input_due: Option<Instant>,
    input_backoff: Backoff,
    /// The input source could not be kept running, so Windows has its gestures back until a
    /// touchpad is heard again.
    input_lost: bool,
    /// When the haptic capabilities are read again.
    capabilities_due: Option<Instant>,
    /// Where recordings and logs are written (`Paths::recordings`, `Paths::logs`).
    recordings_dir: std::path::PathBuf,
    logs_dir: std::path::PathBuf,
    /// The recording in progress (`Record`).
    recording: Option<crate::recorder::Recorder>,
    /// Windows is signing the user out or shutting down.
    session_ending: bool,
    /// Holds the single-instance mutex for the life of the process.
    _instance: Box<dyn SingleInstance>,
}

/// What this agent can do whatever the touchpad is.
const BASE_CAPABILITIES: Capabilities = Capabilities {
    haptics: false,
    click_force: false,
    live_system_settings: false,
    record_device: true,
};

/// What the touchpads support now, or `None` when Windows did not say.
fn read_capabilities(touchpad: &dyn SystemTouchpad) -> Option<Capabilities> {
    match touchpad.capabilities() {
        Ok(c) => Some(Capabilities {
            haptics: c.haptics,
            click_force: c.click_force,
            live_system_settings: c.live_apply,
            ..BASE_CAPABILITIES
        }),
        Err(e) => {
            log::warn!("the touchpad's capabilities cannot be read: {e}");
            None
        }
    }
}

/// Who should have the gestures both Windows and MacPadify can perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ownership {
    /// No touchpad was read yet: nothing is taken, and what an earlier run took is left.
    Undecided,
    MacPadify,
    /// MacPadify hears no touchpad it may act on, so Windows gets them back.
    Windows,
}

/// There is a settings file, but it could not be used.
fn is_held(health: LoadHealth) -> bool {
    !health.intent_known() && health != LoadHealth::FirstRun
}

impl App {
    /// Wire every thread (ARCHITECTURE.md §2). The caller has already claimed the instance.
    /// Returns the app and the channel it drains.
    ///
    /// `recovery` is where the original Windows settings are saved: the data folder, or a
    /// separate folder for a mock run, which must never touch the real file.
    pub fn start(
        platform: Platform,
        paths: Paths,
        recovery: &Paths,
    ) -> Result<(App, Receiver<AgentMsg>), String> {
        let Platform {
            input: mut input_source,
            mut output,
            suppressor,
            system_touchpad,
            autostart,
            elevation,
            foreground,
            displays,
            keys,
            hotkeys,
            instance,
            tray_factory,
        } = platform;

        let store = SettingsStore::new(paths.settings());
        // Content and I/O problems come back as defaults plus warnings, so a read-only or broken
        // data folder never stops gestures (docs/SETTINGS_SPEC.md §10).
        let Loaded {
            settings,
            warnings,
            health,
        } = store.load_checked();
        let settings = Arc::new(settings);
        let paused = !settings.general.enabled || !health.intent_known();
        let (agent_tx, agent_rx) = bounded::<AgentMsg>(AGENT_QUEUE);

        // output thread: ends (after releasing every button) when the engine thread drops its sender
        let (out_tx, out_rx) = bounded::<CommandBatch>(OUTPUT_QUEUE);
        let output_thread = std::thread::Builder::new()
            .name("output".into())
            .spawn(move || {
                mp_platform::perf::boost_current_thread();
                // SendInput fails for every batch while an elevated window is in front (UIPI),
                // so a run of failures is logged at powers of two, not hundreds of times a second.
                // After a failure the sink may still owe a button or key release, which it
                // sends again before its next batch; with no gesture coming, an empty batch
                // every OUTPUT_RETRY carries the retry, so nothing stays pressed.
                let mut failures = 0u32;
                loop {
                    let cmds = if failures == 0 {
                        match out_rx.recv() {
                            Ok(cmds) => cmds,
                            Err(_) => break,
                        }
                    } else {
                        match out_rx.recv_timeout(OUTPUT_RETRY) {
                            Ok(cmds) => cmds,
                            Err(RecvTimeoutError::Timeout) => CommandBatch::new(),
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    };
                    match output.send(&cmds) {
                        Ok(()) => failures = 0,
                        Err(e) => {
                            failures = failures.saturating_add(1);
                            if failures.is_power_of_two() {
                                log::warn!("output failed ({failures} in a row): {e}");
                            }
                        }
                    }
                }
                final_release(output.as_mut(), FINAL_RELEASE_WAIT, FINAL_RELEASE_STEP);
            })
            .map_err(|e| e.to_string())?;

        // input + engine threads
        let (in_tx, in_rx) = bounded(INPUT_QUEUE);
        let input_handle = input_source.start(in_tx).map_err(|e| e.to_string())?;
        let (ctl_tx, ctl_rx) = unbounded();
        let engine_thread = EngineThread::spawn(
            settings.clone(),
            if paused { RunMode::Off } else { RunMode::Full },
            in_rx,
            ctl_rx,
            out_tx,
            agent_tx.clone(),
            crate::engine_thread::Sensors {
                foreground,
                displays,
                keys,
                shell: mp_platform::shell(),
            },
        );

        // ipc + tray
        crate::ipc_server::spawn(agent_tx.clone()).map_err(|e| format!("ipc: {e}"))?;
        let (tray_tx, tray_rx) = unbounded::<TrayCommand>();
        let tray = tray_factory(tray_tx).map_err(|e| e.to_string())?;
        let inbox = agent_tx.clone();
        let fwd = agent_tx;
        std::thread::spawn(move || {
            for c in tray_rx {
                if fwd.send(AgentMsg::Tray(c)).is_err() {
                    break;
                }
            }
        });

        let capabilities = read_capabilities(system_touchpad.as_ref()).unwrap_or(BASE_CAPABILITIES);
        let status = AgentStatus {
            paused,
            elevated: elevation.is_elevated(),
            version: env!("CARGO_PKG_VERSION").into(),
            settings_held: is_held(health),
            setup_pending: health == LoadHealth::FirstRun,
            ..AgentStatus::default()
        };
        let mut app = App {
            store,
            recordings_dir: paths.recordings(),
            logs_dir: paths.logs(),
            recording: None,
            originals: Originals::load(recovery),
            settings,
            warnings,
            effect_warnings: BTreeMap::new(),
            health,
            user_paused: false,
            pad_seen: false,
            known_pads: Vec::new(),
            pad_unreadable: false,
            admin_switch_until: None,
            devices: Vec::new(),
            status,
            capabilities,
            clients: HashMap::new(),
            settings_launch_until: None,
            activate: Default::default(),
            launch_settings: crate::launch_settings_ui,
            inbox,
            engine: ctl_tx,
            threads: vec![engine_thread, output_thread],
            applied: Applied::default(),
            save_due: None,
            save_backoff: Backoff::default(),
            retry_due: None,
            side_backoff: Backoff::default(),
            system_touchpad,
            autostart,
            registration: Registration::new(recovery),
            startup_conflict: None,
            startup_conflict_id: 0,
            approved_startup: None,
            elevation,
            suppressor,
            hook_failed: false,
            handover: Handover::default(),
            hotkeys,
            tray,
            input_source,
            input: Some(input_handle),
            input_started: Instant::now(),
            input_due: None,
            input_backoff: Backoff::default(),
            input_lost: false,
            capabilities_due: None,
            session_ending: false,
            _instance: instance,
        };
        app.apply_side_effects();
        Ok((app, agent_rx))
    }

    pub fn run(mut self, rx: Receiver<AgentMsg>) {
        while self.turn(&rx) {}
        let ending = self.session_ending;
        self.shutdown(ending);
    }

    /// Runs what is due, then handles at most one message, waiting for it until the next due
    /// time. A steady stream of messages therefore cannot hold back a save, a retry or the end of
    /// a recording. Returns false when the agent should quit.
    fn turn(&mut self, rx: &Receiver<AgentMsg>) -> bool {
        let now = Instant::now();
        if self.wake_at().is_some_and(|due| due <= now) {
            self.tick(now);
        }
        let msg = match self.wake_at() {
            Some(due) => match rx.recv_deadline(due) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => return true,
                Err(RecvTimeoutError::Disconnected) => return false,
            },
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => return false,
            },
        };
        self.on_msg(msg)
    }

    /// Returns false when the agent should quit.
    fn on_msg(&mut self, msg: AgentMsg) -> bool {
        match msg {
            AgentMsg::ClientConnected { client, tx, closer } => {
                self.clients.insert(
                    client,
                    Client {
                        tx,
                        closer,
                        window: false,
                        session: crate::session::Session::default(),
                        frames: false,
                        gestures: false,
                        sandbox: None,
                    },
                );
            }
            AgentMsg::ClientGone { client } => self.remove_client(client, Goodbye::AfterQueue),
            AgentMsg::Ui { client, msg } => return self.on_ui(client, msg),
            AgentMsg::Tray(cmd) => return self.on_tray(cmd),
            AgentMsg::Devices(devices) => {
                self.status.touchpad_present = !devices.is_empty();
                self.status.touchpad_unavailable = self.pad_unreadable && devices.is_empty();
                self.devices = devices.clone();
                let before = self.ownership();
                if !devices.is_empty() {
                    self.known_pads = devices.iter().map(|d| d.key.clone()).collect();
                    self.pad_seen = true;
                    self.input_lost = false;
                }
                self.broadcast(|_| {
                    Some(AgentToUi::Devices {
                        devices: devices.clone(),
                    })
                });
                self.broadcast_status();
                if !devices.is_empty() {
                    self.capabilities_due = Some(Instant::now() + CAPABILITIES_SETTLE);
                }
                if (!devices.is_empty() && self.refresh_capabilities())
                    || self.ownership() != before
                {
                    self.apply_and_report();
                }
                // Last: a status after the result would replace it in the window's status line.
                self.stop_recording_of_a_lost_touchpad();
            }
            AgentMsg::DeviceUnavailable(now) => {
                self.pad_unreadable = now;
                self.show_unreadable();
            }
            AgentMsg::InputStopped => self.on_input_stopped(Instant::now()),
            AgentMsg::Frame(frame) => self.broadcast(|c| {
                c.frames.then(|| AgentToUi::Frame {
                    frame: frame.clone(),
                })
            }),
            AgentMsg::Gesture(entry) => self.broadcast(|c| {
                c.gestures.then(|| AgentToUi::Gesture {
                    entry: entry.clone(),
                })
            }),
            AgentMsg::EnginePanicked(detail) => self.broadcast(|_| {
                Some(AgentToUi::Error {
                    message_id: "err-engine-recovered".into(),
                    detail: detail.clone(),
                })
            }),
            AgentMsg::HelperEnded { switch, code } => self.on_helper_ended(switch, code),
        }
        true
    }

    fn on_tray(&mut self, cmd: TrayCommand) -> bool {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePaused => self.set_paused(!self.user_paused),
            TrayCommand::Quit => return false,
            TrayCommand::EndSession => {
                self.session_ending = true;
                return false;
            }
            // Nothing may stay pressed across a lock screen or sleep; pads re-enumerate on resume.
            TrayCommand::SessionLocked | TrayCommand::Suspend | TrayCommand::Resume => {
                let _ = self.engine.send(EngineCtl::Reset);
            }
            TrayCommand::SessionUnlocked => {}
        }
        true
    }

    /// The input source ended although nobody stopped it. After a long healthy run it is started
    /// again at once; one that keeps ending is given growing pauses.
    fn on_input_stopped(&mut self, now: Instant) {
        log::warn!("touchpad input stopped; starting it again");
        // Joins the ended thread, which has let go of the device by now.
        self.input = None;
        if now.saturating_duration_since(self.input_started) >= INPUT_STABLE {
            self.input_backoff.reset();
            self.restart_input(now);
        } else {
            self.lose_input(now);
        }
    }

    /// Starts the input source again. The engine hears the touchpads from it afresh.
    fn restart_input(&mut self, now: Instant) {
        let (tx, rx) = bounded(INPUT_QUEUE);
        self.input_due = None;
        self.input_started = now;
        match self.input_source.start(tx) {
            Ok(handle) => {
                log::info!("touchpad input runs again");
                self.input = Some(handle);
                let _ = self.engine.send(EngineCtl::Input(rx));
                // A source that has something to say about an unreadable touchpad says so again.
                self.pad_unreadable = false;
                self.show_unreadable();
            }
            Err(e) => {
                log::error!("touchpad input could not be started: {e}");
                self.lose_input(now);
            }
        }
    }

    /// No touchpad is heard for a while: Windows gets its gestures back, the window says that the
    /// touchpad cannot be read, and the source is started again later.
    fn lose_input(&mut self, now: Instant) {
        self.input_due = Some(now + self.input_backoff.next_delay());
        self.input_lost = true;
        self.pad_unreadable = true;
        self.show_unreadable();
        self.apply_and_report();
    }

    /// Updates `status.touchpad_unavailable`: a possible touchpad cannot be read and none works.
    fn show_unreadable(&mut self) {
        let now = self.pad_unreadable && self.devices.is_empty();
        if self.status.touchpad_unavailable != now {
            self.status.touchpad_unavailable = now;
            self.broadcast_status();
        }
    }

    /// Reads what the touchpads support, and tells the windows when it changed. Returns whether it
    /// did.
    fn refresh_capabilities(&mut self) -> bool {
        let Some(now) = read_capabilities(self.system_touchpad.as_ref()) else {
            return false;
        };
        if now == self.capabilities {
            return false;
        }
        self.capabilities = now;
        self.broadcast(|_| Some(AgentToUi::Capabilities { capabilities: now }));
        true
    }

    /// See [`Ownership`]. Touchpads that are merely away (they re-enumerate on resume) change
    /// nothing: the ones seen last count.
    fn ownership(&self) -> Ownership {
        let on = |key: &DeviceKey| self.settings.devices.get(key).is_none_or(|o| o.enabled);
        if self.input_lost {
            Ownership::Windows
        } else if !self.pad_seen {
            Ownership::Undecided
        } else if self.known_pads.is_empty() || self.known_pads.iter().any(on) {
            Ownership::MacPadify
        } else {
            Ownership::Windows
        }
    }

    /// Returns false when the agent should quit.
    fn on_ui(&mut self, client: ClientId, msg: UiToAgent) -> bool {
        let gate = self
            .clients
            .get(&client)
            .map(|c| c.session.admit(&msg))
            .unwrap_or(crate::session::Gate::NeedsHello);
        if gate == crate::session::Gate::NeedsHello {
            log::warn!("ipc client {client}: {msg:?} before a valid Hello, refused");
            self.send(
                client,
                AgentToUi::Error {
                    message_id: "err-protocol-mismatch".into(),
                    detail: "Hello with a matching protocol version required".into(),
                },
            );
            return true;
        }
        match msg {
            UiToAgent::Hello { protocol, window } => {
                let ok = self
                    .clients
                    .get_mut(&client)
                    .is_some_and(|c| c.session.hello(protocol));
                if ok && window {
                    if let Some(open) = self.window_except(Some(client)) {
                        self.refuse_second_window(client, open);
                        return true;
                    }
                }
                if let Some(c) = self.clients.get_mut(&client) {
                    c.window = ok && window;
                }
                if ok && window {
                    self.settings_launch_until = None;
                }
                let reply = if ok {
                    AgentToUi::Welcome {
                        protocol: PROTOCOL_VERSION,
                        state: Box::new(self.state()),
                    }
                } else {
                    AgentToUi::Error {
                        message_id: "err-protocol-mismatch".into(),
                        detail: format!("agent {PROTOCOL_VERSION}, ui {protocol}"),
                    }
                };
                self.send(client, reply);
                if ok {
                    self.report_originals_problem(client);
                }
            }
            UiToAgent::SetSettings { settings, seq } => {
                if self.health.intent_known() {
                    self.set_settings(*settings, seq);
                } else {
                    // Saving would replace a file the user has not seen; answered with the
                    // settings in effect, so the window shows them again.
                    log::warn!("settings edit refused: {:?}", self.health);
                    self.broadcast_settings(seq);
                }
            }
            UiToAgent::RetrySettings => {
                if is_held(self.health) {
                    let loaded = self.store.load_checked();
                    self.adopt(loaded);
                }
            }
            UiToAgent::ResetSettings => {
                if is_held(self.health) {
                    match self.store.reset() {
                        Ok(loaded) => self.adopt(loaded),
                        Err(e) => self.send(
                            client,
                            AgentToUi::Error {
                                message_id: "err-settings-save".into(),
                                detail: e.to_string(),
                            },
                        ),
                    }
                }
            }
            UiToAgent::ChooseSetup { preset, mac_feel } => {
                if self.health == LoadHealth::FirstRun {
                    log::info!("first start: the user chose {preset:?}, Mac feel {mac_feel}");
                    let mut settings = (*self.settings).clone();
                    preset.choose(mac_feel, &mut settings);
                    self.save_due = Some(Instant::now());
                    self.adopt(Loaded {
                        settings,
                        warnings: Vec::new(),
                        health: LoadHealth::Good,
                    });
                }
            }
            UiToAgent::ClaimAutostart { id } => {
                let shown = self.status.startup_conflict.as_ref();
                if shown.is_some_and(|c| c.id == id) && self.health.intent_known() {
                    self.approved_startup = self.startup_conflict.clone();
                    self.applied.autostart = None;
                    self.apply_and_report();
                }
            }
            UiToAgent::SubscribeFrames { enabled } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.frames = enabled;
                }
                self.update_tees();
            }
            UiToAgent::SubscribeGestures { enabled } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.gestures = enabled;
                }
                self.update_tees();
            }
            UiToAgent::SetSandbox {
                enabled,
                perform_system_actions,
            } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.sandbox = enabled.then_some(perform_system_actions);
                }
                self.update_tees();
            }
            UiToAgent::SetPaused { paused } => self.set_paused(paused),
            UiToAgent::SetWorkWithAdminApps { enabled } => self.set_admin_mode(client, enabled),
            UiToAgent::Record {
                enabled: true,
                note,
                device,
            } => self.start_recording(client, note, device),
            UiToAgent::Record { enabled: false, .. } => self.stop_recording(),
            UiToAgent::OpenLogsFolder => {
                if let Err(e) = mp_platform::open_folder(&self.logs_dir) {
                    self.send(
                        client,
                        AgentToUi::Error {
                            message_id: "err-open-folder".into(),
                            detail: e.to_string(),
                        },
                    );
                }
            }
            UiToAgent::OpenSettings => self.open_settings(),
            UiToAgent::Activated { token } => {
                if !self.activate.on_activated(client, token) {
                    log::debug!("ipc client {client}: an answer to no awaited Activate ignored");
                }
            }
            UiToAgent::Quit => {
                // The helper that asks for this while the administrator mode is changed goes on
                // from the settings file. Without the last edits in it, this agent stays, the helper
                // gives up and nothing has changed.
                if self.admin_switch_until.is_some() && self.flush_save().is_err() {
                    log::error!("not quitting for the administrator mode: settings are not saved");
                    return true;
                }
                return false;
            }
        }
        true
    }

    /// One settings window at a time: focus the connected one. Otherwise start one, unless a start
    /// is still waiting to connect; a second process would be refused and would only steal focus.
    pub(crate) fn open_settings(&mut self) {
        let now = Instant::now();
        if let Some(open) = self.window_except(None) {
            self.ask_window(open, now);
            return;
        }
        self.start_settings_window(now);
    }

    /// Asks the connected window to show itself and waits for its answer (`activate.rs`). A wait
    /// already running is kept: a second request while waiting sends nothing.
    fn ask_window(&mut self, open: ClientId, now: Instant) {
        if let Some(token) = self.activate.on_open(open, now) {
            mp_platform::allow_foreground_handoff();
            self.send(open, AgentToUi::Activate { token });
        }
    }

    /// Starts a settings window process, unless one is still waiting to connect.
    fn start_settings_window(&mut self, now: Instant) {
        if self.settings_launch_until.is_some_and(|until| now < until) {
            log::info!("a settings window is already starting");
            return;
        }
        self.settings_launch_until = Some(now + SETTINGS_START_WAIT);
        mp_platform::allow_foreground_handoff();
        (self.launch_settings)();
    }

    /// When the run loop must wake without a message: the debounced save, the retry of a failed
    /// side effect, or the window's answer deadline, whichever is first.
    fn wake_at(&self) -> Option<Instant> {
        let recording_end = self
            .recording
            .as_ref()
            .map(|r| r.started() + crate::recorder::MAX_RECORDING);
        next_wake(
            next_wake(
                next_wake(self.save_due, self.retry_due),
                self.activate.deadline(),
            ),
            next_wake(
                next_wake(recording_end, self.admin_switch_until),
                next_wake(self.input_due, self.capabilities_due),
            ),
        )
    }

    /// Time has passed: flushes a due save, retries a due side effect (a failed attempt schedules
    /// the next one), and drops a window whose answer is overdue and starts a fresh one in its
    /// place (exactly once per overdue `Activate`).
    fn tick(&mut self, now: Instant) {
        if self.save_due.is_some_and(|due| due <= now) {
            let _ = self.flush_save();
        }
        if self.recording.as_ref().is_some_and(|r| r.expired(now)) {
            log::info!("recording reached its time limit");
            self.stop_recording();
        }
        if self.input_due.is_some_and(|due| due <= now) {
            self.restart_input(now);
        }
        if self.capabilities_due.is_some_and(|due| due <= now) {
            self.capabilities_due = None;
            if self.refresh_capabilities() {
                self.apply_and_report();
            }
        }
        if self.retry_due.is_some_and(|due| due <= now) {
            self.apply_and_report();
        }
        if self.admin_switch_until.is_some_and(|due| due <= now) {
            log::warn!("the administrator mode did not change: this agent was not replaced");
            self.admin_switch_until = None;
            self.broadcast_settings(None);
        }
        if let Some(client) = self.activate.on_tick(now) {
            log::warn!(
                "ipc client {client}: the settings window did not answer in time; replacing it"
            );
            // The error is queued before the removal, so the writer sends it, then closes the
            // connection; the window then exits on it (`ipc_client.rs`, UI_DESIGN.md §7).
            self.send(
                client,
                AgentToUi::Error {
                    message_id: mp_ipc::protocol::ERR_SETTINGS_UNRESPONSIVE.into(),
                    detail: "the settings window did not respond".into(),
                },
            );
            self.remove_client(client, Goodbye::AfterQueue);
            self.start_settings_window(now);
        }
    }

    /// The connected settings window, other than `except`.
    fn window_except(&self, except: Option<ClientId>) -> Option<ClientId> {
        self.clients
            .iter()
            .find(|(id, c)| c.window && Some(**id) != except)
            .map(|(id, _)| *id)
    }

    /// A second settings window is refused: it gets an error, its connection is dropped, and the
    /// window already open is brought to the front. The queued error is still sent before the
    /// connection closes, because the writer drains its queue after the client is removed.
    fn refuse_second_window(&mut self, client: ClientId, open: ClientId) {
        log::info!("ipc client {client}: a settings window is already open; refused");
        self.send(
            client,
            AgentToUi::Error {
                message_id: "err-settings-open".into(),
                detail: "a settings window is already open".into(),
            },
        );
        self.remove_client(client, Goodbye::AfterQueue);
        self.ask_window(open, Instant::now());
    }

    /// `seq` is the sender's correlation id. It is echoed to every client, because the reply is
    /// broadcast: each window matches `reply_to` against its own edits (UI_DESIGN.md §7).
    fn set_settings(&mut self, mut s: Settings, seq: Option<u64>) {
        // Changed only by a restart into the other mode (`set_admin_mode`).
        s.general.work_with_admin_apps = self.settings.general.work_with_admin_apps;
        // A chord that cannot be a hotkey does not cost the user the one that works.
        let mut refused_hotkey = false;
        if let Some(chord) = &s.general.pause_hotkey {
            let text = chord.0.trim();
            let cleared = text.is_empty() || text.eq_ignore_ascii_case("none");
            if !cleared && KeyChord::new(text).parse_hotkey().is_err() {
                s.general.pause_hotkey = self.settings.general.pause_hotkey.clone();
                refused_hotkey = true;
            }
        }
        self.warnings = normalize(&mut s);
        if refused_hotkey {
            self.warnings.push(Warning {
                key: "general.pause_hotkey".into(),
                message_id: "warn-hotkey-invalid".into(),
            });
        }
        self.settings = Arc::new(s);
        self.save_due = Some(Instant::now() + SAVE_DEBOUNCE);
        self.apply_side_effects();
        self.broadcast_settings(seq);
    }

    /// Tells every window the settings and notes in effect. `reply_to` is the edit this answers.
    fn broadcast_settings(&mut self, reply_to: Option<u64>) {
        let settings = Box::new((*self.settings).clone());
        let warnings = self.all_warnings();
        self.broadcast(|_| {
            Some(AgentToUi::SettingsApplied {
                settings: settings.clone(),
                warnings: warnings.clone(),
                reply_to,
            })
        });
    }

    /// The notes about the settings themselves, then those about their effect on Windows.
    fn all_warnings(&self) -> Vec<Warning> {
        let effects = self.effect_warnings.iter().map(|(key, id)| Warning {
            key: (*key).into(),
            message_id: (*id).into(),
        });
        self.warnings.iter().cloned().chain(effects).collect()
    }

    /// Takes over settings read or reset after a failed load, or chosen at the first start.
    fn adopt(&mut self, loaded: Loaded) {
        self.settings = Arc::new(loaded.settings);
        self.warnings = loaded.warnings;
        self.health = loaded.health;
        self.status.settings_held = is_held(self.health);
        self.status.setup_pending = self.health == LoadHealth::FirstRun;
        self.apply_side_effects();
        // The window shows new settings only when none are held, and its status line needs both.
        self.broadcast_status();
        self.broadcast_settings(None);
        self.broadcast_status();
    }

    /// Restarts the agent with or without administrator rights. The helper started here stops
    /// this agent, saves the new mode and starts the next one (`elevate.rs`), so nothing is
    /// recorded here: if the user cancels the prompt, the old mode is still true.
    fn set_admin_mode(&mut self, client: ClientId, enabled: bool) {
        if self.admin_switch_until.is_some() {
            log::info!("the administrator mode is already being changed");
            return;
        }
        let current = self.settings.general.work_with_admin_apps && self.status.elevated;
        let refused = if !self.health.intent_known() {
            Some("the settings file could not be used".to_owned())
        } else if enabled == current && enabled == self.settings.general.work_with_admin_apps {
            self.broadcast_settings(None);
            return;
        } else if !enabled
            && !self.status.elevated
            && matches!(
                self.registration.owns_task(self.autostart.as_ref()),
                Ok(false)
            )
        {
            // The mode is not in effect: no elevated agent, and no logon task, also none from before
            // MacPadify was moved. Only the setting is left to change. A helper could be refused (`elevate::check_user`), for ever.
            let mut s = (*self.settings).clone();
            s.general.work_with_admin_apps = false;
            self.settings = Arc::new(s);
            self.save_due = Some(Instant::now());
            let _ = self.flush_save();
            self.apply_side_effects();
            self.broadcast_settings(None);
            return;
        } else {
            let mode = if enabled {
                "--apply-elevation=on"
            } else {
                "--apply-elevation=off"
            };
            // The helper goes on from the file, so it must hold everything up to now.
            self.flush_save()
                .and_then(|()| {
                    // The prompt may be answered with another account. The helper then runs as
                    // that one, and must find out before it changes anything.
                    let user = self.elevation.user_sid().map_err(|e| e.to_string())?;
                    let started = self
                        .elevation
                        .relaunch_elevated(&[mode, &format!("--for-user={user}")]);
                    let exit = started.map_err(|e| e.to_string())?;
                    let switch = Instant::now() + ADMIN_SWITCH_WAIT;
                    self.admin_switch_until = Some(switch);
                    self.watch_helper(switch, exit);
                    Ok(())
                })
                .err()
        };
        match refused {
            None => {}
            Some(detail) => {
                log::warn!("the administrator mode was not changed: {detail}");
                self.send(
                    client,
                    AgentToUi::Error {
                        message_id: "err-elevation".into(),
                        detail,
                    },
                );
                // Puts the switch in the window back.
                self.broadcast_settings(None);
            }
        }
    }

    /// Reports the end of the helper to this agent's inbox. Without an answer the switch goes back
    /// after `ADMIN_SWITCH_WAIT`.
    fn watch_helper(&self, switch: Instant, exit: HelperExit) {
        let inbox = self.inbox.clone();
        let spawned = std::thread::Builder::new()
            .name("helper-exit".into())
            .spawn(move || match exit() {
                Ok(code) => {
                    let _ = inbox.send(AgentMsg::HelperEnded { switch, code });
                }
                Err(e) => log::warn!("cannot tell how the administrator mode helper ends: {e}"),
            });
        if let Err(e) = spawned {
            log::warn!("cannot watch the administrator mode helper: {e}");
        }
    }

    /// The helper ended and this agent still runs. After a failure the switch goes back now. A
    /// helper that succeeded has stopped this agent, so its `Quit` is on the way.
    fn on_helper_ended(&mut self, switch: Instant, code: u32) {
        let Some(detail) = crate::elevate::helper_failure(code) else {
            return;
        };
        // The only trace of a refusal: the helper must not write a log as another user.
        log::warn!("the administrator mode was not changed: {detail}");
        if self.admin_switch_until != Some(switch) {
            // Too late (its message stayed open): the switch went back, or is being tried again.
            return;
        }
        self.admin_switch_until = None;
        self.broadcast(|_| {
            Some(AgentToUi::Error {
                message_id: "err-elevation".into(),
                detail: detail.clone(),
            })
        });
        // Puts the switch in the windows back.
        self.broadcast_settings(None);
    }

    /// Save the settings if they are pending. A failed save stays pending and is retried after
    /// a delay; shutdown makes one more attempt regardless of the delay. `Ok` means that the file
    /// holds the settings in effect.
    fn flush_save(&mut self) -> Result<(), String> {
        if self.save_due.take().is_none() {
            return Ok(());
        }
        match self.store.save(&self.settings) {
            Ok(()) => {
                self.save_backoff.reset();
                Ok(())
            }
            Err(e) => {
                let delay = self.save_backoff.next_delay();
                log::error!("saving settings failed (retrying in {delay:?}): {e}");
                self.save_due = Some(Instant::now() + delay);
                let detail = e.to_string();
                self.broadcast(|_| {
                    Some(AgentToUi::Error {
                        message_id: "err-settings-save".into(),
                        detail: detail.clone(),
                    })
                });
                Err(detail)
            }
        }
    }

    /// Tell a settings window that connected while the originals file is damaged.
    fn report_originals_problem(&mut self, client: ClientId) {
        if let Some(reason) = self.originals.blocked().map(str::to_owned) {
            self.send(
                client,
                AgentToUi::Error {
                    message_id: ORIGINALS_ERROR.into(),
                    detail: reason,
                },
            );
        }
    }

    /// [`App::apply_side_effects`], telling the windows when the notes about it changed.
    fn apply_and_report(&mut self) {
        let before = self.effect_warnings.clone();
        self.apply_side_effects();
        if self.effect_warnings != before {
            self.broadcast_settings(None);
        }
    }

    /// Push settings into the OS-facing pieces, only where they changed. Failures are logged and
    /// noted under their setting, never fatal. The first call always runs (it also repairs a moved
    /// portable exe's autostart). While the settings are only a stand-in, nothing outside this
    /// process is changed.
    fn apply_side_effects(&mut self) {
        // `MACPADIFY_LOG` in the environment wins, so a level set for a bug report sticks.
        if std::env::var_os("MACPADIFY_LOG").is_none() {
            log::set_max_level(crate::level_filter(self.settings.general.log_level));
        }
        // The tray menu, and the entry at sign-in below, are text.
        let language = &self.settings.general.language;
        mp_i18n::set_language(Lang::resolve(language, &mp_platform::ui_language()));
        let ownership = self.ownership();
        let owned = ownership == Ownership::MacPadify;
        // First, because without the hook MacPadify can take over less. As after the last attempt:
        // what Windows still did then is not held back while this one runs.
        let mut policy = SuppressPolicy::default();
        if owned {
            policy = crate::suppress_policy(&self.handover.leave((*self.settings).clone()));
            if policy.is_empty() {
                policy = crate::suppress_policy(&self.settings);
            }
        }
        policy.wheel |= self.handover.scrolls();
        let mut failed = !self.apply_policy(policy);
        let mut effective = crate::effective_settings(&self.settings, self.hook_failed);
        let g = &self.settings.general;
        let plan = SystemPlan::from_settings(&effective)
            .without_unsupported(self.capabilities.haptics, self.capabilities.click_force);
        let want = Desired {
            plan: if owned {
                plan
            } else {
                plan.without_gesture_ownership(&effective)
            },
            autostart: match (g.launch_at_login, g.work_with_admin_apps) {
                (false, _) => AutostartMode::Off,
                (true, false) => AutostartMode::User,
                (true, true) => AutostartMode::Elevated,
            },
            hotkey: g.pause_hotkey.clone(),
            tray: g.show_tray_icon,
        };
        // Before a touchpad was seen the plan is incomplete: a key an earlier run still holds is
        // not leaving it, unless MacPadify is off.
        // A group of features left to Windows needs Windows' settings back, or nobody does it.
        let restore_removed = if g.enabled {
            ownership != Ownership::Undecided
                && (g.restore_windows_gestures_on_exit
                    || self.settings.leaves_features_to_windows())
        } else {
            g.restore_windows_gestures_on_exit
        };
        let admin_pending = g.work_with_admin_apps && !self.status.elevated;
        self.effect_warnings.clear();
        self.effect_warnings.extend(self.hook_warnings());
        self.handover = Handover::default();
        if self.health.intent_known() {
            if admin_pending {
                self.effect_warnings
                    .insert("general.work_with_admin_apps", "warn-admin-not-running");
            } else if self.status.elevated && !g.work_with_admin_apps {
                self.effect_warnings
                    .insert("general.work_with_admin_apps", "warn-admin-still-running");
            }
            failed |= !self.apply_windows_plan(want.plan.clone(), restore_removed);
            let placed = self.applied.plan.is_some();
            if !placed || self.originals.needs_signout() {
                // Who does what goes by Windows as it is.
                self.handover = Handover::find(
                    &want.plan,
                    placed,
                    restore_removed,
                    !self.hook_failed,
                    &mut self.originals,
                    self.system_touchpad.as_ref(),
                );
            }
            if self.originals.needs_signout() {
                let note = if self.handover.needs_basics() {
                    "warn-windows-signout-basics"
                } else {
                    "warn-windows-signout"
                };
                self.effect_warnings
                    .entry("general.manage_windows_gestures")
                    .or_insert(note);
            }
            failed |= !self.apply_autostart(want.autostart);
            failed |= !self.apply_hotkey(want.hotkey);
        }
        if self.applied.tray != Some(want.tray) {
            self.applied.tray = None;
            match self.tray.show(want.tray) {
                Ok(()) => self.applied.tray = Some(want.tray),
                Err(e) => {
                    log::warn!("tray: {e}");
                    failed = true;
                }
            }
        }
        let fallback = self.handover.fallback();
        effective = self.handover.leave(effective);
        let needs_basics = self.handover.needs_basics();
        if needs_basics {
            if !effective.general.enabled || ownership == Ownership::Windows {
                effective = handover::nothing_of(&effective);
            }
            effective = self.handover.keep_up(effective);
        }
        if !self.hook_failed {
            // The hook holds back what the engine does, and nothing that is left to Windows.
            let policy = if owned || needs_basics {
                crate::suppress_policy(&effective)
            } else {
                SuppressPolicy::default()
            };
            failed |= !self.apply_policy(policy);
        }
        let told = self.applied.engine.as_ref();
        if told.is_none_or(|(s, f)| **s != effective || *f != fallback) {
            let effective = Arc::new(effective);
            let ctl = EngineCtl::Settings(effective.clone(), fallback);
            let _ = self.engine.send(ctl);
            self.applied.engine = Some((effective, fallback));
        }
        if failed {
            let delay = self.side_backoff.next_delay();
            self.retry_due = Some(Instant::now() + delay);
        } else {
            self.retry_due = None;
            self.side_backoff.reset();
        }
        self.update_activity();
    }

    /// Returns false when it has to be tried again. Until then `hook_failed` says that Windows
    /// keeps what needed the hook.
    fn apply_policy(&mut self, want: SuppressPolicy) -> bool {
        if self.applied.policy == Some(want) {
            return true;
        }
        self.applied.policy = None;
        let result = self.suppressor.set_policy(want);
        self.hook_failed = result.is_err();
        self.status.hook_active = self.suppressor.is_active();
        match result {
            Ok(()) => {
                self.applied.policy = Some(want);
                true
            }
            Err(e) => {
                log::warn!("suppressor: {e}; Windows keeps the pointer, scrolling and clicks");
                // Nothing may be held back that MacPadify does not do.
                let _ = self.suppressor.set_policy(SuppressPolicy::default());
                false
            }
        }
    }

    /// Notes under each setting that is not in effect because the mouse hook is missing.
    fn hook_warnings(&self) -> Vec<(&'static str, &'static str)> {
        use mp_config::{DragStyle, Engine, SecondaryClick};
        if !self.hook_failed {
            return Vec::new();
        }
        let s = &self.settings.in_effect();
        let clicks = mp_config::binding_in_use(s, "click_three", &s.bindings.click_three);
        [
            (
                "point_click.pointer_engine",
                s.point_click.pointer_engine == Engine::Macpadify,
            ),
            (
                "scroll_zoom.scroll_engine",
                s.scroll_zoom.scroll_engine == Engine::Macpadify,
            ),
            (
                "point_click.secondary_click",
                s.point_click.secondary_click == SecondaryClick::BottomLeft,
            ),
            (
                "dragging.style",
                s.dragging.style == DragStyle::DoubleTapLock,
            ),
            ("bindings.click_three", clicks),
        ]
        .into_iter()
        .filter(|(_, wanted)| *wanted)
        .map(|(row, _)| (row, "warn-hook-missing"))
        .collect()
    }

    /// Returns false when it has to be tried again.
    fn apply_windows_plan(&mut self, plan: SystemPlan, restore_removed: bool) -> bool {
        if let Err(e) = self.originals.recall(self.system_touchpad.as_ref()) {
            log::warn!("what waits for a sign-out cannot be read: {e}");
            if self.originals.blocked().is_none() {
                self.effect_warnings
                    .insert("general.manage_windows_gestures", "warn-windows-pending");
                return false;
            }
        }
        // With an originals file that is damaged or another account's, no Windows setting may change.
        // That is not a transient failure, so it is not retried; a settings window is told when it
        // connects, and below when it is found out later.
        if self.originals.blocked().is_some()
            || self
                .applied
                .plan
                .as_ref()
                .is_some_and(|(p, r)| *p == plan && *r == restore_removed)
        {
            return true;
        }
        self.applied.plan = None;
        let touchpad = self.system_touchpad.as_mut();
        match self.originals.apply_plan(touchpad, &plan, restore_removed) {
            Ok(()) => {
                self.applied.plan = Some((plan, restore_removed));
                true
            }
            Err(e) => {
                log::warn!("applying Windows touchpad settings failed: {e}");
                // Another account saved its originals since this agent started.
                if let Some(detail) = self.originals.blocked().map(str::to_owned) {
                    self.broadcast(|_| {
                        Some(AgentToUi::Error {
                            message_id: ORIGINALS_ERROR.into(),
                            detail: detail.clone(),
                        })
                    });
                    return true;
                }
                self.effect_warnings
                    .insert("general.manage_windows_gestures", "warn-windows-pending");
                false
            }
        }
    }

    /// Returns false when it has to be tried again. An entry of someone else is not: it waits for
    /// the user, and is looked at again when the mode changes or MacPadify starts.
    fn apply_autostart(&mut self, want: AutostartMode) -> bool {
        const ROW: &str = "general.launch_at_login";
        if self.applied.autostart == Some(want) {
            if self.startup_conflict.is_some() {
                self.effect_warnings.insert(ROW, "warn-autostart-conflict");
            }
            return true;
        }
        self.applied.autostart = None;
        // Only an elevated agent can create the logon task. Without one, MacPadify at least starts
        // normally; the row of the administrator mode says that it is not in effect.
        let reachable = if want == AutostartMode::Elevated
            && !self.status.elevated
            && self.autostart.mode().ok() != Some(AutostartMode::Elevated)
        {
            AutostartMode::User
        } else {
            want
        };
        let approved = self.approved_startup.take();
        let result = self
            .registration
            .set_mode(self.autostart.as_mut(), reachable, approved);
        let mut conflict = None;
        let done = match result {
            Ok(()) => true,
            Err(e) => {
                log::warn!("autostart: {e}");
                let (note, done) = match e {
                    mp_platform::Error::AutostartConflict(what) => {
                        conflict = Some(*what);
                        ("warn-autostart-conflict", true)
                    }
                    _ => ("warn-autostart-pending", false),
                };
                self.effect_warnings.insert(ROW, note);
                done
            }
        };
        if done {
            self.applied.autostart = Some(want);
        }
        if self.startup_conflict != conflict {
            self.show_startup_conflict(conflict);
        }
        done
    }

    /// A new id for every change, so that an answer to an earlier question is not taken for one to
    /// this.
    fn show_startup_conflict(&mut self, conflict: Option<Conflict>) {
        self.status.startup_conflict = conflict.as_ref().map(|c| {
            self.startup_conflict_id += 1;
            StartupConflict {
                id: self.startup_conflict_id,
                entry: conflict_text(c),
                action: match (c.other_user, c.removes()) {
                    (true, _) => None,
                    (_, true) => Some(StartupAction::Remove),
                    (_, false) => Some(StartupAction::Replace),
                },
            }
        });
        self.startup_conflict = conflict;
        self.broadcast_status();
    }

    /// Returns false when it has to be tried again. A hotkey another program owns is not: it is
    /// tried again with the next settings change.
    fn apply_hotkey(&mut self, want: Option<KeyChord>) -> bool {
        if self.applied.hotkey.as_ref() == Some(&want) {
            return true;
        }
        self.applied.hotkey = None;
        let (note, done) = match self.hotkeys.set_pause_hotkey(want.as_ref()) {
            Ok(()) => {
                self.applied.hotkey = Some(want);
                return true;
            }
            Err(e @ mp_platform::Error::HotkeyTaken) => {
                log::warn!("pause hotkey: {e}");
                ("warn-hotkey-taken", true)
            }
            Err(e) => {
                log::warn!("pause hotkey: {e}");
                ("warn-hotkey-failed", false)
            }
        };
        self.effect_warnings.insert("general.pause_hotkey", note);
        done
    }

    /// Pause or resume by the user. Off in the settings outranks both: the tray, the hotkey and
    /// the window can only resume what is switched on.
    fn set_paused(&mut self, paused: bool) {
        if self.activity() == TrayState::Off {
            log::info!("pause and resume do nothing while MacPadify is off in the settings");
            self.broadcast_status();
            return;
        }
        self.user_paused = paused;
        self.update_activity();
        self.broadcast_status();
    }

    fn activity(&self) -> TrayState {
        if !self.settings.general.enabled || !self.health.intent_known() {
            TrayState::Off
        } else if self.user_paused {
            TrayState::Paused
        } else {
            TrayState::Active
        }
    }

    /// Tells the engine, the tray and the windows whether gestures run, when that changed.
    fn update_activity(&mut self) {
        if self.activity() == TrayState::Off {
            // Switching on again starts running, not paused.
            self.user_paused = false;
        }
        let now = self.activity();
        let windows = now == TrayState::Off || self.ownership() == Ownership::Windows;
        let mode = match now {
            // Windows has everything back, scrolling and clicks included, or will after a retry.
            _ if windows && self.handover.needs_basics() => RunMode::Basics,
            _ if windows => RunMode::Off,
            TrayState::Off => RunMode::Off,
            TrayState::Paused => RunMode::Basics,
            TrayState::Active => RunMode::Full,
        };
        if self.applied.mode != Some(mode) {
            self.applied.mode = Some(mode);
            let _ = self.engine.send(EngineCtl::Run(mode));
        }
        if self.applied.activity == Some(now) {
            return;
        }
        self.applied.activity = Some(now);
        self.status.paused = now != TrayState::Active;
        let _ = self.tray.set_state(now);
        self.broadcast_status();
    }

    /// Ends a client's session: its subscriptions and its Try-it sheet go with it. Every way a
    /// client leaves comes through here.
    fn remove_client(&mut self, client: ClientId, how: Goodbye) {
        let Some(c) = self.clients.remove(&client) else {
            return;
        };
        // Nothing more is queued: the writer ends once it has sent what is.
        drop(c.tx);
        match how {
            Goodbye::Now => c.closer.close(),
            Goodbye::AfterQueue => c.closer.finish(LINGER),
        }
        self.activate.on_client_gone(client);
        self.update_tees();
    }

    fn update_tees(&mut self) {
        let frames = self.clients.values().any(|c| c.frames);
        let gestures = self.clients.values().any(|c| c.gestures);
        let mut sheets = self.clients.values().filter_map(|c| c.sandbox).peekable();
        let enabled = sheets.peek().is_some();
        let perform_system_actions = sheets.all(|perform| perform);
        let _ = self.engine.send(EngineCtl::TeeFrames(frames));
        let _ = self.engine.send(EngineCtl::TeeGestures(gestures));
        let _ = self.engine.send(EngineCtl::Sandbox {
            enabled,
            perform_system_actions: enabled && perform_system_actions,
        });
    }

    fn state(&self) -> AgentState {
        AgentState {
            settings: (*self.settings).clone(),
            warnings: self.all_warnings(),
            devices: self.devices.clone(),
            status: self.status.clone(),
            capabilities: self.capabilities,
        }
    }

    fn send(&mut self, client: ClientId, msg: AgentToUi) {
        let full = match self.clients.get(&client) {
            Some(c) => matches!(c.tx.try_send(msg), Err(TrySendError::Full(_))),
            None => false,
        };
        if full {
            log::warn!("ipc client {client} is not reading; disconnecting it");
            self.remove_client(client, Goodbye::Now);
        }
    }

    fn broadcast(&mut self, f: impl Fn(&Client) -> Option<AgentToUi>) {
        let mut stuck = Vec::new();
        for (id, c) in &self.clients {
            // State goes only to sessions that completed a valid Hello (review IPC-03/04): a
            // launcher or a mismatched client reads nothing.
            if !c.session.established() {
                continue;
            }
            let Some(msg) = f(c) else { continue };
            let streaming = matches!(msg, AgentToUi::Frame { .. } | AgentToUi::Gesture { .. });
            if let Err(TrySendError::Full(_)) = c.tx.try_send(msg) {
                if !streaming {
                    stuck.push(*id);
                }
            }
        }
        for id in stuck {
            log::warn!("ipc client {id} is not reading; disconnecting it");
            self.remove_client(id, Goodbye::Now);
        }
    }

    fn broadcast_status(&mut self) {
        let status = self.status.clone();
        self.broadcast(|_| {
            Some(AgentToUi::Status {
                status: status.clone(),
            })
        });
    }

    /// Starts recording the touchpad the window picked (`None`: the first one). One recording at a
    /// time.
    fn start_recording(&mut self, client: ClientId, note: String, device: Option<DeviceId>) {
        let picked = match device {
            Some(id) => self.devices.iter().find(|d| d.id == id),
            None => self.devices.first(),
        };
        let started = if self.recording.is_some() {
            Err("a recording is already in progress".to_string())
        } else if let Some(device) = picked {
            crate::recorder::Recorder::start(&self.recordings_dir, device, note)
                .map(|started| (started, device.display_name.clone()))
        } else if device.is_some() {
            Err("the chosen touchpad is not connected any more".to_string())
        } else {
            Err("no precision touchpad is connected".to_string())
        };
        match started {
            Ok(((recorder, tap), name)) => {
                let _ = self.engine.send(EngineCtl::Record(Some(tap)));
                self.recording = Some(recorder);
                self.status.recording = true;
                self.status.recording_device = Some(name);
                self.broadcast_status();
            }
            Err(detail) => {
                log::warn!("cannot start a recording: {detail}");
                self.send(
                    client,
                    AgentToUi::Error {
                        message_id: "err-recording".into(),
                        detail,
                    },
                );
            }
        }
    }

    /// The engine marks a recording whose touchpad went away, and always sends a device list after
    /// that. The list itself does not tell: the touchpad may be back in it already.
    fn stop_recording_of_a_lost_touchpad(&mut self) {
        if self.recording.as_ref().is_some_and(|r| r.is_lost()) {
            log::warn!("the touchpad being recorded was disconnected");
            self.stop_recording();
        }
    }

    /// Stops the recording, if any, and tells every window what was saved.
    fn stop_recording(&mut self) {
        let Some(recorder) = self.recording.take() else {
            return;
        };
        // The engine drops its tap, which ends the writer; `finish` then waits for the file.
        let _ = self.engine.send(EngineCtl::Record(None));
        let result = recorder.finish();
        self.status.recording = false;
        self.status.recording_device = None;
        self.broadcast_status();
        let msg = match result {
            Ok(done) => AgentToUi::RecordingSaved {
                path: done.path.display().to_string(),
                reports: Some(done.reports),
                dropped: Some(done.dropped),
                disconnected: done.disconnected,
            },
            Err(detail) => {
                log::error!("recording failed: {detail}");
                AgentToUi::Error {
                    message_id: "err-recording".into(),
                    detail,
                }
            }
        };
        self.broadcast(|_| Some(msg.clone()));
    }

    /// Persist, stop the engine and input, restore Windows gestures if configured, then let the
    /// output thread finish (its final `release_all` is the stuck-button guard, and it runs at the
    /// same time). Every step shares one deadline ([`SHUTDOWN_BUDGET`]), and Windows' settings come
    /// before anything that only waits. `ending` is true at sign-out or shutdown of Windows.
    fn shutdown(self, ending: bool) {
        self.shutdown_by(ending, Instant::now() + SHUTDOWN_BUDGET);
    }

    fn shutdown_by(mut self, ending: bool, deadline: Instant) {
        let _ = self.flush_save();
        // Before the input ends, so the engine does not take that for a lost source.
        let _ = self.engine.send(EngineCtl::Shutdown);
        // On a thread of its own: removing the hook waits for the hook's thread, and Windows'
        // settings must not wait for that.
        let mut suppressor = std::mem::replace(&mut self.suppressor, Box::new(NoSuppressor));
        let unhook = std::thread::Builder::new().spawn(move || {
            let _ = suppressor.set_policy(SuppressPolicy::default());
        });
        let unhooked = || unhook.as_ref().map_or(true, JoinHandle::is_finished);
        // Without the user's settings nothing was changed, and whether to restore is unknown.
        if self.health.intent_known()
            && self.settings.general.restore_windows_gestures_on_exit
            && !(ending && self.keeps_settings_for_next_sign_in())
        {
            log::info!("restoring original Windows touchpad settings");
            let touchpad = self.system_touchpad.as_mut();
            if let Err(e) = self.originals.restore_by(touchpad, deadline) {
                match self.originals.restore_retry_hint() {
                    Some(hint) => {
                        log::error!("restoring Windows touchpad settings failed: {e}. {hint}")
                    }
                    None => log::error!("restoring Windows touchpad settings failed: {e}."),
                }
            }
        }
        let finished = |t: &JoinHandle<()>| t.is_finished();
        while !self.threads.iter().all(finished) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.threads.iter().all(finished) {
            for t in self.threads.drain(..) {
                let _ = t.join();
            }
            self.input = None;
            // The engine has stopped, so its tap is gone and the file can be completed.
            if let Some(recorder) = self.recording.take() {
                if let Err(e) = recorder.finish() {
                    log::error!("recording failed: {e}");
                }
            }
        } else {
            log::error!("a thread did not stop in time; exiting without it");
            mp_platform::emergency_release();
            // Stopping the input waits for its thread, which may wait for the engine.
            std::mem::forget(self.input.take());
        }
        while !unhooked() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !unhooked() {
            log::error!("the mouse hook was not removed in time; it ends with the process");
        }
        // Last: at sign-out Windows waits for this.
        let _ = self.tray.show(false);
    }

    /// At sign-out the registry values stay when MacPadify starts again with the next sign-in.
    /// Windows may read them only then, so putting the old ones back first would keep MacPadify's
    /// from ever taking effect. The originals stay in their file for that next run.
    fn keeps_settings_for_next_sign_in(&self) -> bool {
        self.settings.general.enabled
            && matches!(
                self.applied.autostart,
                Some(AutostartMode::User | AutostartMode::Elevated)
            )
            && self.startup_conflict.is_none()
            && self.ownership() == Ownership::MacPadify
            && self.originals.uses_registry()
    }
}

/// Stands in for the suppressor that a shutdown took.
struct NoSuppressor;

impl Suppressor for NoSuppressor {
    fn set_policy(&mut self, _: SuppressPolicy) -> mp_platform::Result<()> {
        Ok(())
    }
    fn is_active(&self) -> bool {
        false
    }
}

/// What General shows for an entry at sign-in that is not MacPadify's.
fn conflict_text(c: &Conflict) -> String {
    let command: &str = &c.entry.command;
    match (c.slot, c.other_user) {
        (Slot::Run, false) => tf("Run entry: {}", &[command]),
        (Slot::Run, true) => tf("Run entry of another Windows user: {}", &[command]),
        (Slot::Task, false) => tf("Logon task: {}", &[command]),
        (Slot::Task, true) => tf("Logon task of another Windows user: {}", &[command]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::scratch_paths;
    use crossbeam_channel::{bounded, Receiver};
    use mp_config::Preset;
    use mp_config::SystemTouchpadKey as K;
    use mp_ipc::PROTOCOL_VERSION;
    use mp_platform::mock::{MemorySystemTouchpad, MockOptions};
    use mp_platform::sid::UserSid;
    use mp_platform::startup::{self, Entry, Ownership, StartupEntries};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// An output sink whose `release_all` fails its first `failures` calls.
    struct RefusingSink {
        failures: u32,
        calls: u32,
    }

    impl OutputSink for RefusingSink {
        fn send(&mut self, _: &[mp_core::OutputCommand]) -> mp_platform::Result<()> {
            Ok(())
        }
        fn release_all(&mut self) -> mp_platform::Result<()> {
            self.calls += 1;
            if self.calls <= self.failures {
                return Err(mp_platform::Error::Os {
                    api: "SendInput",
                    detail: "refused".into(),
                });
            }
            Ok(())
        }
    }

    #[test]
    fn the_final_release_is_retried_until_it_goes_through() {
        let mut sink = RefusingSink {
            failures: 3,
            calls: 0,
        };
        assert!(final_release(
            &mut sink,
            Duration::from_secs(5),
            Duration::from_millis(1)
        ));
        assert_eq!(sink.calls, 4);
    }

    #[test]
    fn the_final_release_gives_up_after_its_wait() {
        let mut sink = RefusingSink {
            failures: u32::MAX,
            calls: 0,
        };
        let start = Instant::now();
        assert!(!final_release(
            &mut sink,
            Duration::from_millis(30),
            Duration::from_millis(5)
        ));
        assert!(sink.calls >= 2, "it retried");
        assert!(start.elapsed() < Duration::from_secs(2), "and stopped");
    }

    /// Global pause hotkey registrar that fails its next `failures` calls.
    #[derive(Default)]
    struct FlakyHotkeys {
        failures: Arc<Mutex<u32>>,
        registered: Arc<Mutex<bool>>,
    }

    impl Hotkeys for FlakyHotkeys {
        fn set_pause_hotkey(&mut self, chord: Option<&KeyChord>) -> mp_platform::Result<()> {
            let mut failures = self.failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err(mp_platform::Error::Os {
                    api: "register hotkey",
                    detail: "injected failure".into(),
                });
            }
            *self.registered.lock().unwrap() = chord.is_some();
            Ok(())
        }
    }

    /// An `App` with the mock platform's devices, the given touchpad and hotkeys, and no
    /// engine, clients or threads behind it.
    fn test_app(paths: &Paths, touchpad: Box<dyn SystemTouchpad>, hotkeys: FlakyHotkeys) -> App {
        let p = mp_platform::mock::platform(&MockOptions::default());
        let (engine, _engine_rx) = unbounded();
        let (tray_tx, _tray_rx) = unbounded();
        App {
            store: SettingsStore::new(paths.settings()),
            originals: Originals::load(paths),
            settings: Arc::new(Settings::default()),
            warnings: Vec::new(),
            effect_warnings: BTreeMap::new(),
            health: LoadHealth::Good,
            user_paused: false,
            pad_seen: true,
            known_pads: Vec::new(),
            pad_unreadable: false,
            admin_switch_until: None,
            devices: Vec::new(),
            status: AgentStatus::default(),
            capabilities: Capabilities::default(),
            clients: HashMap::new(),
            settings_launch_until: None,
            activate: Default::default(),
            launch_settings: count_launch,
            inbox: unbounded().0,
            engine,
            threads: Vec::new(),
            applied: Applied::default(),
            save_due: None,
            save_backoff: Backoff::default(),
            retry_due: None,
            side_backoff: Backoff::default(),
            system_touchpad: touchpad,
            autostart: p.autostart,
            registration: Registration::new(paths),
            startup_conflict: None,
            startup_conflict_id: 0,
            approved_startup: None,
            elevation: p.elevation,
            suppressor: p.suppressor,
            hook_failed: false,
            handover: Handover::default(),
            hotkeys: Box::new(hotkeys),
            tray: (p.tray_factory)(tray_tx).unwrap(),
            input_source: p.input,
            input: None,
            input_started: Instant::now(),
            input_due: None,
            input_backoff: Backoff::default(),
            input_lost: false,
            capabilities_due: None,
            recordings_dir: paths.recordings(),
            logs_dir: paths.logs(),
            recording: None,
            session_ending: false,
            _instance: p.instance,
        }
    }

    #[test]
    fn disabling_restores_what_was_there_before() {
        let paths = scratch_paths("disable");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state.lock().unwrap().values.insert(K::TapEnabled, 0);
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        app.apply_side_effects();
        assert_eq!(state.lock().unwrap().values.get(&K::TapEnabled), Some(&1));

        let mut off = (*app.settings).clone();
        off.general.enabled = false;
        app.set_settings(off, None);

        let values = state.lock().unwrap().values.clone();
        assert_eq!(values.get(&K::TapEnabled), Some(&0));
        assert_eq!(values.get(&K::ThreeFingerSlideEnabled), None);
        assert!(!paths.windows_originals().exists());
    }

    #[test]
    fn unmanaging_gestures_restores_their_keys() {
        let paths = scratch_paths("unmanage");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state
            .lock()
            .unwrap()
            .values
            .insert(K::ThreeFingerSlideEnabled, 1);
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        app.apply_side_effects();
        assert_eq!(
            state
                .lock()
                .unwrap()
                .values
                .get(&K::ThreeFingerSlideEnabled),
            Some(&0)
        );

        let mut unmanaged = (*app.settings).clone();
        unmanaged.general.manage_windows_gestures = false;
        app.set_settings(unmanaged, None);

        assert_eq!(
            state
                .lock()
                .unwrap()
                .values
                .get(&K::ThreeFingerSlideEnabled),
            Some(&1)
        );
    }

    #[test]
    fn failed_touchpad_write_is_retried() {
        let paths = scratch_paths("retry-touchpad");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state.lock().unwrap().fail_applies = 1;
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());

        app.apply_side_effects();
        assert_eq!(state.lock().unwrap().values.get(&K::TapEnabled), None);
        let due = app.retry_due.expect("the failed write is scheduled again");

        app.tick(due - Duration::from_millis(1));
        assert_eq!(
            state.lock().unwrap().values.get(&K::TapEnabled),
            None,
            "not before its time"
        );
        app.tick(due);

        assert_eq!(state.lock().unwrap().values.get(&K::TapEnabled), Some(&1));
        assert!(app.retry_due.is_none());
    }

    #[test]
    fn failed_hotkey_registration_is_retried() {
        let paths = scratch_paths("retry-hotkey");
        let hotkeys = FlakyHotkeys::default();
        *hotkeys.failures.lock().unwrap() = 1;
        let registered = hotkeys.registered.clone();
        let mut app = test_app(&paths, Box::new(MemorySystemTouchpad::default()), hotkeys);

        app.apply_side_effects();
        assert!(!*registered.lock().unwrap());
        app.tick(
            app.retry_due
                .expect("the failed registration is scheduled again"),
        );

        assert!(*registered.lock().unwrap());
    }

    #[test]
    fn failed_settings_save_is_retried() {
        let paths = scratch_paths("retry-save");
        std::fs::create_dir_all(&paths.root).unwrap();
        // A directory where the file goes makes every save fail until it is removed.
        std::fs::create_dir(paths.settings()).unwrap();
        let mut app = test_app(
            &paths,
            Box::new(MemorySystemTouchpad::default()),
            FlakyHotkeys::default(),
        );
        let mut s = (*app.settings).clone();
        s.point_click.tap_to_click = false;
        app.set_settings(s, None);

        app.tick(app.save_due.expect("the save is pending"));
        assert!(!paths.settings().is_file());
        std::fs::remove_dir(paths.settings()).unwrap();
        app.tick(app.save_due.expect("a failed save stays pending"));

        assert!(app.save_due.is_none());
        let (saved, _) = SettingsStore::new(paths.settings()).load();
        assert!(!saved.point_click.tap_to_click);
    }

    #[test]
    fn shutdown_makes_one_more_save_attempt() {
        let paths = scratch_paths("shutdown-save");
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::create_dir(paths.settings()).unwrap();
        let mut app = test_app(
            &paths,
            Box::new(MemorySystemTouchpad::default()),
            FlakyHotkeys::default(),
        );
        let mut s = (*app.settings).clone();
        s.point_click.tap_to_click = false;
        app.set_settings(s, None);
        app.tick(app.save_due.expect("the save is pending"));
        std::fs::remove_dir(paths.settings()).unwrap();

        app.shutdown(false);

        let (saved, _) = SettingsStore::new(paths.settings()).load();
        assert!(!saved.point_click.tap_to_click);
    }

    #[test]
    fn damaged_originals_block_windows_changes_without_retrying() {
        let paths = scratch_paths("blocked");
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.windows_originals(), "not = [ toml").unwrap();
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state.lock().unwrap().values.insert(K::TapEnabled, 0);
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());

        app.apply_side_effects();

        assert_eq!(state.lock().unwrap().values.get(&K::TapEnabled), Some(&0));
        assert!(app.retry_due.is_none());
    }

    #[test]
    fn an_open_window_is_told_when_the_originals_become_another_accounts() {
        let paths = scratch_paths("taken");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state.lock().unwrap().values.insert(K::TapEnabled, 0);
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        drain(&rx);
        let theirs = "version = 4\nowner = \"S-1-5-21-9\"\nabsent = []\n[registry]\n\
                      tap_enabled = 1\n[live]\n[unknown]\n";
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.windows_originals(), theirs).unwrap();

        app.apply_side_effects();

        assert!(drain(&rx).iter().any(|m| matches!(
            m,
            AgentToUi::Error { message_id, .. } if message_id == ORIGINALS_ERROR
        )));
        assert!(app.retry_due.is_none());
        assert_eq!(state.lock().unwrap().values.get(&K::TapEnabled), Some(&0));
        let now = std::fs::read_to_string(paths.windows_originals()).unwrap();
        assert_eq!(now, theirs);
    }

    #[test]
    fn settings_window_is_told_about_damaged_originals() {
        let paths = scratch_paths("report");
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.windows_originals(), "not = [ toml").unwrap();
        let mut app = test_app(
            &paths,
            Box::new(MemorySystemTouchpad::default()),
            FlakyHotkeys::default(),
        );
        let (tx, rx) = unbounded();
        app.clients.insert(
            7,
            Client {
                tx,
                closer: Closer::new(|| {}, crossbeam_channel::never()),
                window: true,
                session: crate::session::Session::default(),
                frames: false,
                gestures: false,
                sandbox: None,
            },
        );

        app.report_originals_problem(7);

        let msg = rx.try_recv().expect("an error is sent");
        assert!(matches!(
            msg,
            AgentToUi::Error { ref message_id, .. } if message_id == ORIGINALS_ERROR
        ));
    }

    /// MP-04: apply A, then B fails halfway, then A is wanted again inside the backoff period.
    /// Windows must end up at A, with the originals still recorded.
    #[test]
    fn going_back_after_a_half_failed_update_reconciles_windows() {
        let paths = scratch_paths("half-failed");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state.lock().unwrap().values.insert(K::TapEnabled, 7);
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        app.apply_side_effects();
        let a = state.lock().unwrap().values.clone();

        let mut b = (*app.settings).clone();
        b.point_click.tap_to_click = false;
        b.point_click.tracking_speed = 1.0;
        state.lock().unwrap().fail_after_keys = Some(1);
        app.set_settings(b, None);
        assert_ne!(state.lock().unwrap().values, a, "half of B is in place");
        let note = ("general.manage_windows_gestures", "warn-windows-pending");
        assert!(app.effect_warnings.iter().any(|(k, v)| (*k, *v) == note));

        app.set_settings(Settings::default(), None);
        assert_eq!(state.lock().unwrap().values, a);
        assert!(app.effect_warnings.is_empty() && app.retry_due.is_none());

        app.originals.restore(app.system_touchpad.as_mut()).unwrap();
        let restored = state.lock().unwrap().values.clone();
        assert_eq!(restored, [(K::TapEnabled, 7)].into_iter().collect());
    }

    /// MP-04: turning the restore option on puts back a key that left the plan before.
    #[test]
    fn enabling_restoration_restores_keys_that_already_left_the_plan() {
        let paths = scratch_paths("restore-later");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let slide = || {
            let s = state.lock().unwrap();
            s.values.get(&K::ThreeFingerSlideEnabled).copied()
        };
        state
            .lock()
            .unwrap()
            .values
            .insert(K::ThreeFingerSlideEnabled, 1);
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        let mut s = Settings::default();
        s.general.restore_windows_gestures_on_exit = false;
        app.set_settings(s.clone(), None);
        s.general.manage_windows_gestures = false;
        app.set_settings(s.clone(), None);
        assert_eq!(slide(), Some(0), "left the plan, not restored");
        s.general.restore_windows_gestures_on_exit = true;
        app.set_settings(s, None);
        assert_eq!(slide(), Some(1));
    }

    /// Leaving all but dragging to Windows gives the user's own values back at once, also with the
    /// restore option off: otherwise nobody would scroll or make the secondary click.
    #[test]
    fn a_group_that_is_turned_off_goes_back_to_windows() {
        let paths = scratch_paths("only-dragging");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let own = [
            (K::PanEnabled, 1),
            (K::TwoFingerTapEnabled, 1),
            (K::TapEnabled, 0),
            (K::CursorSpeed, 13),
            (K::TapAndDragEnabled, 1),
            (K::FourFingerSlideEnabled, 1),
            (K::ThreeFingerSlideEnabled, 1),
        ];
        state.lock().unwrap().values.extend(own);
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        let mut s = Settings::default();
        s.general.restore_windows_gestures_on_exit = false;
        s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
        app.set_settings(s.clone(), None);
        let value = |k| state.lock().unwrap().values.get(&k).copied();
        assert_eq!(value(K::PanEnabled), Some(0), "MacPadify scrolls");
        assert_eq!(value(K::TwoFingerTapEnabled), Some(0), "and clicks");

        s.point_click.enabled = false;
        s.scroll_zoom.enabled = false;
        s.gestures.enabled = false;
        app.set_settings(s.clone(), None);
        for (key, v) in own {
            let want = if key == K::ThreeFingerSlideEnabled {
                0
            } else {
                v
            };
            assert_eq!(value(key), Some(want), "{key:?}");
        }
        assert_eq!(*app.settings, s, "the choices are kept");

        s.dragging.enabled = false;
        app.set_settings(s, None);
        assert_eq!(value(K::ThreeFingerSlideEnabled), Some(1));
    }

    /// Everything the engine was told, oldest first.
    fn engine_probe(app: &mut App) -> Receiver<EngineCtl> {
        let (tx, rx) = unbounded();
        app.engine = tx;
        rx
    }

    fn pauses(rx: &Receiver<EngineCtl>) -> Vec<bool> {
        rx.try_iter()
            .filter_map(|c| match c {
                EngineCtl::Run(m) => Some(m != RunMode::Full),
                _ => None,
            })
            .collect()
    }

    /// What the engine was last told: mode and settings.
    fn told(rx: &Receiver<EngineCtl>) -> (Option<RunMode>, Option<Arc<Settings>>) {
        let mut last = (None, None);
        for c in rx.try_iter() {
            match c {
                EngineCtl::Run(m) => last.0 = Some(m),
                EngineCtl::Settings(s, _) => last.1 = Some(s),
                _ => {}
            }
        }
        last
    }

    /// Fails while the flag is set, unless nothing is to be held back.
    struct FlakySuppressor(Arc<std::sync::atomic::AtomicBool>, SuppressPolicy);

    impl Suppressor for FlakySuppressor {
        fn set_policy(&mut self, policy: SuppressPolicy) -> mp_platform::Result<()> {
            if !policy.is_empty() && self.0.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(mp_platform::Error::Unsupported("hook"));
            }
            self.1 = policy;
            Ok(())
        }
        fn is_active(&self) -> bool {
            !self.1.is_empty()
        }
    }

    /// SETTINGS_SPEC.md §9 rule 5. Without the hook Windows would move the pointer as well, so
    /// the engine and the plan both leave it to Windows until the hook works.
    #[test]
    fn a_missing_hook_gives_the_engines_back_to_windows_until_it_works() {
        use mp_config::{Engine, SystemTouchpadKey as K};
        let touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        let paths = scratch_paths("no-hook");
        let mut app = test_app(&paths, Box::new(touchpad), FlakyHotkeys::default());
        let broken = Arc::new(std::sync::atomic::AtomicBool::new(true));
        app.suppressor = Box::new(FlakySuppressor(broken.clone(), SuppressPolicy::default()));
        let engine = engine_probe(&mut app);
        app.on_msg(AgentMsg::Devices(vec![DeviceInfo::mock()]));
        let mut s = Settings::default();
        s.point_click.pointer_engine = Engine::Macpadify;
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        app.set_settings(s, None);

        let used = told(&engine).1.unwrap();
        assert_eq!(used.point_click.pointer_engine, Engine::Windows);
        assert_eq!(used.scroll_zoom.scroll_engine, Engine::Windows);
        assert_eq!(state.lock().unwrap().values[&K::PanEnabled], 1);
        assert_eq!(
            app.effect_warnings["scroll_zoom.scroll_engine"],
            "warn-hook-missing"
        );
        assert_eq!(app.settings.scroll_zoom.scroll_engine, Engine::Macpadify);
        assert!(app.retry_due.is_some());

        broken.store(false, std::sync::atomic::Ordering::Relaxed);
        app.apply_side_effects();
        let used = told(&engine).1.unwrap();
        assert_eq!(used.point_click.pointer_engine, Engine::Macpadify);
        assert_eq!(state.lock().unwrap().values[&K::PanEnabled], 0);
        assert!(app.effect_warnings.is_empty() && app.retry_due.is_none());
    }

    /// The note under "Windows' settings", when they are not in place.
    const PENDING: (&str, &str) = ("general.manage_windows_gestures", "warn-windows-pending");

    fn pending(app: &App) -> bool {
        app.effect_warnings.get(PENDING.0) == Some(&PENDING.1)
    }

    /// An app that hears one touchpad, with the policy its hook was last given.
    fn app_with_hook(
        name: &str,
        touchpad: MemorySystemTouchpad,
    ) -> (App, Arc<Mutex<SuppressPolicy>>) {
        struct Seen(Arc<Mutex<SuppressPolicy>>);
        impl Suppressor for Seen {
            fn set_policy(&mut self, policy: SuppressPolicy) -> mp_platform::Result<()> {
                *self.0.lock().unwrap() = policy;
                Ok(())
            }
            fn is_active(&self) -> bool {
                !self.0.lock().unwrap().is_empty()
            }
        }
        let paths = scratch_paths(name);
        let mut app = test_app(&paths, Box::new(touchpad), FlakyHotkeys::default());
        let policy = Arc::new(Mutex::new(SuppressPolicy::default()));
        app.suppressor = Box::new(Seen(policy.clone()));
        app.on_msg(AgentMsg::Devices(vec![DeviceInfo::mock()]));
        (app, policy)
    }

    fn macpadify_scrolls() -> Settings {
        let mut s = Settings::default();
        s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
        s
    }

    /// With damaged originals no Windows setting changes, so Windows goes on with what it does: the
    /// engine leaves that alone, and the hook lets it through.
    #[test]
    fn with_blocked_originals_what_windows_does_is_not_held_back() {
        let touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        let (mut app, policy) = app_with_hook("blocked-wheel", touchpad);
        let paths = scratch_paths("blocked-wheel-file");
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.windows_originals(), "not = [ toml").unwrap();
        app.originals = Originals::load(&paths);
        app.applied = Applied::default();
        let engine = engine_probe(&mut app);
        state.lock().unwrap().values = [(K::ThreeFingerSlideEnabled, 1)].into();
        app.set_settings(macpadify_scrolls(), None);

        let used = told(&engine).1.unwrap();
        assert_eq!(used.scroll_zoom.scroll_engine, mp_config::Engine::Windows);
        assert_eq!(used.dragging.style, mp_config::DragStyle::Off);
        assert!(!policy.lock().unwrap().wheel, "Windows' scrolling arrives");
        assert!(policy.lock().unwrap().clicks, "the middle click works");
        assert_eq!(state.lock().unwrap().values.len(), 1, "nothing written");

        // An earlier run took these from Windows and its record is lost: MacPadify goes on.
        state.lock().unwrap().values = [(K::ThreeFingerSlideEnabled, 0), (K::PanEnabled, 0)].into();
        app.apply_side_effects();
        let used = told(&engine).1.unwrap();
        assert_eq!(used.scroll_zoom.scroll_engine, mp_config::Engine::Macpadify);
        assert_eq!(used.dragging.style, mp_config::DragStyle::ThreeFinger);
        app.set_settings(Settings::default(), None);
        let used = app.applied.engine.clone().unwrap().0;
        assert_eq!(
            used.scroll_zoom.scroll_engine,
            mp_config::Engine::Macpadify,
            "Windows cannot have scrolling back, and somebody has to scroll"
        );
    }

    /// A plan that failed takes nothing from Windows, so the engine does none of it until the retry.
    #[test]
    fn a_failed_plan_leaves_windows_gestures_to_windows() {
        let touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        let (mut app, policy) = app_with_hook("failed-plan", touchpad);
        state.lock().unwrap().fail_applies = 1;
        app.applied = Applied::default();
        state.lock().unwrap().values.clear();
        let engine = engine_probe(&mut app);
        app.set_settings(macpadify_scrolls(), None);

        let used = told(&engine).1.unwrap();
        assert_eq!(used.scroll_zoom.scroll_engine, mp_config::Engine::Windows);
        assert_eq!(used.dragging.style, mp_config::DragStyle::Off);
        assert!(used.gestures.launchpad, "Windows has no such gesture");
        assert!(!policy.lock().unwrap().wheel);
        assert!(pending(&app));

        app.tick(app.retry_due.unwrap());
        let (_, used) = told(&engine);
        assert_eq!(*used.unwrap(), macpadify_scrolls().in_effect());
        assert!(policy.lock().unwrap().wheel);
        assert!(!pending(&app) && app.retry_due.is_none());
    }

    /// One value that cannot be read costs only its own gesture.
    #[test]
    fn an_unreadable_setting_does_not_stop_macpadifys_scrolling() {
        let touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        let (mut app, policy) = app_with_hook("unreadable-key", touchpad);
        let paths = scratch_paths("unreadable-key-new");
        app.originals = Originals::load(&paths);
        app.applied = Applied::default();
        {
            // Windows' scrolling is off already.
            let mut s = state.lock().unwrap();
            s.values = [(K::PanEnabled, 0)].into();
            s.unreadable.insert(K::FourFingerSlideEnabled);
        }
        let engine = engine_probe(&mut app);
        app.set_settings(macpadify_scrolls(), None);
        let used = told(&engine).1.unwrap();
        assert!(mp_config::runs_macpadify_scroll(&used));
        assert!(policy.lock().unwrap().wheel);
        assert_eq!(used.dragging.style, mp_config::DragStyle::ThreeFinger);
        assert_eq!(used.gestures.mission_control, mp_config::FingerChoice::Off);
        assert!(pending(&app));

        // Not even that one can be read.
        app.originals = Originals::load(&scratch_paths("unreadable-key-all"));
        app.applied = Applied::default();
        state.lock().unwrap().unreadable.insert(K::PanEnabled);
        app.apply_side_effects();
        let used = told(&engine).1.unwrap();
        assert!(mp_config::runs_macpadify_scroll(&used));
        assert!(policy.lock().unwrap().wheel, "so Windows' cannot double it");
    }

    /// What Windows was scrolling with at sign-in is `pan`; the originals say that it did before.
    fn app_after_sign_in(
        name: &str,
        pan: u32,
    ) -> (
        App,
        Arc<Mutex<SuppressPolicy>>,
        Arc<Mutex<mp_platform::mock::TouchpadState>>,
        Paths,
    ) {
        let touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        let (mut app, policy) = app_with_hook(name, touchpad);
        let paths = scratch_paths(&format!("{name}-new"));
        app.originals = Originals::load(&paths);
        app.applied = Applied::default();
        state.lock().unwrap().values = [(K::PanEnabled, 1)].into();
        app.set_settings(macpadify_scrolls(), None);
        {
            let mut s = state.lock().unwrap();
            s.registry_needs_signout = true;
            s.values.insert(K::PanEnabled, pan);
        }
        (app, policy, state, paths)
    }

    /// The restore succeeded, but Windows may scroll again only after a sign-out: MacPadify goes on
    /// until then, off or not, also after a restart, and stops at the next sign-in.
    #[test]
    fn scrolling_goes_on_until_the_signout_after_a_restore() {
        let (mut app, policy, state, paths) = app_after_sign_in("restore-signout", 0);
        let engine = engine_probe(&mut app);
        let mut off = macpadify_scrolls();
        off.general.enabled = false;
        app.set_settings(off.clone(), None);
        assert_eq!(state.lock().unwrap().values[&K::PanEnabled], 1, "restored");
        let scrolls = |app: &App| {
            let (s, _) = app.applied.engine.as_ref().unwrap();
            s.general.enabled && mp_config::runs_macpadify_scroll(s)
        };
        assert!(scrolls(&app));
        assert_eq!(told(&engine).0, Some(RunMode::Basics));
        assert!(policy.lock().unwrap().wheel, "Windows' would double it");
        let note = "warn-windows-signout-basics";
        assert_eq!(app.effect_warnings["general.manage_windows_gestures"], note);
        assert!(app.retry_due.is_none(), "there is nothing to retry");
        app.apply_side_effects();
        assert!(scrolls(&app) && policy.lock().unwrap().wheel);

        // The agent is started again: once in the same session, once in the next.
        for signed_out in [false, true] {
            if signed_out {
                state.lock().unwrap().at_sign_in.clear();
            }
            app.originals = Originals::load(&paths);
            app.applied = Applied::default();
            app.handover = Handover::default();
            app.apply_side_effects();
            assert_eq!(scrolls(&app), !signed_out);
            assert_eq!(policy.lock().unwrap().wheel, !signed_out);
            assert_eq!(app.applied.mode == Some(RunMode::Off), signed_out);
        }
        assert!(app.effect_warnings.is_empty());
    }

    /// Nothing is given back while it cannot be recorded that Windows may follow only after a
    /// sign-out: a restarted agent would not know it, and nobody would scroll.
    #[test]
    fn without_a_record_for_the_next_run_scrolling_stays_with_macpadify() {
        let (mut app, policy, state, paths) = app_after_sign_in("no-record", 0);
        state.lock().unwrap().no_records = true;
        let mut off = macpadify_scrolls();
        off.general.enabled = false;
        app.set_settings(off, None);
        let pan = || state.lock().unwrap().values[&K::PanEnabled];
        let scrolls = |app: &App| {
            let (s, _) = app.applied.engine.as_ref().unwrap();
            mp_config::runs_macpadify_scroll(s)
                && app.applied.mode == Some(RunMode::Basics)
                && policy.lock().unwrap().wheel
        };
        let restart = |app: &mut App| {
            app.originals = Originals::load(&paths);
            app.applied = Applied::default();
            app.handover = Handover::default();
            app.apply_side_effects();
        };
        assert_eq!(pan(), 0, "not changed");
        assert!(scrolls(&app) && pending(&app));
        restart(&mut app);
        assert_eq!(pan(), 0);
        assert!(scrolls(&app) && pending(&app));

        state.lock().unwrap().no_records = false;
        app.tick(app.retry_due.unwrap());
        assert_eq!(pan(), 1);
        assert!(scrolls(&app) && !pending(&app), "until the sign-out");
        restart(&mut app);
        assert!(scrolls(&app));
        // The record is there but cannot be read for a while.
        state.lock().unwrap().no_records = true;
        restart(&mut app);
        assert!(scrolls(&app) && pending(&app));
        state.lock().unwrap().no_records = false;
        state.lock().unwrap().at_sign_in.clear();
        app.tick(app.retry_due.unwrap());
        assert!(!scrolls(&app) && !pending(&app), "signed out since");
    }

    /// While the record cannot be read no setting is changed, so Windows goes on with its swipes and
    /// taps, and MacPadify leaves them alone. It takes them once the record can be read.
    #[test]
    fn windows_gestures_are_not_doubled_while_the_record_cannot_be_read() {
        for value in [Some(1), None, Some(0)] {
            let touchpad = MemorySystemTouchpad::default();
            let state = touchpad.shared();
            let (mut app, _) = app_with_hook("unread-record", touchpad);
            app.originals = Originals::load(&scratch_paths("unread-record-new"));
            app.applied = Applied::default();
            let swipe = K::ThreeFingerSlideEnabled;
            {
                let mut s = state.lock().unwrap();
                s.values = value.map(|v| (swipe, v)).into_iter().collect();
                s.registry_needs_signout = true;
                s.no_records = true;
            }
            app.set_settings(Settings::default(), None);
            let used = |app: &App| app.applied.engine.as_ref().unwrap().0.clone();
            assert_eq!(state.lock().unwrap().values.get(&swipe).copied(), value);
            assert_eq!(used(&app).dragging.style, mp_config::DragStyle::Off);
            assert_eq!(
                used(&app).gestures.mission_control,
                mp_config::FingerChoice::Off
            );
            assert!(!mp_config::uses_tap_three(&used(&app)));
            assert_eq!(app.applied.engine.as_ref().unwrap().1, Fallback::default());
            assert!(pending(&app));

            state.lock().unwrap().no_records = false;
            app.tick(app.retry_due.unwrap());
            assert_eq!(state.lock().unwrap().values[&swipe], 0);
            assert!(!pending(&app));
            // Windows may do these until the sign-out, so they stay with it. The drag does not wait.
            let choice = used(&app).gestures.mission_control;
            assert_eq!(choice, mp_config::FingerChoice::Off);
            assert!(!mp_config::uses_tap_three(&used(&app)));
            let drag = used(&app).dragging.style;
            let off = mp_config::DragStyle::Off;
            assert_eq!(drag, Settings::default().dragging.style);
            assert_ne!(drag, off);
            assert!(app
                .effect_warnings
                .values()
                .any(|w| *w == "warn-windows-signout"));

            // Windows says that it goes by the new values: nothing waits.
            state.lock().unwrap().shell_listens = true;
            app.applied = Applied::default();
            app.apply_side_effects();
            assert_eq!(*used(&app), Settings::default().in_effect());
            assert!(app.effect_warnings.is_empty());
        }
    }

    /// Three-finger swipes that MacPadify does, not a drag, wait like the four-finger ones.
    #[test]
    fn three_finger_swipes_wait_for_the_signout() {
        let touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        let (mut app, _) = app_with_hook("three-swipes-signout", touchpad);
        app.originals = Originals::load(&scratch_paths("three-swipes-signout-new"));
        app.applied = Applied::default();
        {
            let mut s = state.lock().unwrap();
            s.values.clear();
            s.registry_needs_signout = true;
        }
        let mut wanted = Settings::default();
        wanted.dragging.style = mp_config::DragStyle::Off;
        wanted.gestures.swipe_between_desktops = mp_config::FingerChoice::Three;
        app.set_settings(wanted, None);
        let desktops = |app: &App| {
            let used = &app.applied.engine.as_ref().unwrap().0;
            used.gestures.swipe_between_desktops
        };
        assert_eq!(desktops(&app), mp_config::FingerChoice::Off);
        state.lock().unwrap().shell_listens = true;
        app.applied = Applied::default();
        app.apply_side_effects();
        assert_eq!(desktops(&app), mp_config::FingerChoice::Three);
    }

    /// Quitting restores Windows' settings even without that record: nobody would do it later.
    #[test]
    fn quitting_restores_without_a_record() {
        let (app, _, state, paths) = app_after_sign_in("quit-no-record", 0);
        state.lock().unwrap().no_records = true;
        app.shutdown(false);
        assert_eq!(state.lock().unwrap().values[&K::PanEnabled], 1);
        assert!(!paths.windows_originals().exists());
    }

    /// One key is put back and leaves the record while another one fails: that Windows was to
    /// scroll again is not forgotten.
    #[test]
    fn a_half_done_restore_still_knows_what_was_to_come_back() {
        let (mut app, policy, state, _) = app_after_sign_in("half-restore", 0);
        state.lock().unwrap().fail_removes = 1;
        let mut off = macpadify_scrolls();
        off.general.enabled = false;
        app.set_settings(off, None);
        assert_eq!(state.lock().unwrap().values[&K::PanEnabled], 1);
        assert!(pending(&app), "the values that were not there are left");
        let runs =
            |app: &App| mp_config::runs_macpadify_scroll(&app.applied.engine.as_ref().unwrap().0);
        assert!(runs(&app) && policy.lock().unwrap().wheel);
        app.tick(app.retry_due.unwrap());
        assert!(!pending(&app));
        assert!(
            runs(&app) && policy.lock().unwrap().wheel,
            "until the sign-out"
        );
    }

    /// Taking gestures does not wait for the sign-out, and going back to how things were at sign-in
    /// leaves nothing to keep up.
    #[test]
    fn what_was_so_at_sign_in_needs_no_keeping_up() {
        let (mut app, policy, _, _) = app_after_sign_in("same-session", 1);
        app.applied = Applied::default();
        app.apply_side_effects();
        assert_eq!(app.handover, Handover::default(), "taken at once");
        let mut off = macpadify_scrolls();
        off.general.enabled = false;
        app.set_settings(off, None);
        assert!(!app.handover.scrolls());
        assert!(!policy.lock().unwrap().wheel);
    }

    /// Half a plan is in the registry, and Windows may go by the old values until the sign-out: a
    /// swipe it did before is left to it. MacPadify scrolls, with Windows' scrolling held back.
    #[test]
    fn a_gesture_waiting_for_the_signout_is_not_done_twice() {
        let touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        let (mut app, policy) = app_with_hook("half-plan-signout", touchpad);
        app.originals = Originals::load(&scratch_paths("half-plan-signout-new"));
        app.applied = Applied::default();
        {
            let mut s = state.lock().unwrap();
            s.values.clear();
            s.registry_needs_signout = true;
            // Up to and including the three-finger swipe.
            s.fail_after_keys = Some(10);
        }
        let engine = engine_probe(&mut app);
        app.set_settings(macpadify_scrolls(), None);
        let set = |k| state.lock().unwrap().values.get(&k).copied();
        assert_eq!(set(K::ThreeFingerSlideEnabled), Some(0));
        let used = told(&engine).1.unwrap();
        assert_eq!(used.dragging.style, mp_config::DragStyle::Off);
        assert!(mp_config::runs_macpadify_scroll(&used));
        assert!(policy.lock().unwrap().wheel);
        assert!(!used.scroll_zoom.smart_zoom, "Windows may click");
    }

    /// Half a plan: each gesture is done by the one side that has it.
    #[test]
    fn a_half_applied_plan_splits_the_gestures_as_windows_has_them() {
        let touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        let (mut app, _) = app_with_hook("half-plan", touchpad);
        let done = SystemPlan::from_settings(&macpadify_scrolls())
            .without_unsupported(false, false)
            .0;
        let upto = done.keys().position(|k| *k == K::FourFingerSlideEnabled);
        {
            let mut s = state.lock().unwrap();
            s.values.clear();
            s.fail_after_keys = upto;
        }
        app.applied = Applied::default();
        let engine = engine_probe(&mut app);
        app.set_settings(macpadify_scrolls(), None);

        let used = told(&engine).1.unwrap();
        assert_eq!(used.scroll_zoom.scroll_engine, mp_config::Engine::Macpadify);
        assert_eq!(used.dragging.style, mp_config::DragStyle::ThreeFinger);
        assert_eq!(used.gestures.mission_control, mp_config::FingerChoice::Off);
        assert!(pending(&app));
    }

    /// Scrolling that Windows could not be given back is kept up, whether its group was switched
    /// off, every touchpad, or MacPadify; three-finger gestures stop at once.
    #[test]
    fn scrolling_goes_on_until_windows_has_it_back() {
        let group = |s: &mut Settings| {
            s.scroll_zoom.enabled = false;
            s.dragging.enabled = false;
        };
        let pads = |s: &mut Settings| {
            let off = mp_config::DeviceOverrides {
                enabled: false,
                ..Default::default()
            };
            s.devices.insert(DeviceInfo::mock().key, off);
        };
        let all = |s: &mut Settings| s.general.enabled = false;
        type SwitchOff = fn(&mut Settings);
        let ways: [(&str, SwitchOff, RunMode, RunMode); 3] = [
            ("group", group, RunMode::Full, RunMode::Full),
            ("pads", pads, RunMode::Basics, RunMode::Off),
            ("all", all, RunMode::Basics, RunMode::Off),
        ];
        for (name, switch_off, meanwhile, after) in ways {
            let touchpad = MemorySystemTouchpad::default();
            let state = touchpad.shared();
            let (mut app, policy) = app_with_hook(&format!("give-back-{name}"), touchpad);
            app.set_settings(macpadify_scrolls(), None);
            let engine = engine_probe(&mut app);
            {
                let mut s = state.lock().unwrap();
                assert_eq!(s.values[&K::PanEnabled], 0);
                // What leaves the plan had no value and is removed; the rest is written.
                match name {
                    "pads" => s.fail_applies = 1,
                    _ => s.fail_removes = 1,
                }
            }
            let mut s = macpadify_scrolls();
            switch_off(&mut s);
            app.set_settings(s.clone(), None);

            let (mode, used) = told(&engine);
            let used = used.unwrap();
            assert_eq!(mode.unwrap_or(RunMode::Full), meanwhile, "{name}");
            assert!(used.general.enabled, "{name}: the engine runs");
            assert!(mp_config::runs_macpadify_scroll(&used), "{name}");
            assert_eq!(used.dragging.style, mp_config::DragStyle::Off, "{name}");
            assert!(pending(&app), "{name}");
            assert_eq!(*app.settings, s, "the choices are kept");

            app.tick(app.retry_due.unwrap());
            let (mode, used) = told(&engine);
            assert_eq!(mode.unwrap_or(RunMode::Full), after, "{name}");
            if after == RunMode::Full {
                assert!(!mp_config::runs_macpadify_scroll(&used.unwrap()), "{name}");
            }
            assert_ne!(state.lock().unwrap().values.get(&K::PanEnabled), Some(&0));
            assert!(!policy.lock().unwrap().wheel, "{name}");
            assert!(!pending(&app) && app.retry_due.is_none(), "{name}");
        }
    }

    /// Removing the hook can hang; Windows' settings are restored all the same, and in time.
    #[test]
    fn a_stuck_hook_does_not_hold_up_the_restore() {
        struct Stuck(Receiver<()>);
        impl Suppressor for Stuck {
            fn set_policy(&mut self, policy: SuppressPolicy) -> mp_platform::Result<()> {
                if policy.is_empty() {
                    let _ = self.0.recv();
                }
                Ok(())
            }
            fn is_active(&self) -> bool {
                true
            }
        }
        let paths = scratch_paths("stuck-hook");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state.lock().unwrap().values.insert(K::TapEnabled, 0);
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        app.apply_side_effects();
        assert_eq!(state.lock().unwrap().values[&K::TapEnabled], 1);
        let (release, wait) = unbounded();
        app.suppressor = Box::new(Stuck(wait));

        let start = Instant::now();
        app.shutdown_by(false, start + Duration::from_millis(300));
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(state.lock().unwrap().values[&K::TapEnabled], 0);
        assert!(!paths.windows_originals().exists());
        drop(release);
    }

    /// With every touchpad disabled Windows has scrolling and the secondary click back, so the
    /// engine must not do them as well. A pause leaves them to the engine.
    #[test]
    fn the_engine_runs_exactly_what_windows_does_not() {
        let mut app = ui_test_app("run-modes");
        let engine = engine_probe(&mut app);
        app.on_msg(AgentMsg::Devices(vec![DeviceInfo::mock()]));
        assert_eq!(told(&engine).0, Some(RunMode::Full));
        app.on_msg(AgentMsg::Tray(TrayCommand::TogglePaused));
        assert_eq!(told(&engine).0, Some(RunMode::Basics));
        app.on_msg(AgentMsg::Tray(TrayCommand::TogglePaused));
        let mut s = Settings::default();
        let off = mp_config::DeviceOverrides {
            enabled: false,
            ..Default::default()
        };
        s.devices.insert(DeviceInfo::mock().key, off);
        app.set_settings(s, None);
        assert_eq!(told(&engine).0, Some(RunMode::Off));
        app.set_settings(Settings::default(), None);
        assert_eq!(told(&engine).0, Some(RunMode::Full));
    }

    /// MP-05: tray, hotkey (both `TogglePaused`) and IPC cannot resume what is switched off.
    #[test]
    fn nothing_resumes_gestures_while_the_master_switch_is_off() {
        let mut app = ui_test_app("master-off");
        let mut off = Settings::default();
        off.general.enabled = false;
        app.set_settings(off, None);
        let engine = engine_probe(&mut app);
        let _rx = connect(&mut app, 1);
        hello(&mut app, 1, true);

        app.on_msg(AgentMsg::Tray(TrayCommand::TogglePaused));
        app.on_msg(AgentMsg::Ui {
            client: 1,
            msg: UiToAgent::SetPaused { paused: false },
        });
        assert!(pauses(&engine).is_empty());
        assert!(app.status.paused);
        assert_eq!(app.activity(), TrayState::Off);

        app.set_settings(Settings::default(), None);
        assert_eq!(pauses(&engine), vec![false], "the explicit switch does");
        app.on_msg(AgentMsg::Tray(TrayCommand::TogglePaused));
        app.on_msg(AgentMsg::Tray(TrayCommand::TogglePaused));
        assert_eq!(pauses(&engine), vec![true, false]);
    }

    /// An `App` whose settings file is `text`, as after a start.
    fn held_app(
        name: &str,
        text: &str,
    ) -> (App, Paths, Arc<Mutex<mp_platform::mock::TouchpadState>>) {
        let paths = scratch_paths(name);
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.settings(), text).unwrap();
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        let loaded = app.store.load_checked();
        app.adopt(loaded);
        (app, paths, state)
    }

    fn general_warnings(msgs: &[AgentToUi]) -> usize {
        msgs.iter()
            .filter_map(|m| match m {
                AgentToUi::Welcome { state, .. } => Some(state.warnings.clone()),
                AgentToUi::SettingsApplied { warnings, .. } => Some(warnings.clone()),
                _ => None,
            })
            .flatten()
            .filter(|w| w.key == "general")
            .count()
    }

    /// MP-10: with a settings file from a newer version nothing outside the process changes, the
    /// first Welcome says why, edits are refused, and retrying uses the original preferences.
    #[test]
    fn unusable_settings_change_nothing_until_the_user_decides() {
        let newer = "version = 99\n[general]\nlaunch_at_login = false\n";
        let (mut app, paths, state) = held_app("held-retry", newer);
        assert!(state.lock().unwrap().calls.is_empty(), "no Windows setting");
        assert_eq!(app.autostart.mode().unwrap(), AutostartMode::Off);
        assert_eq!(app.activity(), TrayState::Off);
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        assert_eq!(general_warnings(&drain(&rx)), 1, "told in the Welcome");
        assert!(app.status.settings_held);

        let send = |app: &mut App, msg| app.on_msg(AgentMsg::Ui { client: 1, msg });
        send(
            &mut app,
            UiToAgent::SetSettings {
                settings: Box::default(),
                seq: Some(5),
            },
        );
        assert!(app.save_due.is_none());
        let answered = drain(&rx);
        assert!(answered.iter().any(|m| matches!(
            m,
            AgentToUi::SettingsApplied {
                reply_to: Some(5),
                ..
            }
        )));
        send(&mut app, UiToAgent::RetrySettings);
        assert!(app.status.settings_held, "still newer");
        let on_disk = std::fs::read_to_string(paths.settings()).unwrap();
        assert_eq!(on_disk, newer, "byte for byte");

        let mine = "[general]\nlaunch_at_login = false\n[point_click]\ntap_to_click = false\n";
        std::fs::write(paths.settings(), mine).unwrap();
        drain(&rx);
        send(&mut app, UiToAgent::RetrySettings);
        assert!(!app.status.settings_held);
        let told = drain(&rx);
        assert_eq!(general_warnings(&told), 0);
        let last = |f: fn(&AgentToUi) -> bool| told.iter().rposition(f).unwrap();
        assert!(
            last(|m| matches!(m, AgentToUi::Status { .. }))
                > last(|m| matches!(m, AgentToUi::SettingsApplied { .. })),
            "the status line follows the settings it depends on"
        );
        assert_eq!(app.autostart.mode().unwrap(), AutostartMode::Off);
        assert_eq!(state.lock().unwrap().values[&K::TapEnabled], 0);
        assert_eq!(app.activity(), TrayState::Active);
    }

    #[test]
    fn resetting_unusable_settings_keeps_the_old_file() {
        let newer = "version = 99\n";
        let (mut app, paths, state) = held_app("held-reset", newer);
        let _rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        app.on_msg(AgentMsg::Ui {
            client: 1,
            msg: UiToAgent::ResetSettings,
        });
        assert!(!app.status.settings_held);
        assert!(app.status.setup_pending, "asked like at the first start");
        assert_eq!(app.autostart.mode().unwrap(), AutostartMode::Off);
        assert!(state.lock().unwrap().values.is_empty());
        let kept = std::fs::read_to_string(paths.root.join("settings.toml.bad")).unwrap();
        assert_eq!(kept, newer);
    }

    /// Until the user has chosen, nothing outside the process changes and nothing is saved. The
    /// choice then takes effect at once, and only the first one counts.
    #[test]
    fn the_first_start_changes_nothing_until_the_user_chooses() {
        let paths = scratch_paths("first-start");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        let loaded = app.store.load_checked();
        app.adopt(loaded);
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        let send = |app: &mut App, msg| app.on_msg(AgentMsg::Ui { client: 1, msg });
        for msg in [
            UiToAgent::SetSettings {
                settings: Box::default(),
                seq: Some(1),
            },
            UiToAgent::SetPaused { paused: false },
            UiToAgent::RetrySettings,
            UiToAgent::ResetSettings,
        ] {
            send(&mut app, msg);
        }
        app.flush_save().unwrap();
        assert!(app.status.setup_pending && !app.status.settings_held);
        assert_eq!(app.activity(), TrayState::Off);
        assert!(state.lock().unwrap().calls.is_empty(), "no Windows setting");
        assert_eq!(app.autostart.mode().unwrap(), AutostartMode::Off);
        assert!(!paths.settings().exists());
        drain(&rx);

        let choose = |preset| UiToAgent::ChooseSetup {
            preset,
            mac_feel: true,
        };
        send(&mut app, choose(Preset::DragOnly));
        assert!(drain(&rx)
            .iter()
            .any(|m| matches!(m, AgentToUi::Status { status } if !status.setup_pending)));
        assert_eq!(app.activity(), TrayState::Active);
        assert_eq!(app.autostart.mode().unwrap(), AutostartMode::User);
        let values = state.lock().unwrap().values.clone();
        assert_eq!(values.get(&K::ThreeFingerSlideEnabled), Some(&0));
        assert_eq!(values.len(), 1, "only what the drag needs: {values:?}");

        send(&mut app, choose(Preset::Full));
        app.flush_save().unwrap();
        let saved = app.store.load_checked();
        assert_eq!(saved.health, LoadHealth::Good);
        assert_eq!(Preset::of(&saved.settings), Some(Preset::DragOnly));
    }

    /// The full set feels like a Mac at once if the user wants that, and pinch zoom stays smooth.
    #[test]
    fn the_first_start_sets_the_feel() {
        for mac_feel in [true, false] {
            let paths = scratch_paths("first-feel");
            let touchpad = MemorySystemTouchpad::default();
            let state = touchpad.shared();
            let mut app = test_app(&paths, Box::new(touchpad), FlakyHotkeys::default());
            let loaded = app.store.load_checked();
            app.adopt(loaded);
            let _rx = connect(&mut app, 1);
            hello(&mut app, 1, true);
            app.on_msg(AgentMsg::Ui {
                client: 1,
                msg: UiToAgent::ChooseSetup {
                    preset: Preset::Full,
                    mac_feel,
                },
            });
            assert_eq!(mp_config::runs_macpadify_scroll(&app.settings), mac_feel);
            assert_eq!(mp_config::runs_macpadify_pointer(&app.settings), mac_feel);
            assert_eq!(Preset::of(&app.settings), Some(Preset::Full));
            let s = state.lock().unwrap();
            assert_eq!(s.values[&K::PanEnabled], u32::from(!mac_feel));
            for key in [K::ZoomEnabled, K::TapEnabled] {
                assert_eq!(s.values[&key], 1, "{key:?}");
            }
        }
    }

    /// Elevation helper that records its calls, is cancelled, or does not know its user.
    #[derive(Clone, Default)]
    struct FakeElevation {
        cancel: bool,
        no_sid: bool,
        /// How the helper ends; `None`: this cannot be told.
        exit: Option<u32>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl Elevation for FakeElevation {
        fn is_elevated(&self) -> bool {
            false
        }
        fn user_sid(&self) -> mp_platform::Result<UserSid> {
            if self.no_sid {
                return Err(mp_platform::Error::Unsupported("user SID"));
            }
            Ok(UserSid::parse("S-1-5-21-1").unwrap())
        }
        fn relaunch_elevated(&self, args: &[&str]) -> mp_platform::Result<HelperExit> {
            self.calls.lock().unwrap().push(args.join(" "));
            if self.cancel {
                return Err(mp_platform::Error::ElevationCancelled);
            }
            let exit = self.exit;
            Ok(Box::new(move || {
                exit.ok_or(mp_platform::Error::Unsupported("watching the helper"))
            }))
        }
    }

    fn admin_switch(cancel: bool) -> (App, Receiver<AgentToUi>, FakeElevation) {
        let mut app = ui_test_app(if cancel { "admin-cancel" } else { "admin" });
        let fake = FakeElevation {
            cancel,
            ..FakeElevation::default()
        };
        app.elevation = Box::new(fake.clone());
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        drain(&rx);
        for _ in 0..2 {
            app.on_msg(AgentMsg::Ui {
                client: 1,
                msg: UiToAgent::SetWorkWithAdminApps { enabled: true },
            });
        }
        (app, rx, fake)
    }

    /// MP-08: one prompt, and the setting stays what it is until the new agent says otherwise.
    #[test]
    fn the_admin_mode_is_changed_by_one_prompt_and_never_by_a_settings_edit() {
        let (mut app, rx, fake) = admin_switch(false);
        assert_eq!(
            *fake.calls.lock().unwrap(),
            ["--apply-elevation=on --for-user=S-1-5-21-1"]
        );
        assert!(drain(&rx).is_empty(), "nothing is claimed yet");

        let mut s = Settings::default();
        s.general.work_with_admin_apps = true;
        app.set_settings(s, None);
        assert!(!app.settings.general.work_with_admin_apps);
        assert_eq!(app.applied.autostart, Some(AutostartMode::User));

        // The helper never stopped this agent: the switch goes back after a while.
        drain(&rx);
        app.tick(app.admin_switch_until.unwrap());
        assert!(app.admin_switch_until.is_none());
        assert!(matches!(
            drain(&rx).as_slice(),
            [AgentToUi::SettingsApplied { settings, .. }]
                if !settings.general.work_with_admin_apps
        ));
    }

    /// A refused helper is reported when it ends, not after `ADMIN_SWITCH_WAIT`.
    #[test]
    fn a_refused_helper_puts_the_switch_back_at_once() {
        let mut app = ui_test_app("admin-refused");
        app.elevation = Box::new(FakeElevation {
            exit: Some(crate::elevate::EXIT_REFUSED as u32),
            ..FakeElevation::default()
        });
        let (tx, inbox) = unbounded();
        app.inbox = tx;
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        drain(&rx);
        app.on_msg(AgentMsg::Ui {
            client: 1,
            msg: UiToAgent::SetWorkWithAdminApps { enabled: true },
        });
        let switch = app.admin_switch_until.expect("the prompt was approved");
        app.on_msg(inbox.recv_timeout(Duration::from_secs(10)).unwrap());
        assert!(app.admin_switch_until.is_none());
        assert!(matches!(
            drain(&rx).as_slice(),
            [AgentToUi::Error { message_id, detail }, AgentToUi::SettingsApplied { settings, .. }]
                if message_id == "err-elevation"
                    && detail.contains("your own Windows account")
                    && !settings.general.work_with_admin_apps
        ));

        // The end of an earlier helper does not end a newer change, and success changes nothing.
        let newer = switch + Duration::from_secs(1);
        app.admin_switch_until = Some(newer);
        for (switch, code) in [(switch, 1), (newer, 0)] {
            app.on_msg(AgentMsg::HelperEnded { switch, code });
            assert_eq!(app.admin_switch_until, Some(newer));
        }
        assert!(drain(&rx).is_empty());
    }

    #[test]
    fn a_cancelled_admin_prompt_puts_the_switch_back() {
        let (app, rx, _) = admin_switch(true);
        assert!(app.admin_switch_until.is_none());
        let msgs = drain(&rx);
        assert!(matches!(
            &msgs[..2],
            [AgentToUi::Error { message_id, .. }, AgentToUi::SettingsApplied { settings, .. }]
                if message_id == "err-elevation" && !settings.general.work_with_admin_apps
        ));
    }

    /// Without its user the helper could not tell whether it runs as someone else.
    #[test]
    fn there_is_no_admin_prompt_when_the_user_is_not_known() {
        let mut app = ui_test_app("admin-no-sid");
        let fake = FakeElevation {
            no_sid: true,
            ..FakeElevation::default()
        };
        app.elevation = Box::new(fake.clone());
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        drain(&rx);
        app.on_msg(AgentMsg::Ui {
            client: 1,
            msg: UiToAgent::SetWorkWithAdminApps { enabled: true },
        });
        assert!(fake.calls.lock().unwrap().is_empty(), "no prompt");
        assert!(app.admin_switch_until.is_none());
        assert!(drain(&rx).iter().any(|m| matches!(
            m,
            AgentToUi::Error { message_id, .. } if message_id == "err-elevation"
        )));
    }

    /// Saved "on" without an elevated agent or a logon task: a user who may not elevate their own
    /// account can still turn it off.
    #[test]
    fn an_admin_mode_that_is_not_in_effect_is_turned_off_without_a_prompt() {
        for (actual, prompts) in [(AutostartMode::User, 0), (AutostartMode::Elevated, 1)] {
            let mut app = ui_test_app("admin-off-unreal");
            let mut s = Settings::default();
            s.general.work_with_admin_apps = true;
            app.settings = Arc::new(s);
            let fake = FakeElevation::default();
            app.elevation = Box::new(fake.clone());
            app.autostart
                .set_mode(actual, &Ownership::default())
                .unwrap();
            app.apply_side_effects();
            assert_eq!(app.autostart.mode().unwrap(), actual);
            let rx = connect(&mut app, 1);
            hello(&mut app, 1, true);
            drain(&rx);
            app.on_msg(AgentMsg::Ui {
                client: 1,
                msg: UiToAgent::SetWorkWithAdminApps { enabled: false },
            });
            assert_eq!(fake.calls.lock().unwrap().len(), prompts);
            // With the task still there, the helper has to remove it.
            let on = prompts == 1;
            assert_eq!(app.settings.general.work_with_admin_apps, on);
            if !on {
                assert!(!app.store.load().0.general.work_with_admin_apps, "saved");
                assert!(app.effect_warnings.is_empty());
                assert!(drain(&rx).iter().any(|m| matches!(
                    m,
                    AgentToUi::SettingsApplied { settings, .. }
                        if !settings.general.work_with_admin_apps
                )));
            }
        }
    }

    #[test]
    fn a_saved_admin_mode_without_the_rights_is_reported() {
        let mut app = ui_test_app("admin-unreal");
        let mut s = Settings::default();
        s.general.work_with_admin_apps = true;
        app.settings = Arc::new(s);
        app.apply_side_effects();
        assert_eq!(app.autostart.mode().unwrap(), AutostartMode::User);
        let note = Some(&"warn-admin-not-running");
        assert_eq!(
            app.effect_warnings.get("general.work_with_admin_apps"),
            note
        );
    }

    /// MP-09: a leftover entry is noted and tried again.
    #[test]
    fn incomplete_autostart_cleanup_is_reported_and_retried() {
        struct Stuck(u32);
        impl Autostart for Stuck {
            fn mode(&self) -> mp_platform::Result<AutostartMode> {
                Ok(AutostartMode::Elevated)
            }
            fn owns_task(&self, _: &Ownership) -> mp_platform::Result<bool> {
                Ok(false)
            }
            fn set_mode(&mut self, _: AutostartMode, _: &Ownership) -> mp_platform::Result<()> {
                if self.0 == 0 {
                    return Ok(());
                }
                self.0 -= 1;
                Err(mp_platform::Error::Os {
                    api: "autostart",
                    detail: "access denied".into(),
                })
            }
        }
        let mut app = ui_test_app("autostart-stuck");
        app.autostart = Box::new(Stuck(1));
        app.apply_side_effects();
        assert_eq!(
            app.effect_warnings.get("general.launch_at_login"),
            Some(&"warn-autostart-pending")
        );
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        drain(&rx);
        app.tick(app.retry_due.expect("tried again"));
        assert!(app.effect_warnings.is_empty());
        assert!(!drain(&rx).is_empty(), "the window hears that it is done");
    }

    /// MP-16: Windows keeps its gestures until a touchpad can be read, and an unplug later does
    /// not write settings again.
    #[test]
    fn gestures_are_taken_from_windows_only_once_a_touchpad_works() {
        let paths = scratch_paths("no-pad");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        app.pad_seen = false;
        app.apply_side_effects();
        app.on_msg(AgentMsg::DeviceUnavailable(true));
        assert!(app.status.touchpad_unavailable);
        app.on_msg(AgentMsg::DeviceUnavailable(false));
        assert!(!app.status.touchpad_unavailable, "it was no touchpad");
        app.on_msg(AgentMsg::DeviceUnavailable(true));
        let slide = || {
            let s = state.lock().unwrap();
            s.values.get(&K::ThreeFingerSlideEnabled).copied()
        };
        assert_eq!(slide(), None);
        app.on_msg(AgentMsg::Devices(vec![DeviceInfo::mock()]));
        assert_eq!(slide(), Some(0));
        assert!(!app.status.touchpad_unavailable);
        let calls = state.lock().unwrap().calls.len();
        app.on_msg(AgentMsg::Devices(Vec::new()));
        assert!(app.status.touchpad_unavailable, "the other one still fails");
        app.on_msg(AgentMsg::Devices(vec![DeviceInfo::mock()]));
        assert_eq!(state.lock().unwrap().calls.len(), calls);
    }

    /// An input source that counts its starts and fails the next `failures` of them.
    #[derive(Clone, Default)]
    struct FlakyInput(Arc<Mutex<(u32, u32)>>);
    struct NoHandle;
    impl mp_platform::InputHandle for NoHandle {}
    impl InputSource for FlakyInput {
        fn start(
            &mut self,
            _: Sender<mp_platform::InputEvent>,
        ) -> mp_platform::Result<Box<dyn mp_platform::InputHandle>> {
            let mut s = self.0.lock().unwrap();
            s.0 += 1;
            if s.1 > 0 {
                s.1 -= 1;
                return Err(mp_platform::Error::Unsupported("injected failure"));
            }
            Ok(Box::new(NoHandle))
        }
    }

    fn slide(state: &Mutex<mp_platform::mock::TouchpadState>) -> Option<u32> {
        let s = state.lock().unwrap();
        s.values.get(&K::ThreeFingerSlideEnabled).copied()
    }

    /// A source that ended is started again: at once after a healthy run, without touching a
    /// Windows setting. While it cannot be started, Windows has its gestures back and the window
    /// says so; the first touchpad heard again takes them.
    #[test]
    fn an_ended_input_source_is_started_again() {
        let paths = scratch_paths("input-lost");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        let source = FlakyInput::default();
        app.input_source = Box::new(source.clone());
        let (engine, ctl) = unbounded();
        app.engine = engine;
        let pads = || AgentMsg::Devices(vec![DeviceInfo::mock()]);
        app.on_msg(pads());
        assert_eq!(slide(&state), Some(0));
        let calls = state.lock().unwrap().calls.len();
        let handed_over = || {
            ctl.try_iter()
                .filter(|c| matches!(c, EngineCtl::Input(_)))
                .count()
        };

        app.input_started = Instant::now() - INPUT_STABLE;
        app.on_msg(AgentMsg::Devices(Vec::new()));
        app.on_msg(AgentMsg::InputStopped);
        assert_eq!((source.0.lock().unwrap().0, handed_over()), (1, 1));
        assert_eq!(state.lock().unwrap().calls.len(), calls, "nothing written");

        // Ends again right away, and then does not start.
        source.0.lock().unwrap().1 = 1;
        app.on_msg(AgentMsg::InputStopped);
        assert_eq!(source.0.lock().unwrap().0, 1, "not in a loop");
        assert_eq!(slide(&state), None, "Windows has its gestures back");
        assert!(app.status.touchpad_unavailable);
        let first = app.input_due.expect("tried again later");
        app.tick(first);
        assert_eq!(handed_over(), 0);
        let second = app.input_due.expect("and again");
        assert!(
            second - first > Duration::from_secs(1),
            "with growing pauses"
        );
        app.tick(second);
        assert_eq!((source.0.lock().unwrap().0, handed_over()), (3, 1));
        assert!(app.input_due.is_none() && !app.status.touchpad_unavailable);
        assert_eq!(slide(&state), None, "no touchpad is heard yet");
        app.on_msg(pads());
        assert_eq!(slide(&state), Some(0));
    }

    /// With every connected touchpad switched off nothing performs the gestures, so Windows gets
    /// them back; one that is on takes them again.
    #[test]
    fn windows_gets_its_gestures_back_while_every_touchpad_is_disabled() {
        let paths = scratch_paths("all-disabled");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        let pad = |key: &str| DeviceInfo {
            key: DeviceKey(key.into()),
            ..DeviceInfo::mock()
        };
        app.on_msg(AgentMsg::Devices(vec![pad("a")]));
        assert_eq!(slide(&state), Some(0));
        let enable = |app: &mut App, on: bool| {
            let mut s = (*app.settings).clone();
            s.devices.entry(DeviceKey("a".into())).or_default().enabled = on;
            app.set_settings(s, None);
        };
        enable(&mut app, false);
        assert_eq!(slide(&state), None);
        // Away and back (resume) changes nothing.
        app.on_msg(AgentMsg::Devices(Vec::new()));
        assert_eq!(slide(&state), None);
        // A second one that is on needs them.
        app.on_msg(AgentMsg::Devices(vec![pad("a"), pad("b")]));
        assert_eq!(slide(&state), Some(0));
        app.on_msg(AgentMsg::Devices(vec![pad("a")]));
        assert_eq!(slide(&state), None);
        enable(&mut app, true);
        assert_eq!(slide(&state), Some(0));
    }

    /// Haptic settings are written only for a touchpad that has the hardware, and a window hears
    /// when one is plugged in.
    #[test]
    fn haptic_settings_follow_the_touchpad_that_is_plugged_in() {
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let mut app = ui_test_app("haptics");
        app.system_touchpad = Box::new(mock);
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        app.on_msg(AgentMsg::Devices(vec![DeviceInfo::mock()]));
        let has = |key: K| state.lock().unwrap().values.contains_key(&key);
        assert!(has(K::TapEnabled) && !has(K::FeedbackEnabled));
        assert!(!has(K::FeedbackIntensity) && !has(K::ClickForceSensitivity));
        drain(&rx);

        // Windows may report the features a moment after the touchpad.
        app.on_msg(AgentMsg::Devices(vec![DeviceInfo::mock()]));
        state.lock().unwrap().haptics = true;
        app.tick(app.capabilities_due.expect("read again soon"));
        assert!(has(K::FeedbackEnabled) && has(K::FeedbackIntensity));
        assert!(!has(K::ClickForceSensitivity));
        assert!(drain(&rx).iter().any(|m| matches!(m,
            AgentToUi::Capabilities { capabilities } if capabilities.haptics && capabilities.record_device)));
    }

    /// A registry value Windows may only read at sign-in is noted in the window until it is what
    /// was there before. Signing out keeps it for the next run; quitting puts the old one back.
    #[test]
    fn values_that_need_a_sign_out_are_noted_and_survive_it() {
        for ending in [true, false] {
            let paths = scratch_paths("signout");
            let mock = MemorySystemTouchpad::default();
            let state = mock.shared();
            state.lock().unwrap().registry_needs_signout = true;
            let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
            let note = ("general.manage_windows_gestures", "warn-windows-signout");
            app.apply_side_effects();
            assert!(app.effect_warnings.iter().any(|(k, v)| (*k, *v) == note));
            let mut off = (*app.settings).clone();
            off.general.enabled = false;
            let on = (*app.settings).clone();
            app.set_settings(off, None);
            assert!(!app.effect_warnings.contains_key(note.0), "as at sign-in");
            app.set_settings(on, None);

            app.shutdown(ending);
            assert_eq!(slide(&state), ending.then_some(0));
            assert_eq!(paths.windows_originals().exists(), ending);
        }
    }

    /// Everything the shutdown waits for shares one deadline, and Windows' settings are restored
    /// even when a thread does not end.
    #[test]
    fn a_stuck_thread_or_lock_does_not_hold_up_the_shutdown() {
        let paths = scratch_paths("shutdown-budget");
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        app.apply_side_effects();
        let (_never, stuck) = bounded::<()>(0);
        app.threads.push(std::thread::spawn(move || {
            let _ = stuck.recv();
        }));
        let begun = Instant::now();
        app.shutdown_by(false, begun + Duration::from_millis(100));
        assert!(begun.elapsed() < Duration::from_millis(1500));
        assert_eq!(slide(&state), None, "restored");

        // Another process holds the originals: given up at the deadline, kept for a later restore.
        let mut app = test_app(
            &paths,
            Box::new(MemorySystemTouchpad::default()),
            FlakyHotkeys::default(),
        );
        app.apply_side_effects();
        let lock = std::fs::File::options()
            .write(true)
            .open(paths.root.join("windows-originals.lock"))
            .unwrap();
        lock.lock().unwrap();
        let begun = Instant::now();
        app.shutdown_by(false, begun + Duration::from_millis(100));
        assert!(begun.elapsed() < Duration::from_millis(1500));
        assert!(paths.windows_originals().exists());
    }

    fn sandbox(rx: &Receiver<EngineCtl>) -> Option<(bool, bool)> {
        rx.try_iter()
            .filter_map(|c| match c {
                EngineCtl::Sandbox {
                    enabled,
                    perform_system_actions,
                } => Some((enabled, perform_system_actions)),
                _ => None,
            })
            .last()
    }

    /// MP-17: the Try-it sheet ends with its window, whether that closes or is evicted.
    #[test]
    fn a_lost_window_ends_its_try_it_sheet() {
        for evict in [false, true] {
            let mut app = ui_test_app("sandbox");
            let engine = engine_probe(&mut app);
            let _rx = connect(&mut app, 1);
            hello(&mut app, 1, true);
            app.on_msg(AgentMsg::Ui {
                client: 1,
                msg: UiToAgent::SetSandbox {
                    enabled: true,
                    perform_system_actions: false,
                },
            });
            assert_eq!(sandbox(&engine), Some((true, false)));
            if evict {
                // The queue fills up because nobody reads it.
                for _ in 0..=CLIENT_QUEUE {
                    app.broadcast_status();
                }
            } else {
                app.on_msg(AgentMsg::ClientGone { client: 1 });
            }
            assert!(app.clients.is_empty());
            assert_eq!(sandbox(&engine), Some((false, false)), "evict: {evict}");
        }
    }

    /// MP-21: a client that does not read is cut off; one that is let go is not.
    #[test]
    fn only_an_evicted_client_is_cut_off() {
        for evict in [true, false] {
            let mut app = ui_test_app("closer");
            let closed = Arc::new(AtomicUsize::new(0));
            let counted = closed.clone();
            let (tx, rx) = bounded(2);
            let (connected, hung_up) = bounded(0);
            let cut = move || {
                counted.fetch_add(1, Ordering::SeqCst);
            };
            app.on_msg(AgentMsg::ClientConnected {
                client: 1,
                tx,
                closer: Closer::new(cut, hung_up),
            });
            hello(&mut app, 1, false);
            if evict {
                (0..3).for_each(|_| app.broadcast_status());
                assert_eq!(closed.load(Ordering::SeqCst), 1, "at once");
                continue;
            }
            app.remove_client(1, Goodbye::AfterQueue);
            assert_eq!(rx.iter().count(), 1, "the queue ends, and is read");
            assert_eq!(
                closed.load(Ordering::SeqCst),
                0,
                "the client may still read"
            );
            drop(connected);
            let deadline = Instant::now() + Duration::from_secs(5);
            while closed.load(Ordering::SeqCst) == 0 {
                assert!(Instant::now() < deadline, "cut once it has hung up");
                std::thread::yield_now();
            }
        }
    }

    /// MP-18: due work runs within one turn although the inbox is never empty.
    #[test]
    fn a_busy_inbox_does_not_hold_back_due_work() {
        let (mut app, _window) = app_with_window("busy");
        app.devices = vec![DeviceInfo::mock()];
        let (tx, inbox) = unbounded();
        for _ in 0..10 {
            tx.send(AgentMsg::Tray(TrayCommand::SessionUnlocked))
                .unwrap();
        }
        let due = Instant::now();
        app.save_due = Some(due);
        app.retry_due = Some(due);
        app.applied.tray = None;
        assert!(app.turn(&inbox));
        assert!(app.save_due.is_none(), "saved");
        assert!(app.retry_due.is_none() && app.applied.tray.is_some());
        assert_eq!(inbox.len(), 9, "and one message was handled");
    }

    /// MP-23: another program has the new hotkey. The old one stays registered (`HotkeySlot`), the
    /// row says so, and nothing is retried on a timer.
    #[test]
    fn a_taken_hotkey_is_reported_and_not_retried_forever() {
        #[derive(Clone, Default)]
        struct Taken(Arc<Mutex<Vec<Option<String>>>>);
        impl Hotkeys for Taken {
            fn set_pause_hotkey(&mut self, chord: Option<&KeyChord>) -> mp_platform::Result<()> {
                let text = chord.map(|c| c.0.clone());
                self.0.lock().unwrap().push(text.clone());
                if text.as_deref() == Some("Ctrl+B") {
                    return Err(mp_platform::Error::HotkeyTaken);
                }
                Ok(())
            }
        }
        let mut app = ui_test_app("hotkey-taken");
        let calls = Taken::default();
        app.hotkeys = Box::new(calls.clone());
        let with = |text: &str| {
            let mut s = Settings::default();
            s.general.pause_hotkey = Some(KeyChord::new(text));
            s
        };
        let note = |app: &App| {
            app.all_warnings()
                .into_iter()
                .find(|w| w.key == "general.pause_hotkey")
                .map(|w| w.message_id)
        };
        app.set_settings(with("Ctrl+A"), None);
        app.set_settings(with("Ctrl+B"), None);
        assert_eq!(note(&app).as_deref(), Some("warn-hotkey-taken"));
        assert!(app.retry_due.is_none());
        app.set_settings(with("Ctrl+A"), None);
        assert_eq!(note(&app), None);
        assert_eq!(calls.0.lock().unwrap().len(), 3, "A is registered again");

        // Not a hotkey at all: the working one is kept.
        app.set_settings(with("Ctrl+Alt"), None);
        assert_eq!(note(&app).as_deref(), Some("warn-hotkey-invalid"));
        assert_eq!(
            app.settings.general.pause_hotkey,
            Some(KeyChord::new("Ctrl+A"))
        );
    }

    /// MP-26: the picked touchpad is recorded, and losing it ends the recording as cut short.
    #[test]
    fn the_picked_touchpad_is_recorded_until_it_is_unplugged() {
        let mut app = ui_test_app("record-second");
        let engine = engine_probe(&mut app);
        let pad = |id: u64, name: &str| DeviceInfo {
            id: DeviceId(id),
            display_name: name.into(),
            ..DeviceInfo::mock()
        };
        let (a, b) = (pad(1, "A"), pad(2, "B"));
        app.devices = vec![a.clone(), b.clone()];
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        let start = |app: &mut App, id| {
            app.on_msg(AgentMsg::Ui {
                client: 1,
                msg: UiToAgent::Record {
                    enabled: true,
                    note: String::new(),
                    device: Some(DeviceId(id)),
                },
            })
        };
        start(&mut app, 9);
        assert!(!app.status.recording, "not connected");
        start(&mut app, 2);
        assert_eq!(app.status.recording_device.as_deref(), Some("B"));
        let mut tap = engine
            .try_iter()
            .find_map(|c| match c {
                EngineCtl::Record(tap) => tap,
                _ => None,
            })
            .unwrap();
        for i in 0..6 {
            tap.offer(&mp_core::RawReport {
                device: DeviceId(1 + i % 2),
                t: mp_core::Micros(i),
                scan_time: None,
                contact_count: Some(0),
                contacts: Default::default(),
                button: false,
            });
        }
        // It is back already when the agent hears of it: the recording is over all the same.
        tap.lost();
        drain(&rx);
        app.on_msg(AgentMsg::Devices(vec![a, b.clone()]));

        // The last message: a status after it would replace it in the window.
        let saved = drain(&rx).pop().and_then(|m| match m {
            AgentToUi::RecordingSaved {
                path,
                reports,
                disconnected,
                ..
            } => Some((path, reports, disconnected)),
            _ => None,
        });
        let (path, reports, disconnected) = saved.expect("the window is told");
        assert_eq!((reports, disconnected), (Some(3), true));
        let file = std::io::BufReader::new(std::fs::File::open(&path).unwrap());
        let read = mp_core::record::read(file).unwrap();
        assert_eq!(read.header.device, b);
        assert!(read.reports.iter().all(|r| r.device == b.id));
        let _ = std::fs::remove_file(&path);
    }

    /// MP-26 end to end over the real, bounded inbox: it is full when the recorded touchpad goes,
    /// and nothing happens on the touchpads after that. The recording still ends, once, with the
    /// right counts, and the device list is current.
    #[test]
    fn an_unplug_behind_a_full_inbox_still_ends_the_recording() {
        use mp_platform::mock::{MockDisplays, MockForeground};
        use mp_platform::InputEvent;
        for comes_back in [false, true] {
            let mut app = ui_test_app("record-full");
            let (inbox_tx, inbox) = bounded(4);
            let (input, input_rx) = bounded(64);
            let (ctl, ctl_rx) = unbounded();
            let (out, _out_rx) = unbounded();
            let engine = EngineThread::spawn(
                app.settings.clone(),
                RunMode::Full,
                input_rx,
                ctl_rx,
                out,
                inbox_tx.clone(),
                crate::engine_thread::Sensors {
                    foreground: Box::new(MockForeground),
                    displays: Box::new(MockDisplays),
                    keys: Box::new(mp_platform::mock::MockKeyWatch::default()),
                    shell: mp_config::Shell::default(),
                },
            );
            app.engine = ctl;
            let rx = connect(&mut app, 1);
            hello(&mut app, 1, true);
            let pad = |id| DeviceInfo {
                id: DeviceId(id),
                ..DeviceInfo::mock()
            };
            let soon = Duration::from_secs(5);
            for id in [1, 2] {
                input.send(InputEvent::DeviceAdded(pad(id))).unwrap();
                app.on_msg(inbox.recv_timeout(soon).unwrap());
            }
            app.on_msg(AgentMsg::Ui {
                client: 1,
                msg: UiToAgent::Record {
                    enabled: true,
                    note: String::new(),
                    device: Some(DeviceId(2)),
                },
            });
            assert!(app.status.recording);
            // The engine takes control messages before input, so the recording has started.
            let report = |id, t| {
                InputEvent::Report(mp_core::RawReport {
                    device: DeviceId(id),
                    t: mp_core::Micros(t),
                    scan_time: None,
                    contact_count: Some(0),
                    contacts: Default::default(),
                    button: false,
                })
            };
            while inbox_tx.try_send(AgentMsg::DeviceUnavailable(true)).is_ok() {}
            for t in 0..6 {
                input.send(report(1 + t % 2, t)).unwrap();
            }
            input.send(InputEvent::DeviceRemoved(DeviceId(2))).unwrap();
            if comes_back {
                input.send(InputEvent::DeviceAdded(pad(2))).unwrap();
                input.send(report(2, 9)).unwrap();
            }
            let recorder = app.recording.as_ref().unwrap();
            let deadline = Instant::now() + soon;
            while !recorder.is_lost() || !input.is_empty() {
                assert!(Instant::now() < deadline, "the engine saw the unplug");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(inbox.is_full(), "the unplug found no room");

            drain(&rx);
            while let Ok(msg) = inbox.recv_timeout(Duration::from_millis(300)) {
                app.on_msg(msg);
            }
            let saved: Vec<_> = drain(&rx)
                .into_iter()
                .filter_map(|m| match m {
                    AgentToUi::RecordingSaved {
                        path,
                        reports,
                        dropped,
                        disconnected,
                    } => {
                        let _ = std::fs::remove_file(path);
                        Some((reports, dropped, disconnected))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(saved, [(Some(3), Some(0), true)], "told exactly once");
            assert!(!app.status.recording);
            let ids: Vec<u64> = app.devices.iter().map(|d| d.id.0).collect();
            assert_eq!(ids, if comes_back { vec![1, 2] } else { vec![1] });
            app.engine.send(EngineCtl::Shutdown).unwrap();
            engine.join().unwrap();
        }
    }

    /// MP-10: a damaged settings file that cannot be backed up changes nothing in Windows and
    /// nothing at sign-in. Once a backup works, everything is applied, once.
    #[test]
    fn a_damaged_file_without_a_backup_changes_nothing_until_it_can_be_replaced() {
        #[derive(Clone, Default)]
        struct Counting(Arc<Mutex<Vec<AutostartMode>>>);
        impl Autostart for Counting {
            fn mode(&self) -> mp_platform::Result<AutostartMode> {
                Ok(AutostartMode::Off)
            }
            fn owns_task(&self, _: &Ownership) -> mp_platform::Result<bool> {
                Ok(false)
            }
            fn set_mode(&mut self, m: AutostartMode, _: &Ownership) -> mp_platform::Result<()> {
                self.0.lock().unwrap().push(m);
                Ok(())
            }
        }
        let paths = scratch_paths("held-backup");
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.settings(), "broken = = ").unwrap();
        let slot = |n: u32| match n {
            0 => paths.root.join("settings.toml.bad"),
            n => paths.root.join(format!("settings.toml.bad.{n}")),
        };
        (0..100).for_each(|n| std::fs::write(slot(n), format!("{n}")).unwrap());

        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        let mut app = test_app(&paths, Box::new(mock), FlakyHotkeys::default());
        let autostart = Counting::default();
        app.autostart = Box::new(autostart.clone());
        app.adopt(app.store.load_checked());
        assert_eq!(app.activity(), TrayState::Off);
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        let retry = |app: &mut App| {
            app.on_msg(AgentMsg::Ui {
                client: 1,
                msg: UiToAgent::RetrySettings,
            })
        };
        retry(&mut app);
        assert!(app.status.settings_held);
        assert!(state.lock().unwrap().calls.is_empty(), "no touchpad call");
        assert!(autostart.0.lock().unwrap().is_empty(), "no autostart call");
        assert!(!paths.windows_originals().exists());
        let notes = drain(&rx).into_iter().filter_map(|m| match m {
            AgentToUi::Welcome { state, .. } => Some(state.warnings),
            AgentToUi::SettingsApplied { warnings, .. } => Some(warnings),
            _ => None,
        });
        assert!(notes
            .flatten()
            .all(|w| w.message_id == "warn-settings-damaged"));
        let kept = std::fs::read_to_string(paths.settings()).unwrap();
        assert_eq!(kept, "broken = = ");

        std::fs::remove_file(slot(42)).unwrap();
        retry(&mut app);
        assert!(!app.status.settings_held);
        assert_eq!(std::fs::read_to_string(slot(42)).unwrap(), "broken = = ");
        assert_eq!(*autostart.0.lock().unwrap(), [AutostartMode::User]);
        let calls = state.lock().unwrap().calls.len();
        assert!(calls > 0);
        retry(&mut app);
        assert_eq!(state.lock().unwrap().calls.len(), calls, "applied once");
    }

    /// Two entries at sign-in, changed by the real rules of `mp_platform::startup`.
    #[derive(Clone)]
    struct TwoEntries(Arc<Mutex<Entries>>);
    struct Entries {
        run: Entry,
        task: Entry,
        /// Deleting the task needs rights this agent lacks.
        deny_delete: bool,
        asked: u32,
    }

    impl StartupEntries for Entries {
        fn task(&self) -> Entry {
            self.task.clone()
        }
        fn create_task(&mut self) -> mp_platform::Result<()> {
            self.task = Entry::Current;
            Ok(())
        }
        fn delete_task(&mut self) -> mp_platform::Result<()> {
            if self.deny_delete {
                return Err(mp_platform::Error::Unsupported("access denied"));
            }
            self.task = Entry::Absent;
            Ok(())
        }
        fn run_value(&self) -> Entry {
            self.run.clone()
        }
        fn write_run(&mut self) -> mp_platform::Result<()> {
            self.run = Entry::Current;
            Ok(())
        }
        fn delete_run(&mut self) -> mp_platform::Result<()> {
            self.run = Entry::Absent;
            Ok(())
        }
    }

    impl Autostart for TwoEntries {
        fn mode(&self) -> mp_platform::Result<AutostartMode> {
            startup::mode(&*self.0.lock().unwrap())
        }
        fn owns_task(&self, o: &Ownership) -> mp_platform::Result<bool> {
            startup::owns_task(&*self.0.lock().unwrap(), o)
        }
        fn set_mode(&mut self, mode: AutostartMode, o: &Ownership) -> mp_platform::Result<()> {
            let mut e = self.0.lock().unwrap();
            e.asked += 1;
            startup::set_mode(&mut *e, mode, o)
        }
    }

    fn other_entry(command: &str) -> Entry {
        Entry::Other(startup::Foreign {
            exe: command.into(),
            command: command.into(),
            definition: command.into(),
        })
    }

    fn app_with_entries(name: &str, run: &str, task: &str) -> (App, TwoEntries) {
        let mut app = ui_test_app(name);
        let entries = TwoEntries(Arc::new(Mutex::new(Entries {
            run: other_entry(run),
            task: other_entry(task),
            deny_delete: false,
            asked: 0,
        })));
        app.autostart = Box::new(entries.clone());
        connect(&mut app, 1);
        hello(&mut app, 1, true);
        app.apply_side_effects();
        (app, entries)
    }

    /// The logon task of a moved installation still starts the old copy with administrator rights, and
    /// only the helper can remove it. A task of someone else is no reason for a prompt.
    #[test]
    fn a_logon_task_from_before_a_move_needs_the_helper_to_turn_off() {
        for (registered, prompts) in [("old.exe", 1), ("another.exe", 0)] {
            let mut app = ui_test_app("admin-off-moved");
            let record = app.store.path().with_file_name("autostart.toml");
            std::fs::create_dir_all(record.parent().unwrap()).unwrap();
            let text = format!("version = 1\nexecutables = [\"{registered}\"]\n");
            std::fs::write(&record, text).unwrap();
            let entries = TwoEntries(Arc::new(Mutex::new(Entries {
                run: Entry::Absent,
                task: other_entry("old.exe"),
                deny_delete: true,
                asked: 0,
            })));
            app.autostart = Box::new(entries.clone());
            let fake = FakeElevation::default();
            app.elevation = Box::new(fake.clone());
            let mut s = Settings::default();
            s.general.work_with_admin_apps = true;
            app.settings = Arc::new(s);
            app.apply_side_effects();
            assert_eq!(app.autostart.mode().unwrap(), AutostartMode::User);
            let _rx = connect(&mut app, 1);
            hello(&mut app, 1, true);
            app.on_msg(AgentMsg::Ui {
                client: 1,
                msg: UiToAgent::SetWorkWithAdminApps { enabled: false },
            });
            assert_eq!(fake.calls.lock().unwrap().len(), prompts, "{registered}");
            assert_eq!(app.settings.general.work_with_admin_apps, prompts == 1);
            assert_eq!(entries.0.lock().unwrap().task, other_entry("old.exe"));
            let _ = std::fs::remove_file(&record);
        }
    }

    fn claim(app: &mut App, id: u64) {
        app.on_msg(AgentMsg::Ui {
            client: 1,
            msg: UiToAgent::ClaimAutostart { id },
        });
    }

    /// MP-09: someone else's entries are shown one at a time, not retried, and each is changed only
    /// when the user approves that one.
    #[test]
    fn entries_of_someone_else_wait_for_the_user_one_by_one() {
        let (mut app, entries) = app_with_entries("startup-two", "run.exe -a", "task.exe -b");
        let row = "general.launch_at_login";
        let shown = |app: &App| app.status.startup_conflict.clone().unwrap();
        let first = shown(&app);
        assert_eq!(first.entry, "Run entry: run.exe -a");
        assert_eq!(first.action, Some(StartupAction::Replace));
        assert_eq!(
            app.effect_warnings.get(row),
            Some(&"warn-autostart-conflict")
        );
        assert!(app.retry_due.is_none());
        let asked = entries.0.lock().unwrap().asked;
        let mut s = (*app.settings).clone();
        s.point_click.tracking_speed = 0.3;
        app.set_settings(s, None);
        assert_eq!(entries.0.lock().unwrap().asked, asked, "asked for once");
        assert_eq!(shown(&app), first, "it stays through other edits");
        assert!(app.effect_warnings.contains_key(row));
        for wrong in [0, first.id + 1] {
            claim(&mut app, wrong);
            assert_eq!(entries.0.lock().unwrap().asked, asked, "id {wrong}");
        }

        claim(&mut app, first.id);
        assert_eq!(entries.0.lock().unwrap().run, Entry::Current);
        assert_eq!(entries.0.lock().unwrap().task, other_entry("task.exe -b"));
        let second = shown(&app);
        assert_eq!(second.entry, "Logon task: task.exe -b");
        assert_eq!(second.action, Some(StartupAction::Remove));
        // A double click: the second one still means the first entry.
        claim(&mut app, first.id);
        assert_eq!(entries.0.lock().unwrap().task, other_entry("task.exe -b"));

        claim(&mut app, second.id);
        assert_eq!(entries.0.lock().unwrap().task, Entry::Absent);
        assert_eq!(app.status.startup_conflict, None);
        assert!(!app.effect_warnings.contains_key(row));
    }

    /// MP-09: the entry, or what is to happen with it, is not what the user saw any more.
    #[test]
    fn a_stale_approval_changes_nothing() {
        let (mut app, entries) = app_with_entries("startup-stale", "a.exe", "t.exe");
        let seen = app.status.startup_conflict.clone().unwrap();
        // Showing it is not approval, also when the same change is tried once more.
        app.applied.autostart = None;
        app.apply_side_effects();
        assert_eq!(app.status.startup_conflict, Some(seen.clone()));
        entries.0.lock().unwrap().run = other_entry("b.exe");
        claim(&mut app, seen.id);
        assert_eq!(entries.0.lock().unwrap().run, other_entry("b.exe"));
        let new = app.status.startup_conflict.clone().unwrap();
        assert!(new.id != seen.id && new.entry.contains("b.exe"));

        // "Launch at login" goes off: the same entry would be removed, which is another question.
        let mut s = (*app.settings).clone();
        s.general.launch_at_login = false;
        app.set_settings(s, None);
        let off = app.status.startup_conflict.clone().unwrap();
        assert_eq!(off.action, Some(StartupAction::Remove));
        claim(&mut app, new.id);
        assert_eq!(entries.0.lock().unwrap().run, other_entry("b.exe"));
        claim(&mut app, off.id);
        assert_eq!(entries.0.lock().unwrap().run, Entry::Absent);
        assert_eq!(entries.0.lock().unwrap().task, other_entry("t.exe"));
    }

    /// MP-08: the helper goes on from the settings file, so it is not started, and this agent does
    /// not make room for it, while an edit is not saved.
    #[test]
    fn the_admin_mode_waits_for_a_failed_save() {
        let (mut app, rx, fake) = {
            let mut app = ui_test_app("admin-unsaved");
            let fake = FakeElevation::default();
            app.elevation = Box::new(fake.clone());
            let rx = connect(&mut app, 1);
            hello(&mut app, 1, true);
            (app, rx, fake)
        };
        let path = app.store.path().to_owned();
        std::fs::create_dir_all(&path).unwrap(); // Every save fails.
        let ask = |app: &mut App, msg| app.on_msg(AgentMsg::Ui { client: 1, msg });
        let on = UiToAgent::SetWorkWithAdminApps { enabled: true };
        let mut s = (*app.settings).clone();
        s.point_click.tap_to_click = false;
        app.set_settings(s.clone(), None);
        drain(&rx);
        ask(&mut app, on.clone());
        assert!(fake.calls.lock().unwrap().is_empty(), "no prompt");
        assert!(app.admin_switch_until.is_none());
        assert!(app.save_due.is_some(), "the edit is kept and saved later");
        assert!(!app.settings.point_click.tap_to_click);
        assert!(drain(&rx).iter().any(|m| matches!(
            m,
            AgentToUi::Error { message_id, .. } if message_id == "err-elevation"
        )));

        // Saved, so the prompt opens; meanwhile another edit cannot be saved.
        std::fs::remove_dir(&path).unwrap();
        ask(&mut app, on);
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        s.point_click.tracking_speed = 0.9;
        app.set_settings(s, None);
        assert!(ask(&mut app, UiToAgent::Quit), "it stays");
        std::fs::remove_dir(&path).unwrap();
        assert!(!ask(&mut app, UiToAgent::Quit), "now the file has it");
        let saved = app.store.load().0;
        assert_eq!(saved.point_click.tracking_speed, 0.9);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rights_that_were_dropped_only_in_the_settings_are_reported() {
        let mut app = ui_test_app("admin-still");
        app.status.elevated = true;
        app.apply_side_effects();
        assert_eq!(
            app.effect_warnings.get("general.work_with_admin_apps"),
            Some(&"warn-admin-still-running")
        );
    }

    static LAUNCHES: AtomicUsize = AtomicUsize::new(0);

    fn count_launch() {
        LAUNCHES.fetch_add(1, Ordering::SeqCst);
    }

    /// An `App` with the mock OS parts and no threads, engine or IPC server: enough to drive
    /// `on_msg` and `on_ui` directly.
    fn ui_test_app(name: &str) -> App {
        let paths = Paths {
            root: std::env::temp_dir().join(format!("mp-agent-app-{}-{name}", std::process::id())),
            portable: false,
        };
        test_app(
            &paths,
            Box::new(MemorySystemTouchpad::default()),
            FlakyHotkeys::default(),
        )
    }

    /// Connects `client` and returns the channel the agent writes its replies to.
    fn connect(app: &mut App, client: ClientId) -> Receiver<AgentToUi> {
        let (tx, rx) = bounded(CLIENT_QUEUE);
        app.on_msg(AgentMsg::ClientConnected {
            client,
            tx,
            closer: Closer::new(|| {}, crossbeam_channel::never()),
        });
        rx
    }

    fn hello(app: &mut App, client: ClientId, window: bool) {
        app.on_msg(AgentMsg::Ui {
            client,
            msg: UiToAgent::Hello {
                protocol: PROTOCOL_VERSION,
                window,
            },
        });
    }

    fn drain(rx: &Receiver<AgentToUi>) -> Vec<AgentToUi> {
        rx.try_iter().collect()
    }

    fn record(app: &mut App, enabled: bool) {
        app.on_msg(AgentMsg::Ui {
            client: 1,
            msg: UiToAgent::Record {
                enabled,
                note: "test".into(),
                device: None,
            },
        });
    }

    #[test]
    fn recording_needs_a_touchpad() {
        let mut app = ui_test_app("record-none");
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        drain(&rx);
        record(&mut app, true);
        assert!(drain(&rx).iter().any(|m| matches!(
            m,
            AgentToUi::Error { message_id, .. } if message_id == "err-recording"
        )));
        assert!(!app.status.recording);
    }

    #[test]
    fn a_recording_starts_stops_and_reports_its_file() {
        let mut app = ui_test_app("record");
        app.devices = vec![DeviceInfo::mock()];
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        drain(&rx);

        record(&mut app, true);
        assert!(app.status.recording);
        record(&mut app, true); // a second start is refused, the first keeps going
        assert!(app.status.recording);
        record(&mut app, false);
        assert!(!app.status.recording);

        let msgs = drain(&rx);
        assert!(msgs.iter().any(|m| matches!(
            m,
            AgentToUi::Error { message_id, .. } if message_id == "err-recording"
        )));
        let saved = msgs.iter().find_map(|m| match m {
            AgentToUi::RecordingSaved { path, .. } => Some(path.clone()),
            _ => None,
        });
        let path = saved.expect("the window is told where the recording is");
        let file = std::fs::File::open(&path).unwrap();
        let read = mp_core::record::read(std::io::BufReader::new(file)).unwrap();
        assert_eq!(read.header.note, "test");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn set_settings_echoes_the_edits_seq_as_reply_to() {
        let mut app = ui_test_app("echo");
        let rx = connect(&mut app, 1);
        hello(&mut app, 1, true);
        drain(&rx);

        app.set_settings(Settings::default(), Some(42));
        app.set_settings(Settings::default(), None);

        let replies: Vec<Option<u64>> = drain(&rx)
            .into_iter()
            .filter_map(|m| match m {
                AgentToUi::SettingsApplied { reply_to, .. } => Some(reply_to),
                _ => None,
            })
            .collect();
        assert_eq!(replies, vec![Some(42), None]);
    }

    #[test]
    fn a_second_settings_window_is_refused_and_the_first_is_brought_to_front() {
        let mut app = ui_test_app("second");
        let first = connect(&mut app, 1);
        hello(&mut app, 1, true);
        let second = connect(&mut app, 2);
        hello(&mut app, 2, true);

        let first_msgs = drain(&first);
        assert!(
            matches!(
                first_msgs.as_slice(),
                [AgentToUi::Welcome { .. }, AgentToUi::Activate { .. }]
            ),
            "the open window is focused: {first_msgs:?}"
        );
        let second_msgs = drain(&second);
        assert!(
            second_msgs.iter().any(|m| matches!(
                m,
                AgentToUi::Error { message_id, .. } if message_id.as_str() == "err-settings-open"
            )),
            "the refused window is told why: {second_msgs:?}"
        );
        assert!(
            !app.clients.contains_key(&2),
            "the refused window is dropped"
        );
        assert!(app.clients.contains_key(&1), "the open window stays");
    }

    #[test]
    fn a_launcher_may_take_over_while_a_settings_window_is_open() {
        let mut app = ui_test_app("launcher");
        let _window = connect(&mut app, 1);
        hello(&mut app, 1, true);
        let launcher = connect(&mut app, 2);
        // The launcher's own Hello, not a hand-written one: the agent must not count it as a window.
        app.on_msg(AgentMsg::Ui {
            client: 2,
            msg: crate::launcher_hello(),
        });

        assert!(
            matches!(drain(&launcher).as_slice(), [AgentToUi::Welcome { .. }]),
            "a one-shot Quit launcher is not a second window"
        );
        assert!(app.clients.contains_key(&2));
        assert!(
            !app.clients[&2].window,
            "a launcher Hello never marks a window"
        );
        assert_eq!(
            app.window_except(None),
            Some(1),
            "the settings window is still client 1"
        );
    }

    // Per test thread: tests run in parallel, and the App calls `launch_settings` on the
    // thread that drives it, so each test sees only its own launches.
    thread_local! {
        static WAIT_LAUNCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    fn count_wait_launch() {
        WAIT_LAUNCHES.with(|n| n.set(n.get() + 1));
    }
    fn wait_launches() -> usize {
        WAIT_LAUNCHES.with(std::cell::Cell::get)
    }

    fn activate_token(msgs: &[AgentToUi]) -> Option<u64> {
        msgs.iter().find_map(|m| match m {
            AgentToUi::Activate { token } => Some(*token),
            _ => None,
        })
    }

    /// A test app whose window-start calls are counted on `WAIT_LAUNCHES`, with one window open.
    fn app_with_window(name: &str) -> (App, Receiver<AgentToUi>) {
        let mut app = ui_test_app(name);
        app.launch_settings = count_wait_launch;
        let window = connect(&mut app, 1);
        hello(&mut app, 1, true);
        (app, window)
    }

    #[test]
    fn an_answered_activate_keeps_the_window_and_starts_nothing() {
        let (mut app, window) = app_with_window("answered");
        let before = wait_launches();
        app.open_settings();
        let token = activate_token(&drain(&window)).expect("the window is asked to show itself");

        app.on_msg(AgentMsg::Ui {
            client: 1,
            msg: UiToAgent::Activated { token },
        });
        app.tick(Instant::now() + crate::activate::ACTIVATE_WAIT * 2);

        assert!(app.clients.contains_key(&1), "an answered window is kept");
        assert_eq!(wait_launches() - before, 0);
    }

    #[test]
    fn a_missing_answer_drops_the_window_and_starts_one_fresh_window_once() {
        let (mut app, window) = app_with_window("unanswered");
        let before = wait_launches();
        app.open_settings();
        let late = Instant::now() + crate::activate::ACTIVATE_WAIT + Duration::from_secs(1);

        app.tick(late);

        assert!(
            !app.clients.contains_key(&1),
            "the unresponsive window is dropped"
        );
        assert!(drain(&window).iter().any(|m| matches!(
            m,
            AgentToUi::Error { message_id, .. }
                if message_id == mp_ipc::protocol::ERR_SETTINGS_UNRESPONSIVE
        )));
        assert_eq!(wait_launches() - before, 1);
        app.tick(late + crate::activate::ACTIVATE_WAIT * 2);
        assert_eq!(
            wait_launches() - before,
            1,
            "exactly one relaunch per unanswered Activate"
        );
    }

    #[test]
    fn a_stale_answer_does_not_keep_an_unanswered_window() {
        let (mut app, window) = app_with_window("stale");
        app.open_settings();
        let token = activate_token(&drain(&window)).unwrap();
        app.on_msg(AgentMsg::Ui {
            client: 1,
            msg: UiToAgent::Activated { token: token + 1 },
        });
        app.tick(Instant::now() + crate::activate::ACTIVATE_WAIT + Duration::from_secs(1));
        assert!(
            !app.clients.contains_key(&1),
            "the stale answer did not count"
        );
    }

    #[test]
    fn a_second_click_while_waiting_sends_one_activate_and_starts_nothing() {
        let (mut app, window) = app_with_window("double");
        let before = wait_launches();
        app.open_settings();
        app.open_settings();
        let activates = drain(&window)
            .iter()
            .filter(|m| matches!(m, AgentToUi::Activate { .. }))
            .count();
        assert_eq!(activates, 1, "a second click does not ask again");
        assert_eq!(wait_launches() - before, 0);
    }

    #[test]
    fn next_wake_is_the_earlier_set_time_or_none() {
        let t = Instant::now();
        let later = t + Duration::from_secs(1);
        assert_eq!(next_wake(Some(later), Some(t)), Some(t));
        assert_eq!(next_wake(Some(t), Some(later)), Some(t));
        assert_eq!(next_wake(Some(t), None), Some(t));
        assert_eq!(next_wake(None, Some(later)), Some(later));
        assert_eq!(next_wake(None, None), None);
    }

    #[test]
    fn a_pending_answer_is_a_wake_point_for_the_run_loop() {
        let (mut app, _window) = app_with_window("wake");
        assert_eq!(app.wake_at(), None, "nothing awaited yet");
        app.open_settings();
        assert!(app.activate.deadline().is_some());
        assert_eq!(app.wake_at(), app.activate.deadline());
    }

    #[test]
    fn a_due_save_is_a_wake_point_for_the_run_loop() {
        let (mut app, _window) = app_with_window("wake-save");
        let due = Instant::now() + Duration::from_millis(500);
        app.save_due = Some(due);
        assert_eq!(app.wake_at(), Some(due));
    }

    #[test]
    fn a_settings_window_is_started_once_and_not_while_one_is_open_or_starting() {
        let mut app = ui_test_app("open");
        let before = LAUNCHES.load(Ordering::SeqCst);

        app.open_settings();
        app.open_settings();
        assert_eq!(
            LAUNCHES.load(Ordering::SeqCst) - before,
            1,
            "still starting"
        );

        let window = connect(&mut app, 1);
        hello(&mut app, 1, true);
        app.open_settings();
        assert_eq!(
            LAUNCHES.load(Ordering::SeqCst) - before,
            1,
            "one is connected"
        );
        assert!(drain(&window)
            .iter()
            .any(|m| matches!(m, AgentToUi::Activate { .. })));

        app.on_msg(AgentMsg::ClientGone { client: 1 });
        app.open_settings();
        assert_eq!(
            LAUNCHES.load(Ordering::SeqCst) - before,
            2,
            "closed, so a new one may start"
        );
    }
}
