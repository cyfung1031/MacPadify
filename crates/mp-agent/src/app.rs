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
    Autostart, AutostartMode, Elevation, Hotkeys, Platform, SingleInstance, SuppressPolicy,
    Suppressor, SystemTouchpad, Tray, TrayCommand,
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
/// Engine → output thread. Backpressure instead of unbounded growth if `SendInput` stalls.
const OUTPUT_QUEUE: usize = 256;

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

pub struct App {
    store: SettingsStore,
    originals: Originals,
    settings: Arc<Settings>,
    warnings: Vec<Warning>,
    devices: Vec<DeviceInfo>,
    status: AgentStatus,
    capabilities: Capabilities,
    clients: HashMap<ClientId, Client>,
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
            hotkeys,
            instance,
            tray_factory,
        } = platform;

        let store = SettingsStore::new(paths.settings());
        // Content and I/O problems come back as defaults plus warnings, so a read-only or broken
        // data folder never stops gestures (docs/SETTINGS_SPEC.md §10).
        let (settings, warnings) = store.load();
        let settings = Arc::new(settings);
        let (agent_tx, agent_rx) = unbounded::<AgentMsg>();

        // output thread: ends (after releasing every button) when the engine thread drops its sender
        let (out_tx, out_rx) = bounded::<CommandBatch>(OUTPUT_QUEUE);
        let output_thread = std::thread::Builder::new()
            .name("output".into())
            .spawn(move || {
                mp_platform::perf::boost_current_thread();
                for cmds in out_rx {
                    if let Err(e) = output.send(&cmds) {
                        log::warn!("output failed: {e}");
                    }
                }
                let _ = output.release_all();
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
            foreground,
            displays,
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
        };
        let mut app = App {
            store,
            originals: Originals::load(&paths),
            settings,
            warnings,
            devices: Vec::new(),
            status,
            capabilities,
            clients: HashMap::new(),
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
            let msg = match self.next_due() {
                Some(due) => match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => {
                        self.run_due(Instant::now());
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

    /// The earliest pending timer, if any.
    fn next_due(&self) -> Option<Instant> {
        [self.save_due, self.retry_due].into_iter().flatten().min()
    }

    /// Run the timers that are due at `now`. A failed attempt schedules the next one.
    fn run_due(&mut self, now: Instant) {
        if self.save_due.is_some_and(|due| due <= now) {
            self.flush_save();
        }
        if self.retry_due.is_some_and(|due| due <= now) {
            self.apply_side_effects();
        }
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
            UiToAgent::Hello { protocol } => {
                let ok = self.clients.get_mut(&client).is_some_and(|c| {
                    let ok = c.session.hello(protocol);
                    c.window = ok;
                    ok
                });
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
            UiToAgent::SetSettings { settings } => self.set_settings(*settings),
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
            UiToAgent::Record { .. } => {
                self.not_yet(client, "[P2] recording raw reports to .mprec")
            }
            UiToAgent::OpenLogsFolder => self.not_yet(client, "[P2] open logs folder"),
            UiToAgent::OpenSettings => self.open_settings(),
            UiToAgent::Quit => return false,
        }
        true
    }

    /// One settings window per session: focus the open one, else start one.
    fn open_settings(&mut self) {
        let windows: Vec<ClientId> = self
            .clients
            .iter()
            .filter(|(_, c)| c.window)
            .map(|(id, _)| *id)
            .collect();
        if windows.is_empty() {
            crate::launch_settings_ui();
        }
        for id in windows {
            self.send(id, AgentToUi::Activate);
        }
    }

    fn set_settings(&mut self, mut s: Settings) {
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

    fn not_yet(&mut self, client: ClientId, what: &str) {
        log::warn!("not implemented yet: {what}");
        self.send(
            client,
            AgentToUi::Error {
                message_id: "err-not-implemented".into(),
                detail: what.into(),
            },
        );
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
    use mp_config::SystemTouchpadKey as K;
    use mp_platform::mock::{MemorySystemTouchpad, MockOptions};
    use std::sync::Mutex;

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
        app.set_settings(off);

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
        app.set_settings(unmanaged);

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

        app.run_due(due - Duration::from_millis(1));
        assert_eq!(
            state.lock().unwrap().values.get(&K::TapEnabled),
            None,
            "not before its time"
        );
        app.run_due(due);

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
        app.run_due(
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
        app.set_settings(s);

        app.run_due(app.save_due.expect("the save is pending"));
        assert!(!paths.settings().is_file());
        std::fs::remove_dir(paths.settings()).unwrap();
        app.run_due(app.save_due.expect("a failed save stays pending"));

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
        app.set_settings(s);
        app.run_due(app.save_due.expect("the save is pending"));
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
}
