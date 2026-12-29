//! Main thread: owns settings (single writer), clients, status; routes everything via channels.

use std::collections::HashMap;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender, TrySendError};
use mp_config::{normalize, KeyChord, Paths, Settings, SettingsStore, SystemPlan, Warning};
use mp_core::{CommandBatch, DeviceInfo};
use mp_ipc::{AgentState, AgentStatus, AgentToUi, Capabilities, UiToAgent, PROTOCOL_VERSION};
use mp_platform::{
    Autostart, AutostartMode, Elevation, Hotkeys, OutputSink, Platform, SingleInstance,
    SuppressPolicy, Suppressor, SystemTouchpad, Tray, TrayCommand,
};

use crate::engine_thread::EngineThread;
use crate::msg::{AgentMsg, ClientId, EngineCtl};
use crate::system::Originals;

/// Bursts of edits (a slider drag) become one disk write.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
/// Retry delays for failed saves and side effects: 1 s, 2 s, 4 s … capped at `BACKOFF_MAX`.
/// Each retry is a timer, never a loop.
const BACKOFF_FIRST: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Reported to each settings window that connects while the originals file is damaged.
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
/// focus change a chance and stays inside the 5 s end-of-session budget.
const FINAL_RELEASE_WAIT: Duration = Duration::from_secs(3);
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
/// The agent thread's inbox (engine, IPC, tray). Bounded so a stalled agent thread cannot grow
/// memory without limit: the engine thread drops visualizer frames and gesture-log entries when
/// it is full and never blocks on it; IPC readers and the tray forwarder wait, which slows their
/// sources. About 8 s of 120 Hz visualizer frames.
const AGENT_QUEUE: usize = 1024;

struct Client {
    tx: Sender<AgentToUi>,
    /// Completed a valid `Hello`, i.e. a settings window. A one-shot `OpenSettings` launcher
    /// never does; a `Quit` launcher does but disconnects at once.
    window: bool,
    session: crate::session::Session,
    frames: bool,
    gestures: bool,
}

/// What the OS-facing parts should hold for the current settings.
struct Desired {
    plan: SystemPlan,
    autostart: AutostartMode,
    hotkey: Option<KeyChord>,
    tray: bool,
    policy: SuppressPolicy,
    enabled: bool,
}

/// What was last pushed to the OS, part by part, so an edit only touches the parts it changed
/// (no registry writes or hook reinstalls while a slider is dragged). A part is recorded only
/// after its side effect succeeded, so a failed one is tried again.
#[derive(Default)]
struct Applied {
    plan: Option<SystemPlan>,
    autostart: Option<AutostartMode>,
    hotkey: Option<Option<KeyChord>>,
    tray: Option<bool>,
    policy: Option<SuppressPolicy>,
    enabled: Option<bool>,
}

/// Delay before the next attempt at a failing operation. Grows with each failure up to
/// `BACKOFF_MAX`; `reset` after a success.
#[derive(Default)]
struct Backoff {
    failures: u32,
}

impl Backoff {
    fn next_delay(&mut self) -> Duration {
        let delay = BACKOFF_FIRST.saturating_mul(1u32 << self.failures.min(6));
        self.failures = self.failures.saturating_add(1);
        delay.min(BACKOFF_MAX)
    }

    fn reset(&mut self) {
        self.failures = 0;
    }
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
    warnings: Vec<Warning>,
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
    elevation: Box<dyn Elevation>,
    suppressor: Box<dyn Suppressor>,
    hotkeys: Box<dyn Hotkeys>,
    tray: Box<dyn Tray>,
    input: Option<Box<dyn mp_platform::InputHandle>>,
    /// Where recordings and logs are written (`Paths::recordings`, `Paths::logs`).
    recordings_dir: std::path::PathBuf,
    logs_dir: std::path::PathBuf,
    /// The recording in progress (`Record`).
    recording: Option<crate::recorder::Recorder>,
    /// Holds the single-instance mutex for the life of the process.
    _instance: Box<dyn SingleInstance>,
}

impl App {
    /// Wire every thread (ARCHITECTURE.md §2). The caller has already claimed the instance.
    /// Returns the app and the channel it drains.
    pub fn start(platform: Platform, paths: Paths) -> Result<(App, Receiver<AgentMsg>), String> {
        let Platform {
            input,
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
        let (settings, warnings) = store.load();
        let settings = Arc::new(settings);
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
        let (in_tx, in_rx) = bounded(256);
        let input_handle = input.start(in_tx).map_err(|e| e.to_string())?;
        let (ctl_tx, ctl_rx) = unbounded();
        let engine_thread = EngineThread::spawn(
            settings.clone(),
            in_rx,
            ctl_rx,
            out_tx,
            agent_tx.clone(),
            crate::engine_thread::Sensors {
                foreground,
                displays,
                keys,
            },
        );

        // ipc + tray
        crate::ipc_server::spawn(agent_tx.clone()).map_err(|e| format!("ipc: {e}"))?;
        let (tray_tx, tray_rx) = unbounded::<TrayCommand>();
        let tray = tray_factory(tray_tx).map_err(|e| e.to_string())?;
        let fwd = agent_tx;
        std::thread::spawn(move || {
            for c in tray_rx {
                if fwd.send(AgentMsg::Tray(c)).is_err() {
                    break;
                }
            }
        });

        let capabilities = system_touchpad
            .capabilities()
            .map(|c| Capabilities {
                haptics: c.haptics,
                click_force: c.click_force,
                live_system_settings: c.live_apply,
            })
            .unwrap_or_default();
        let status = AgentStatus {
            paused: !settings.general.enabled,
            touchpad_present: false,
            elevated: elevation.is_elevated(),
            hook_active: false,
            version: env!("CARGO_PKG_VERSION").into(),
            recording: false,
        };
        let mut app = App {
            store,
            recordings_dir: paths.recordings(),
            logs_dir: paths.logs(),
            recording: None,
            originals: Originals::load(&paths),
            settings,
            warnings,
            devices: Vec::new(),
            status,
            capabilities,
            clients: HashMap::new(),
            settings_launch_until: None,
            activate: Default::default(),
            launch_settings: crate::launch_settings_ui,
            engine: ctl_tx,
            threads: vec![engine_thread, output_thread],
            applied: Applied::default(),
            save_due: None,
            save_backoff: Backoff::default(),
            retry_due: None,
            side_backoff: Backoff::default(),
            system_touchpad,
            autostart,
            elevation,
            suppressor,
            hotkeys,
            tray,
            input: Some(input_handle),
            _instance: instance,
        };
        app.apply_side_effects();
        Ok((app, agent_rx))
    }

    pub fn run(mut self, rx: Receiver<AgentMsg>) {
        loop {
            // Wake for the debounced save or the window's answer deadline, whichever is first.
            let msg = match self.wake_at() {
                Some(due) => match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => {
                        self.tick(Instant::now());
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(m) => m,
                    Err(_) => break,
                },
            };
            if !self.on_msg(msg) {
                break;
            }
        }
        self.shutdown();
    }

    /// Returns false when the agent should quit.
    fn on_msg(&mut self, msg: AgentMsg) -> bool {
        match msg {
            AgentMsg::ClientConnected { client, tx } => {
                self.clients.insert(
                    client,
                    Client {
                        tx,
                        window: false,
                        session: crate::session::Session::default(),
                        frames: false,
                        gestures: false,
                    },
                );
            }
            AgentMsg::ClientGone { client } => {
                self.clients.remove(&client);
                self.activate.on_client_gone(client);
                self.update_tees();
            }
            AgentMsg::Ui { client, msg } => return self.on_ui(client, msg),
            AgentMsg::Tray(cmd) => return self.on_tray(cmd),
            AgentMsg::Devices(devices) => {
                self.status.touchpad_present = !devices.is_empty();
                self.devices = devices.clone();
                self.broadcast(|_| {
                    Some(AgentToUi::Devices {
                        devices: devices.clone(),
                    })
                });
                self.broadcast_status();
            }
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
        }
        true
    }

    fn on_tray(&mut self, cmd: TrayCommand) -> bool {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePaused => self.set_paused(!self.status.paused),
            TrayCommand::Quit | TrayCommand::EndSession => return false,
            // Nothing may stay pressed across a lock screen or sleep; pads re-enumerate on resume.
            TrayCommand::SessionLocked | TrayCommand::Suspend | TrayCommand::Resume => {
                let _ = self.engine.send(EngineCtl::Reset);
            }
            TrayCommand::SessionUnlocked => {}
        }
        true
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
            UiToAgent::SetSettings { settings, seq } => self.set_settings(*settings, seq),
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
                let _ = self.engine.send(EngineCtl::Sandbox {
                    enabled,
                    perform_system_actions,
                });
            }
            UiToAgent::SetPaused { paused } => self.set_paused(paused),
            UiToAgent::SetWorkWithAdminApps { enabled } => {
                let arg = if enabled {
                    "--apply-elevation=on"
                } else {
                    "--apply-elevation=off"
                };
                if let Err(e) = self.elevation.relaunch_elevated(&[arg]) {
                    self.send(
                        client,
                        AgentToUi::Error {
                            message_id: "err-elevation".into(),
                            detail: e.to_string(),
                        },
                    );
                }
            }
            UiToAgent::Record {
                enabled: true,
                note,
            } => self.start_recording(client, note),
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
            UiToAgent::Quit => return false,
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
            recording_end,
        )
    }

    /// Time has passed: flushes a due save, retries a due side effect (a failed attempt schedules
    /// the next one), and drops a window whose answer is overdue and starts a fresh one in its
    /// place (exactly once per overdue `Activate`).
    fn tick(&mut self, now: Instant) {
        if self.save_due.is_some_and(|due| due <= now) {
            self.flush_save();
        }
        if self.recording.as_ref().is_some_and(|r| r.expired(now)) {
            log::info!("recording reached its time limit");
            self.stop_recording();
        }
        if self.retry_due.is_some_and(|due| due <= now) {
            self.apply_side_effects();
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
            self.clients.remove(&client);
            self.update_tees();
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
        self.clients.remove(&client);
        self.ask_window(open, Instant::now());
    }

    /// `seq` is the sender's correlation id. It is echoed to every client, because the reply is
    /// broadcast: each window matches `reply_to` against its own edits (UI_DESIGN.md §7).
    fn set_settings(&mut self, mut s: Settings, seq: Option<u64>) {
        self.warnings = normalize(&mut s);
        self.settings = Arc::new(s);
        self.save_due = Some(Instant::now() + SAVE_DEBOUNCE);
        let _ = self.engine.send(EngineCtl::Settings(self.settings.clone()));
        self.apply_side_effects();
        let settings = Box::new((*self.settings).clone());
        let warnings = self.warnings.clone();
        self.broadcast(|_| {
            Some(AgentToUi::SettingsApplied {
                settings: settings.clone(),
                warnings: warnings.clone(),
                reply_to: seq,
            })
        });
    }

    /// Save the settings if they are pending. A failed save stays pending and is retried after
    /// a delay; shutdown makes one more attempt regardless of the delay.
    fn flush_save(&mut self) {
        if self.save_due.take().is_none() {
            return;
        }
        match self.store.save(&self.settings) {
            Ok(()) => self.save_backoff.reset(),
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

    /// Push settings into the OS-facing pieces, only where they changed. Failures are logged,
    /// never fatal. The first call always runs (it also repairs a moved portable exe's autostart).
    fn apply_side_effects(&mut self) {
        let g = &self.settings.general;
        // `MACPADIFY_LOG` in the environment wins, so a level set for a bug report sticks.
        if std::env::var_os("MACPADIFY_LOG").is_none() {
            log::set_max_level(crate::level_filter(g.log_level));
        }
        let want = Desired {
            plan: SystemPlan::from_settings(&self.settings),
            autostart: match (g.launch_at_login, g.work_with_admin_apps) {
                (false, _) => AutostartMode::Off,
                (true, false) => AutostartMode::User,
                (true, true) => AutostartMode::Elevated,
            },
            hotkey: g.pause_hotkey.clone(),
            tray: g.show_tray_icon,
            policy: crate::suppress_policy(&self.settings),
            enabled: g.enabled,
        };
        let restore_removed = self.settings.general.restore_windows_gestures_on_exit;
        let mut failed = false;

        // With a damaged originals file no Windows setting may change. That is not a transient
        // failure, so it is not retried; the settings window is told once it connects.
        if self.applied.plan.as_ref() != Some(&want.plan) && self.originals.blocked().is_none() {
            match self.originals.apply_plan(
                self.system_touchpad.as_mut(),
                &want.plan,
                restore_removed,
            ) {
                Ok(()) => self.applied.plan = Some(want.plan.clone()),
                Err(e) => {
                    log::warn!("applying Windows touchpad settings failed: {e}");
                    failed = true;
                }
            }
        }
        if self.applied.autostart != Some(want.autostart) {
            let done = self.autostart.mode().ok() == Some(want.autostart)
                || match self.autostart.set_mode(want.autostart) {
                    Ok(()) => true,
                    Err(e) => {
                        log::warn!("autostart: {e}");
                        false
                    }
                };
            if done {
                self.applied.autostart = Some(want.autostart);
            } else {
                failed = true;
            }
        }
        if self.applied.hotkey.as_ref() != Some(&want.hotkey) {
            match self.hotkeys.set_pause_hotkey(want.hotkey.as_ref()) {
                Ok(()) => self.applied.hotkey = Some(want.hotkey.clone()),
                Err(e) => {
                    log::warn!("pause hotkey: {e}");
                    failed = true;
                }
            }
        }
        if self.applied.tray != Some(want.tray) {
            match self.tray.show(want.tray) {
                Ok(()) => self.applied.tray = Some(want.tray),
                Err(e) => {
                    log::warn!("tray: {e}");
                    failed = true;
                }
            }
        }
        if self.applied.policy != Some(want.policy) {
            match self.suppressor.set_policy(want.policy) {
                Ok(()) => self.applied.policy = Some(want.policy),
                Err(e) => {
                    log::warn!(
                        "suppressor: {e} (falls back to Windows engines, SETTINGS_SPEC.md §9.5)"
                    );
                    failed = true;
                }
            }
            self.status.hook_active = self.suppressor.is_active();
        }

        if failed {
            let delay = self.side_backoff.next_delay();
            self.retry_due = Some(Instant::now() + delay);
        } else {
            self.retry_due = None;
            self.side_backoff.reset();
        }

        let enabled_changed = self.applied.enabled != Some(want.enabled);
        self.applied.enabled = Some(want.enabled);
        if enabled_changed {
            self.set_paused(!want.enabled);
        }
    }

    fn set_paused(&mut self, paused: bool) {
        self.status.paused = paused;
        let _ = self.engine.send(EngineCtl::Paused(paused));
        let _ = self.tray.set_paused(paused);
        self.broadcast_status();
    }

    fn update_tees(&mut self) {
        let frames = self.clients.values().any(|c| c.frames);
        let gestures = self.clients.values().any(|c| c.gestures);
        let _ = self.engine.send(EngineCtl::TeeFrames(frames));
        let _ = self.engine.send(EngineCtl::TeeGestures(gestures));
    }

    fn state(&self) -> AgentState {
        AgentState {
            settings: (*self.settings).clone(),
            warnings: self.warnings.clone(),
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
            self.clients.remove(&client);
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
            self.clients.remove(&id);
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

    /// Starts recording the first connected touchpad. One recording at a time.
    fn start_recording(&mut self, client: ClientId, note: String) {
        let started = if self.recording.is_some() {
            Err("a recording is already in progress".to_string())
        } else if let Some(device) = self.devices.first() {
            crate::recorder::Recorder::start(&self.recordings_dir, device, note)
        } else {
            Err("no precision touchpad is connected".to_string())
        };
        match started {
            Ok((recorder, tap)) => {
                let _ = self.engine.send(EngineCtl::Record(Some(tap)));
                self.recording = Some(recorder);
                self.status.recording = true;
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

    /// Stops the recording, if any, and tells every window where it was saved.
    fn stop_recording(&mut self) {
        let Some(recorder) = self.recording.take() else {
            return;
        };
        // The engine drops its tap, which ends the writer; `finish` then waits for the file.
        let _ = self.engine.send(EngineCtl::Record(None));
        let result = recorder.finish();
        self.status.recording = false;
        self.broadcast_status();
        let msg = match result {
            Ok((path, _)) => AgentToUi::RecordingSaved {
                path: path.display().to_string(),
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

    /// Persist, stop input, let the engine and output threads finish (the output thread's final
    /// `release_all` is the stuck-button guard), then restore Windows gestures if configured.
    fn shutdown(mut self) {
        self.flush_save();
        self.input = None;
        let _ = self.engine.send(EngineCtl::Shutdown);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        // The engine has stopped, so its tap is gone and the file can be completed.
        if let Some(recorder) = self.recording.take() {
            if let Err(e) = recorder.finish() {
                log::error!("recording failed: {e}");
            }
        }
        if self.settings.general.restore_windows_gestures_on_exit {
            log::info!("restoring original Windows touchpad settings");
            if let Err(e) = self.originals.restore(self.system_touchpad.as_mut()) {
                match self.originals.restore_retry_hint() {
                    Some(hint) => {
                        log::error!("restoring Windows touchpad settings failed: {e}. {hint}")
                    }
                    None => log::error!("restoring Windows touchpad settings failed: {e}."),
                }
            }
        }
        let _ = self.suppressor.set_policy(SuppressPolicy::default());
        let _ = self.tray.show(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::scratch_paths;
    use crossbeam_channel::{bounded, Receiver};
    use mp_config::SystemTouchpadKey as K;
    use mp_ipc::PROTOCOL_VERSION;
    use mp_platform::mock::{MemorySystemTouchpad, MockOptions};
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
            devices: Vec::new(),
            status: AgentStatus::default(),
            capabilities: Capabilities::default(),
            clients: HashMap::new(),
            settings_launch_until: None,
            activate: Default::default(),
            launch_settings: count_launch,
            engine,
            threads: Vec::new(),
            applied: Applied::default(),
            save_due: None,
            save_backoff: Backoff::default(),
            retry_due: None,
            side_backoff: Backoff::default(),
            system_touchpad: touchpad,
            autostart: p.autostart,
            elevation: p.elevation,
            suppressor: p.suppressor,
            hotkeys: Box::new(hotkeys),
            tray: (p.tray_factory)(tray_tx).unwrap(),
            input: None,
            recordings_dir: paths.recordings(),
            logs_dir: paths.logs(),
            recording: None,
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

        app.shutdown();

        let (saved, _) = SettingsStore::new(paths.settings()).load();
        assert!(!saved.point_click.tap_to_click);
    }

    #[test]
    fn retry_delays_grow_and_stay_bounded() {
        let mut backoff = Backoff::default();
        let delays: Vec<Duration> = (0..10).map(|_| backoff.next_delay()).collect();
        assert_eq!(delays[0], Duration::from_secs(1));
        assert_eq!(delays[1], Duration::from_secs(2));
        assert_eq!(delays[5], Duration::from_secs(32));
        assert!(delays.iter().all(|d| *d <= BACKOFF_MAX));
        assert_eq!(delays[9], BACKOFF_MAX);
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_secs(1));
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
                window: true,
                session: crate::session::Session::default(),
                frames: false,
                gestures: false,
            },
        );

        app.report_originals_problem(7);

        let msg = rx.try_recv().expect("an error is sent");
        assert!(matches!(
            msg,
            AgentToUi::Error { ref message_id, .. } if message_id == ORIGINALS_ERROR
        ));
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
        app.on_msg(AgentMsg::ClientConnected { client, tx });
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
            AgentToUi::RecordingSaved { path } => Some(path.clone()),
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
