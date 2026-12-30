//! Engine thread: InputEvent → FrameAssembler → Engine → ActionMapper → output channel.
//! ARCHITECTURE.md §4–5. Never calls Win32 directly (foreground/DPI go through platform traits).

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Receiver, Select, Sender, TryRecvError, TrySendError};
use mp_actions::{ActionMapper, MapContext};
use mp_config::{PalmRejection, Settings, Shell};
use mp_core::{CommandBatch, DeviceId, DeviceInfo, Direction, Frame, Micros, OutputCommand};
use mp_engine::{
    ClickKind, DevicePipeline, EngineConfig, GestureEvent, GestureKind, Phase, RotateDir,
};
use mp_ipc::GestureLogEntry;
use mp_platform::{Displays, ForegroundApp, InputEvent, KeyWatch};

use crate::handover::Fallback;
use crate::msg::{AgentMsg, EngineCtl, RunMode};
use crate::ownership::ContinuousOwner;
use crate::recorder::RecordTap;

/// Engine deadlines closer than this switch on 1 ms timers (`mp_platform::perf::precise_timers`).
const PRECISE_TIMER_HORIZON: Micros = Micros(20_000);
/// The visualizer needs ~60 fps; frames between are skipped unless the finger count changes.
const TEE_INTERVAL: Micros = Micros(16_000);
/// How long a looked-up foreground app name is reused for the `Change` events of a gesture.
/// A gesture's `Begin` and every one-shot gesture look it up afresh.
const FOREGROUND_REFRESH: Micros = Micros(250_000);

/// Pause before a deadline that did not clear is looked at again.
const STUCK_RETRY: Micros = Micros(1_000);

/// How often a notice that found the agent's inbox full is offered again, while no input arrives.
const NOTICE_RETRY: Micros = Micros(50_000);

/// What the agent has to hear but did not have room for yet. Each kind is kept once, with its
/// latest content, so this cannot grow.
#[derive(Default)]
struct Notices {
    /// The list of touchpads changed (`EngineThread::infos` holds it).
    devices: bool,
    /// Whether a possible touchpad cannot be read, when that changed.
    unavailable: Option<bool>,
    /// The engine panicked, with this message.
    panicked: Option<String>,
    /// The input source ended and delivers nothing any more.
    input_stopped: bool,
}

impl Notices {
    fn any(&self) -> bool {
        self.devices || self.unavailable.is_some() || self.panicked.is_some() || self.input_stopped
    }
}

/// What one [`EngineThread::turn`] did.
#[derive(Debug, PartialEq, Eq)]
enum Turn {
    /// Something was processed; there may be more.
    Worked,
    /// Nothing is left to do until input arrives or this much time has passed.
    Wait(Option<Micros>),
}

/// How often the keyboard is looked at during a drag's release delay. Ctrl goes down well before
/// the C of Ctrl+C, so the button is up in time.
const KEY_POLL: Micros = Micros(10_000);

/// How often the keyboard is looked at while strict palm rejection waits for typing.
const TYPING_POLL: Micros = Micros(20_000);
/// Typing goes on for this long after a key went down.
const TYPING_TAIL: Micros = Micros(500_000);

/// Fires `p`'s deadlines up to `until` in the shared order (`DevicePipeline::run_due`). A
/// deadline that never clears is logged and left pending; the engine thread carries on.
fn run_due(
    p: &mut DevicePipeline,
    until: Micros,
    frames: &mut Vec<Frame>,
    events: &mut Vec<GestureEvent>,
) {
    if let Err(e) = p.run_due(until, frames, events) {
        log::error!("{e}");
    }
}

/// What the engine thread asks the system about while it maps gestures.
pub struct Sensors {
    pub foreground: Box<dyn ForegroundApp>,
    pub displays: Box<dyn Displays>,
    pub keys: Box<dyn KeyWatch>,
    pub shell: Shell,
}

pub struct EngineThread {
    settings: Arc<Settings>,
    /// What is done for Windows besides the settings.
    fallback: Fallback,
    devices: HashMap<DeviceId, DevicePipeline>,
    infos: Vec<DeviceInfo>,
    mapper: ActionMapper,
    /// What the agent wants. The master switch (`general.enabled`) is checked separately, from
    /// the settings themselves ([`EngineThread::idle`]).
    mode: RunMode,
    /// The next input event, taken off the queue so its time can be compared with the deadlines.
    staged: Option<InputEvent>,
    /// An overdue deadline that a tick did not clear: input goes first until it changes.
    stuck: Option<Micros>,
    sandbox: bool,
    perform_system_actions: bool,
    tee_frames: bool,
    tee_gestures: bool,
    /// The recording in progress, if any; reports go to it before any filtering.
    record: Option<RecordTap>,
    foreground: Box<dyn ForegroundApp>,
    /// Last foreground app name and when it was looked up; `None` while no app rule exists.
    foreground_name: Option<String>,
    foreground_at: Option<Micros>,
    displays: Box<dyn Displays>,
    keys: Box<dyn KeyWatch>,
    shell: Shell,
    /// `keys` has been started for the release delay, coasting scroll or touch in progress.
    watching_keys: bool,
    /// The user is typing until then, as far as strict palm rejection is concerned.
    typing_until: Micros,
    output: Sender<CommandBatch>,
    /// The agent's bounded inbox. The engine never blocks on it: the visualizer and the gesture
    /// log are dropped when it is full, everything else waits in `notices`.
    agent: Sender<AgentMsg>,
    notices: Notices,
    /// Reused per report so the steady state does not allocate (ARCHITECTURE.md §11).
    frames: Vec<Frame>,
    events: Vec<GestureEvent>,
    ids: Vec<DeviceId>,
    precise_timers: bool,
    last_tee: Option<(Micros, usize)>,
    /// Which device's continuous gesture owns the shared pointer and mapper.
    continuous: ContinuousOwner,
}

impl EngineThread {
    /// Starts the engine thread. `mode` is the state before the first control message, so no
    /// input is acted on while the agent is still starting up.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        settings: Arc<Settings>,
        mode: RunMode,
        input: Receiver<InputEvent>,
        ctl: Receiver<EngineCtl>,
        output: Sender<CommandBatch>,
        agent: Sender<AgentMsg>,
        sensors: Sensors,
    ) -> std::thread::JoinHandle<()> {
        let mut t = EngineThread::new(settings, mode, output, agent, sensors);
        std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || {
                mp_platform::perf::boost_current_thread();
                t.run(input, ctl)
            })
            .expect("spawn engine thread")
    }

    fn new(
        settings: Arc<Settings>,
        mode: RunMode,
        output: Sender<CommandBatch>,
        agent: Sender<AgentMsg>,
        sensors: Sensors,
    ) -> Self {
        let Sensors {
            foreground,
            displays,
            keys,
            shell,
        } = sensors;
        EngineThread {
            mapper: ActionMapper::new(settings.clone()),
            settings,
            fallback: Fallback::default(),
            devices: HashMap::new(),
            infos: Vec::new(),
            mode,
            staged: None,
            stuck: None,
            sandbox: false,
            perform_system_actions: false,
            tee_frames: false,
            tee_gestures: false,
            record: None,
            foreground,
            foreground_name: None,
            foreground_at: None,
            displays,
            keys,
            shell,
            watching_keys: false,
            typing_until: Micros::ZERO,
            output,
            agent,
            notices: Notices::default(),
            frames: Vec::with_capacity(4),
            events: Vec::with_capacity(8),
            ids: Vec::with_capacity(4),
            precise_timers: false,
            last_tee: None,
            continuous: ContinuousOwner::default(),
        }
    }

    fn run(&mut self, mut input: Receiver<InputEvent>, ctl: Receiver<EngineCtl>) {
        let mut input_ended = false;
        loop {
            // Engine logic panics (including unfilled `todo!`s) must not kill the agent:
            // release buttons, reset, report, keep running (ARCHITECTURE.md §8).
            let step = catch_unwind(AssertUnwindSafe(|| {
                self.flush_notices();
                // Control first, once per turn: a backlog of input cannot delay Shutdown.
                match ctl.try_recv() {
                    Ok(EngineCtl::Shutdown) | Err(TryRecvError::Disconnected) => return None,
                    Ok(EngineCtl::Input(source)) => {
                        input = source;
                        return Some(Turn::Worked);
                    }
                    Ok(c) => {
                        self.on_ctl(c);
                        return Some(Turn::Worked);
                    }
                    Err(TryRecvError::Empty) => {}
                }
                if input_ended {
                    self.lose_input();
                    input_ended = false;
                    return Some(Turn::Worked);
                }
                // The clock is read before the queue, so a report queued by now is seen.
                let now = mp_platform::now();
                Some(match self.turn(&input, now) {
                    // Only here is everything that arrived by `now` processed, so the engine's
                    // state is current when the keyboard is looked at.
                    Turn::Wait(wait) => Turn::Wait(match (wait, self.watch_keys(now)) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    }),
                    turn => turn,
                })
            }));
            // The hook goes by this for the next press, so it is told before the thread sleeps.
            mp_platform::click_gate::claim(self.click_claims());
            let wait = match step {
                Ok(Some(Turn::Worked)) => continue,
                Ok(Some(Turn::Wait(wait))) => self.wait_for(wait),
                Ok(None) => break,
                Err(payload) => {
                    self.recover(payload);
                    continue;
                }
            };
            let precise = wait.is_some_and(|w| w < PRECISE_TIMER_HORIZON);
            if precise != self.precise_timers {
                self.precise_timers = precise;
                mp_platform::perf::precise_timers(precise);
            }
            // No deadline ⇒ sleep until input arrives: zero CPU while nobody touches the pad.
            let mut ready = Select::new();
            ready.recv(&input);
            ready.recv(&ctl);
            match wait {
                Some(w) => {
                    let _ = ready.ready_timeout(Duration::from_micros(w.0));
                }
                None => {
                    ready.ready();
                }
            }
            // Nothing is staged here: `turn` waits only once it has processed everything.
            match input.try_recv() {
                Ok(ev) => self.staged = Some(ev),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    // The input thread died. A normal shutdown never gets here: its control
                    // message comes first. Nothing more is heard of the fingers, so nothing may
                    // stay held; the agent starts the source again (`EngineCtl::Input`).
                    log::warn!("input source stopped");
                    input = crossbeam_channel::never();
                    input_ended = true;
                }
            }
        }
        if self.precise_timers {
            mp_platform::perf::precise_timers(false);
        }
        mp_platform::click_gate::claim(std::iter::empty());
        let cmds = self.mapper.release_all();
        let _ = self.output.send(cmds);
    }

    /// One step: the earliest of the next queued input event and the deadlines due by `now`.
    ///
    /// Input is ordered against deadlines by when it was acquired, not by when this thread gets
    /// to it. After a stall, a report that arrived before a silence deadline is therefore
    /// processed before it, exactly as in replay: a continuous touch is not split. At the same
    /// instant the deadline goes first (`DevicePipeline::push_report`). Deadlines of other devices
    /// up to a report's time run before that report, so a steady stream starves nothing.
    fn turn(&mut self, input: &Receiver<InputEvent>, now: Micros) -> Turn {
        if self.staged.is_none() {
            self.staged = input.try_recv().ok();
        }
        // Device changes carry no time: they take effect in queue order.
        let staged_at = self.staged.as_ref().map(|ev| match ev {
            InputEvent::Report(r) => r.t,
            _ => Micros::ZERO,
        });
        let deadline = self.next_deadline();
        if let Some(d) = deadline {
            if d <= now && staged_at.is_none_or(|t| d < t) && self.stuck != Some(d) {
                self.on_tick(staged_at.map_or(now, |t| t.min(now)));
                self.stuck = self.next_deadline().filter(|next| *next == d);
                return Turn::Worked;
            }
        }
        if let Some(ev) = self.staged.take() {
            self.stuck = None;
            self.on_input(ev);
            return Turn::Worked;
        }
        if self.stuck.take().is_some() {
            return Turn::Wait(Some(STUCK_RETRY));
        }
        Turn::Wait(deadline.map(|d| d.saturating_sub(now)))
    }

    /// How long to sleep: until the next deadline, but not past the next offer of a notice.
    fn wait_for(&self, deadline: Option<Micros>) -> Option<Micros> {
        if self.notices.any() {
            Some(deadline.map_or(NOTICE_RETRY, |d| d.min(NOTICE_RETRY)))
        } else {
            deadline
        }
    }

    /// The touchpads where a press now belongs to a gesture, so that the hook must swallow the click
    /// Windows makes of it.
    fn click_claims(&self) -> impl Iterator<Item = DeviceId> + '_ {
        let claiming = self.devices.iter().filter(|(_, p)| p.engine.claims_click());
        claiming.map(|(id, _)| *id)
    }

    /// Looks at the keyboard where a key press matters: during a drag's release delay and while a
    /// scroll coasts it ends both at once, and during a touch strict palm rejection wants to know
    /// about typing. One place, because looking consumes the key press. Returns when to look
    /// again, or `None` when nothing needs it.
    fn watch_keys(&mut self, now: Micros) -> Option<Micros> {
        let engines = || self.devices.values().map(|p| &p.engine);
        let waiting = engines().any(|e| e.in_release_delay());
        let palms = self.settings.advanced.palm_rejection == PalmRejection::Strict
            && !self.idle()
            && engines().any(|e| e.is_touched());
        self.set_typing(now);
        if !waiting && !palms {
            self.watching_keys = false;
            return None;
        }
        let again = Some(if waiting { KEY_POLL } else { TYPING_POLL });
        if !self.watching_keys {
            self.watching_keys = true;
            self.keys.start();
            return again;
        }
        if !self.keys.pressed() {
            return again;
        }
        self.typing_until = Micros(now.0.saturating_add(TYPING_TAIL.0));
        self.set_typing(now);
        let ids: Vec<DeviceId> = self.devices.keys().copied().collect();
        for id in ids {
            let mut events = Vec::new();
            if let Some(p) = self.devices.get_mut(&id) {
                p.engine.end_release_delay(now, &mut events);
            }
            self.dispatch(id, &events);
        }
        self.watching_keys = palms;
        palms.then_some(TYPING_POLL)
    }

    /// Tells the engines whether the user is typing at `now`.
    fn set_typing(&mut self, now: Micros) {
        let typing = now < self.typing_until;
        for p in self.devices.values_mut() {
            p.engine.set_typing(typing);
        }
    }

    /// What the engine of `info` should recognize now.
    fn config_for(&self, info: &DeviceInfo) -> EngineConfig {
        let cfg = EngineConfig::compile(&self.settings, info);
        let cfg = if self.mode == RunMode::Full && self.device_enabled(info.id) {
            cfg
        } else {
            cfg.basics()
        };
        self.fallback.add_to(cfg)
    }

    /// Engine, assembler and mapper switch together (review INT-02): the engine cancels its
    /// gesture and forgets its contacts, so the assembler drops its contact set and partial frame
    /// too (its lift silences are the fixed `LIFT_SILENCE` and `LIFT_SILENCE_PROVEN`, not a
    /// setting). The same physical input then behaves exactly as after a replug. Call it with the
    /// new settings or mode in place; what is cancelled is still released by the mapper.
    fn reconfigure(&mut self) {
        let now = clock();
        for info in self.infos.clone() {
            let cfg = self.config_for(&info);
            let Some(p) = self.devices.get_mut(&info.id) else {
                continue;
            };
            let mut events = Vec::new();
            p.assembler.reset();
            p.engine.set_config(cfg, now, &mut events);
            self.dispatch(info.id, &events);
        }
    }

    fn next_deadline(&self) -> Option<Micros> {
        self.devices
            .values()
            .filter_map(DevicePipeline::next_deadline)
            .min()
    }

    /// Drops device `id`'s pipeline and releases whatever it held. Its engine is reset, which
    /// emits `Cancel` for an active gesture, and the mapper releases the button on that. If the
    /// device owned continuous output, ownership is cleared and everything is released even when
    /// no `Cancel` arrived, so a dropped owner never leaves the primary button down. A recording
    /// of it ends too: what comes back, even at once, is a new session of the device.
    fn teardown_device(&mut self, id: DeviceId) {
        if let Some(tap) = self.record.take_if(|tap| tap.device() == id) {
            tap.lost();
        }
        if let Some(mut p) = self.devices.remove(&id) {
            let mut events = Vec::new();
            p.engine.reset(clock(), &mut events);
            self.dispatch(id, &events);
        }
        if self.continuous.owner() == Some(id) {
            // The engine's Cancel should have ended it; never leave a lost device's button held.
            self.continuous.clear();
            let cmds = self.mapper.release_all();
            let _ = self.output.send(cmds);
        }
    }

    /// The input source is gone: every touchpad is, as if unplugged, and the agent is told.
    fn lose_input(&mut self) {
        for id in self.infos.iter().map(|d| d.id).collect::<Vec<_>>() {
            self.teardown_device(id);
        }
        self.infos.clear();
        self.notices.devices = true;
        self.notices.unavailable = None;
        self.notices.input_stopped = true;
        self.flush_notices();
    }

    fn on_input(&mut self, ev: InputEvent) {
        match ev {
            InputEvent::DeviceAdded(info) => {
                // WM_INPUT_DEVICE_CHANGE can repeat an arrival, even mid-gesture. An identical
                // repeat changes nothing, so the live pipeline and any gesture it owns carry on.
                // A changed one (layout, caps) replaces the pipeline, after the old one is torn
                // down exactly as on removal.
                if self.infos.contains(&info) {
                    return;
                }
                self.teardown_device(info.id);
                self.infos.retain(|d| d.id != info.id);
                self.infos.push(info.clone());
                let cfg = self.config_for(&info);
                self.devices.insert(info.id, DevicePipeline::new(info, cfg));
                self.notices.devices = true;
                self.flush_notices();
            }
            InputEvent::DeviceRemoved(id) => {
                self.teardown_device(id);
                self.infos.retain(|d| d.id != id);
                self.notices.devices = true;
                self.flush_notices();
            }
            InputEvent::DeviceUnavailable(now) => {
                self.notices.unavailable = Some(now);
                self.flush_notices();
            }
            InputEvent::Report(report) => {
                // Recorded as the device sent it, paused or not: the recording is for replay.
                if let Some(tap) = self.record.as_mut() {
                    tap.offer(&report);
                }
                if self.idle() {
                    return;
                }
                if self.typing_until > Micros::ZERO {
                    self.set_typing(report.t);
                }
                let Some(p) = self.devices.get_mut(&report.device) else {
                    return;
                };
                let mut frames = std::mem::take(&mut self.frames);
                let mut events = std::mem::take(&mut self.events);
                // Deadlines up to this report's time come first, in time order, exactly as the
                // offline pipeline (replay, tests) runs them: it is the same code.
                if let Err(e) = p.push_report(&report, &mut frames, &mut events) {
                    log::error!("{e}");
                }
                if self.tee_frames {
                    for f in &frames {
                        self.tee_frame(f);
                    }
                }
                self.dispatch(report.device, &events);
                frames.clear();
                events.clear();
                self.frames = frames;
                self.events = events;
            }
        }
    }

    fn tee_frame(&mut self, f: &Frame) {
        let touching = f.touching().count();
        let due = self
            .last_tee
            .is_none_or(|(t, n)| n != touching || f.t.0.saturating_sub(t.0) >= TEE_INTERVAL.0);
        if due {
            self.last_tee = Some((f.t, touching));
            // Best effort, like the gesture log.
            let _ = self.agent.try_send(AgentMsg::Frame(f.clone()));
        }
    }

    /// Whether nothing at all is done: switched off in the settings, or by the agent.
    fn idle(&self) -> bool {
        self.mode == RunMode::Off || !self.settings.general.enabled
    }

    fn device_enabled(&self, id: DeviceId) -> bool {
        if self.settings.devices.is_empty() {
            return true;
        }
        let Some(info) = self.infos.iter().find(|d| d.id == id) else {
            return true;
        };
        self.settings
            .devices
            .get(&info.key)
            .is_none_or(|o| o.enabled)
    }

    fn on_tick(&mut self, now: Micros) {
        let mut frames = std::mem::take(&mut self.frames);
        let mut events = std::mem::take(&mut self.events);
        let mut ids = std::mem::take(&mut self.ids);
        ids.extend(self.devices.keys());
        for id in ids.drain(..) {
            let Some(p) = self.devices.get_mut(&id) else {
                continue;
            };
            run_due(p, now, &mut frames, &mut events);
            if self.tee_frames {
                for f in &frames {
                    self.tee_frame(f);
                }
            }
            frames.clear();
            self.dispatch(id, &events);
            events.clear();
        }
        self.ids = ids;
        self.frames = frames;
        self.events = events;
    }

    fn on_ctl(&mut self, c: EngineCtl) {
        match c {
            EngineCtl::Settings(s, fallback) => {
                self.settings = s.clone();
                self.fallback = fallback;
                self.reconfigure();
                self.mapper.set_settings(s);
                if !self.settings.general.enabled {
                    self.reset_all();
                }
            }
            EngineCtl::Run(mode) => {
                if self.mode == mode {
                    return;
                }
                self.mode = mode;
                self.reconfigure();
                if mode == RunMode::Off {
                    self.reset_all();
                }
            }
            EngineCtl::Reset => self.reset_all(),
            EngineCtl::Sandbox {
                enabled,
                perform_system_actions,
            } => {
                self.sandbox = enabled;
                self.perform_system_actions = perform_system_actions;
            }
            EngineCtl::TeeFrames(on) => self.tee_frames = on,
            EngineCtl::TeeGestures(on) => self.tee_gestures = on,
            EngineCtl::Record(tap) => {
                self.record = tap;
                // The agent picked from its list, which can be older than the last unplug.
                let gone = |tap: &mut RecordTap| self.infos.iter().all(|d| d.id != tap.device());
                if let Some(tap) = self.record.take_if(gone) {
                    tap.lost();
                    self.notices.devices = true;
                    self.flush_notices();
                }
            }
            EngineCtl::Input(_) | EngineCtl::Shutdown => unreachable!("handled in run"),
        }
    }

    /// Maps `events` of device `source`. Continuous events pass only for the device that owns
    /// continuous output (see `ownership`).
    fn dispatch(&mut self, source: DeviceId, events: &[GestureEvent]) {
        if events.is_empty() {
            return;
        }
        self.refresh_foreground(events);
        let device = self
            .infos
            .iter()
            .find(|d| d.id == source)
            .and_then(|info| self.settings.devices.get(&info.key));
        // Only motion is scaled, so a tap, a swipe or a press costs no system calls here.
        let dpi = if events.iter().any(|e| e.phase == Phase::Change) {
            self.displays.dpi_at_cursor()
        } else {
            0.0
        };
        let ctx = MapContext {
            foreground_process: self.foreground_name.as_deref(),
            dpi,
            shell: self.shell,
            sandbox: self.sandbox && !self.perform_system_actions,
            device,
        };
        for ev in events {
            if !self.continuous.admit(source, ev) {
                continue;
            }
            let mapped = self.mapper.map(ev, &ctx);
            let gesture = self.tee_gestures.then(|| gesture_id(ev)).flatten();
            if let Some(gesture) = gesture {
                let entry = GestureLogEntry {
                    t_ms: ev.t.0 / 1000,
                    gesture,
                    binding: mapped.binding_key.map(str::to_string),
                    action: mapped.action.clone(),
                    skipped_in_sandbox: mapped.skipped_in_sandbox,
                };
                // The log is best effort: dropped, not queued, when the agent is behind.
                let _ = self.agent.try_send(AgentMsg::Gesture(entry));
            }
            if !mapped.commands.is_empty() {
                let _ = self.output.send(mapped.commands);
            }
        }
    }

    /// Looks up the foreground app for `events` when an app rule could match it: on a gesture's
    /// `Begin`, on a one-shot gesture, and otherwise at most every [`FOREGROUND_REFRESH`]. With
    /// no app rules nothing is looked up, so the common case costs no system call and no
    /// allocation.
    fn refresh_foreground(&mut self, events: &[GestureEvent]) {
        if self.settings.app_rules.is_empty() {
            self.foreground_name = None;
            self.foreground_at = None;
            return;
        }
        // Event time, not the wall clock: the same input always looks up at the same points.
        let now = events[0].t;
        let starts = events
            .iter()
            .any(|e| matches!(e.phase, Phase::Begin | Phase::Discrete));
        let stale = self
            .foreground_at
            .is_none_or(|t| now.saturating_sub(t) >= FOREGROUND_REFRESH);
        if starts || stale {
            self.foreground_name = self.foreground.process_name();
            self.foreground_at = Some(now);
        }
    }

    /// Offers the agent what it must see (device list, engine panic), without blocking the engine
    /// thread: the agent may have stopped reading because it shuts down and joins this thread.
    /// What finds no room stays in `notices` and is offered again until it does.
    fn flush_notices(&mut self) {
        // An agent that is gone counts as told. The devices go before "unavailable", which only
        // means something while there is none.
        let told = |msg| !matches!(self.agent.try_send(msg), Err(TrySendError::Full(_)));
        while self.notices.any() && !self.agent.is_full() {
            let n = &mut self.notices;
            if let Some(detail) = n.panicked.take() {
                if !told(AgentMsg::EnginePanicked(detail.clone())) {
                    n.panicked = Some(detail);
                }
            } else if n.devices {
                n.devices = !told(AgentMsg::Devices(self.infos.clone()));
            } else if n.input_stopped {
                n.input_stopped = !told(AgentMsg::InputStopped);
            } else if let Some(now) = n.unavailable {
                if told(AgentMsg::DeviceUnavailable(now)) {
                    n.unavailable = None;
                }
            }
        }
    }

    fn reset_all(&mut self) {
        let now = clock();
        let ids: Vec<DeviceId> = self.devices.keys().copied().collect();
        for id in ids {
            let mut events = Vec::new();
            if let Some(p) = self.devices.get_mut(&id) {
                p.engine.reset(now, &mut events);
                p.assembler.reset();
            }
            self.dispatch(id, &events);
        }
        self.continuous.clear();
        let cmds = self.mapper.release_all();
        let _ = self.output.send(cmds);
    }

    fn recover(&mut self, payload: Box<dyn std::any::Any + Send>) {
        let msg = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "unknown panic".into());
        log::error!("engine panicked: {msg}");
        // In order with everything already queued: the panic hook leaves this to the output thread.
        let mut release = CommandBatch::new();
        release.push(OutputCommand::ReleaseAll);
        let _ = self.output.send(release);
        // A panicking pipeline is rebuilt from scratch; the device stays registered.
        for info in &self.infos {
            let cfg = self.config_for(info);
            self.devices
                .insert(info.id, DevicePipeline::new(info.clone(), cfg));
        }
        self.mapper = ActionMapper::new(self.settings.clone());
        self.continuous.clear();
        self.notices.panicked = Some(msg);
        self.flush_notices();
    }
}

/// The time for what the agent asks of the engine. Input has the same clock.
#[cfg(not(test))]
use mp_platform::now as clock;
#[cfg(test)]
use tests::clock;

/// What the gesture log calls `ev`. The settings window translates it (`mp-settings` `gesture_text`).
/// A gesture that goes on for a while is logged when it begins, a drag also when it ends.
fn gesture_id(ev: &GestureEvent) -> Option<String> {
    let dir = |d: Direction| match d {
        Direction::Up => "up",
        Direction::Down => "down",
        Direction::Left => "left",
        Direction::Right => "right",
    };
    let starts = matches!(ev.phase, Phase::Begin | Phase::Discrete);
    Some(match ev.kind {
        GestureKind::Drag { .. } => match ev.phase {
            Phase::Begin => "drag:begin".into(),
            Phase::End | Phase::Cancel => "drag:end".into(),
            Phase::Change | Phase::Discrete => return None,
        },
        _ if !starts => return None,
        GestureKind::PointerMove { .. } => "pointer".into(),
        GestureKind::Tap { fingers } => format!("tap:{fingers}"),
        GestureKind::DoubleTap { .. } => "double_tap".into(),
        GestureKind::Click { kind } => match kind {
            ClickKind::Secondary => "click:corner".into(),
            ClickKind::Middle => "click:three".into(),
            ClickKind::Force => "click:force".into(),
        },
        GestureKind::Scroll { .. } => "scroll".into(),
        GestureKind::PageSwipe { dir: d, .. } => format!("pages:{}", dir(d)),
        GestureKind::Pinch { .. } => "pinch".into(),
        GestureKind::Rotate { dir } => match dir {
            RotateDir::Clockwise => "rotate:cw".into(),
            RotateDir::CounterClockwise => "rotate:ccw".into(),
        },
        GestureKind::Swipe { fingers, dir: d }
        | GestureKind::Follow {
            fingers, dir: d, ..
        } => format!("swipe:{fingers}:{}", dir(d)),
        GestureKind::EdgeSwipeFromRight => "edge".into(),
        GestureKind::ThumbPinch { inward: true } => "thumb:in".into(),
        GestureKind::ThumbPinch { inward: false } => "thumb:out".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{bounded, unbounded, Receiver};
    use mp_core::{Button, DeviceKey, RawContact, RawContacts, RawReport, LIFT_SILENCE};
    use mp_engine::{GestureKind, Phase};
    use mp_platform::mock::{MockDisplays, MockForeground, MockKeyWatch};

    const MS: u64 = 1_000;

    fn linear_drag() -> Settings {
        let mut s = Settings::default();
        s.dragging.cursor_acceleration = 0.0;
        s
    }

    /// Every engine of a test starts with these, so this is where its clock is stopped.
    fn mock_sensors() -> Sensors {
        FIXED.set(Some(Micros(0)));
        Sensors {
            foreground: Box::new(MockForeground),
            displays: Box::new(MockDisplays),
            keys: Box::new(MockKeyWatch::default()),
            shell: Shell::default(),
        }
    }

    thread_local! {
        /// The tests write the times of their input down, so the time of the process, which goes on
        /// meanwhile, must not get in between. A thread the tests start has the real one.
        static FIXED: std::cell::Cell<Option<Micros>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn clock() -> Micros {
        FIXED.get().unwrap_or_else(mp_platform::now)
    }

    fn thread(settings: Settings) -> (EngineThread, Receiver<CommandBatch>) {
        let (out_tx, out_rx) = unbounded();
        let (agent_tx, _agent_rx) = unbounded();
        let t = EngineThread::new(
            Arc::new(settings),
            RunMode::Full,
            out_tx,
            agent_tx,
            mock_sensors(),
        );
        (t, out_rx)
    }

    fn device(id: u64) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId(id),
            key: DeviceKey::new(0, id as u16, "mock"),
            ..DeviceInfo::mock()
        }
    }

    /// Three fingers at `x0 + dx` (raw units), all touching unless `lift`.
    fn hand(dev: u64, t: u64, x0: i32, lift: bool) -> InputEvent {
        let mut contacts = RawContacts::new();
        for i in 0..3u32 {
            contacts.push(RawContact {
                id: i,
                x: x0 + 100 * i as i32,
                y: 300,
                tip: !lift,
                confidence: true,
                width: None,
                height: None,
                pressure: None,
            });
        }
        InputEvent::Report(RawReport {
            device: DeviceId(dev),
            t: Micros(t),
            scan_time: None,
            contact_count: Some(3),
            contacts,
            button: false,
        })
    }

    /// Down, 100 ms still, then `steps` reports of +10 raw (1 mm) each; returns the next time
    /// and x.
    fn start_drag(t: &mut EngineThread, dev: u64, t0: u64, steps: u64) -> (u64, i32) {
        let mut now = t0;
        let mut x = 200;
        for _ in 0..13 {
            t.on_input(hand(dev, now, x, false));
            now += 8 * MS;
        }
        for _ in 0..steps {
            x += 10;
            t.on_input(hand(dev, now, x, false));
            now += 8 * MS;
        }
        (now, x)
    }

    /// The input thread died during a drag: the button goes up at once, and the agent hears that
    /// every touchpad is gone and why.
    #[test]
    fn a_lost_input_source_releases_the_drag_and_is_reported() {
        let (out_tx, out_rx) = unbounded();
        let (agent_tx, agent_rx) = unbounded();
        let mut t = EngineThread::new(
            Arc::new(linear_drag()),
            RunMode::Full,
            out_tx,
            agent_tx,
            mock_sensors(),
        );
        t.on_input(InputEvent::DeviceAdded(device(1)));
        start_drag(&mut t, 1, 1_000_000, 10);
        assert_eq!(buttons(&out_rx), [true]);
        agent_rx.try_iter().for_each(drop);

        t.lose_input();
        assert_eq!(buttons(&out_rx), [false]);
        let told: Vec<AgentMsg> = agent_rx.try_iter().collect();
        assert!(matches!(&told[..],
            [AgentMsg::Devices(d), AgentMsg::InputStopped] if d.is_empty()));
    }

    /// The whole thread: after the source ended it takes over a new one and hears its touchpads.
    #[test]
    fn the_engine_reads_from_a_source_that_was_started_again() {
        let (input, input_rx) = bounded(8);
        let (ctl, ctl_rx) = unbounded();
        let (out, _out_rx) = unbounded();
        let (agent_tx, agent_rx) = unbounded();
        let engine = EngineThread::spawn(
            Arc::new(Settings::default()),
            RunMode::Full,
            input_rx,
            ctl_rx,
            out,
            agent_tx,
            mock_sensors(),
        );
        let next = || agent_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        input.send(InputEvent::DeviceAdded(device(1))).unwrap();
        assert!(matches!(next(), AgentMsg::Devices(d) if d.len() == 1));
        drop(input);
        assert!(matches!(next(), AgentMsg::Devices(d) if d.is_empty()));
        assert!(matches!(next(), AgentMsg::InputStopped));

        let (input, input_rx) = bounded(8);
        ctl.send(EngineCtl::Input(input_rx)).unwrap();
        input.send(InputEvent::DeviceAdded(device(2))).unwrap();
        assert!(matches!(next(), AgentMsg::Devices(d) if d[0].id == DeviceId(2)));

        // A normal stop is not a loss: the message comes before the source ends.
        ctl.send(EngineCtl::Shutdown).unwrap();
        drop(input);
        engine.join().unwrap();
        assert!(agent_rx.try_recv().is_err());
    }

    fn buttons(rx: &Receiver<CommandBatch>) -> Vec<bool> {
        rx.try_iter()
            .flatten()
            .filter_map(|c| match c {
                OutputCommand::Button {
                    button: Button::Primary,
                    down,
                } => Some(down),
                _ => None,
            })
            .collect()
    }

    fn moves(rx: &Receiver<CommandBatch>) -> usize {
        rx.try_iter()
            .flatten()
            .filter(|c| matches!(c, OutputCommand::Move { .. }))
            .count()
    }

    fn at(ev: InputEvent) -> Micros {
        match ev {
            InputEvent::Report(r) => r.t,
            _ => Micros::ZERO,
        }
    }

    /// Runs turns at time `now` until the thread would wait.
    fn settle_at(t: &mut EngineThread, input: &Receiver<InputEvent>, now: Micros) {
        for _ in 0..10_000 {
            if let Turn::Wait(_) = t.turn(input, now) {
                return;
            }
        }
        panic!("the backlog does not end");
    }

    /// MP-26: the agent picked the touchpad from a list that was older than its unplug. The
    /// recording ends at once, and the agent hears of it.
    #[test]
    fn a_recording_of_a_touchpad_that_is_gone_ends_at_once() {
        let (mut t, _out) = thread(Settings::default());
        let (agent, inbox) = unbounded();
        t.agent = agent;
        let paths = crate::system::scratch_paths("record-gone");
        let (recorder, tap) =
            crate::recorder::Recorder::start(&paths.recordings(), &device(2), String::new())
                .unwrap();
        t.on_input(InputEvent::DeviceAdded(device(1)));
        inbox.try_iter().for_each(drop);
        t.on_ctl(EngineCtl::Record(Some(tap)));
        assert!(recorder.is_lost());
        assert!(matches!(inbox.try_recv(), Ok(AgentMsg::Devices(d)) if d.len() == 1));
        assert!(recorder.finish().unwrap().disconnected);
        let _ = std::fs::remove_dir_all(&paths.root);
    }

    /// MP-15: reports that waited in the queue while the thread was held up are processed at the
    /// times they arrived. The drag is the same as with a prompt thread, and as in replay.
    #[test]
    fn a_late_worker_orders_queued_reports_before_later_deadlines() {
        let mut reports = Vec::new();
        for i in 0..60u64 {
            let x = 200 + 10 * i.saturating_sub(13) as i32;
            reports.push(hand(1, 1_000 * MS + i * 8 * MS, x, false));
        }
        let end = Micros(1_000 * MS + 59 * 8 * MS);
        let run = |stall_every: usize| {
            let (mut t, rx) = thread(linear_drag());
            let (tx, input) = unbounded();
            tx.send(InputEvent::DeviceAdded(device(1))).unwrap();
            for chunk in reports.chunks(stall_every) {
                let last = chunk.last().cloned().map(at).unwrap();
                chunk.iter().for_each(|r| tx.send(r.clone()).unwrap());
                // The thread wakes up just before the next report, with everything queued.
                settle_at(&mut t, &input, Micros(last.0 + 7 * MS));
            }
            // A true gap: the lift is due 40 ms after the last report, and not earlier.
            settle_at(&mut t, &input, Micros(end.0 + LIFT_SILENCE.0 - 1));
            assert!(t.devices[&DeviceId(1)].assembler.next_deadline().is_some());
            settle_at(&mut t, &input, end + LIFT_SILENCE);
            assert!(t.devices[&DeviceId(1)].assembler.next_deadline().is_none());
            settle_at(&mut t, &input, Micros(end.0 + 5_000 * MS));
            rx.try_iter().flatten().collect::<Vec<OutputCommand>>()
        };
        let prompt = run(1);
        assert!(prompt.len() > 10);
        for stall in [2, 7, 30, 60] {
            assert_eq!(run(stall), prompt, "stalled for {stall} reports");
        }
    }

    /// MP-24: offline replay gives the commands the agent gives, with a touchpad whose own drag
    /// settings differ sharply from the global ones, and nothing for one that is switched off.
    #[test]
    fn replay_matches_the_agent_for_a_touchpad_with_its_own_settings() {
        for enabled in [true, false] {
            let mut s = Settings::default();
            s.dragging.cursor_speed = 0.1;
            let pad = mp_config::DeviceOverrides {
                enabled,
                dragging_cursor_speed: Some(1.0),
                dragging_cursor_acceleration: Some(0.0),
                ..Default::default()
            };
            s.devices.insert(device(1).key, pad);
            let reports: Vec<RawReport> = (0..60u64)
                .map(|i| {
                    let x = 200 + 5 * i.saturating_sub(13) as i32;
                    match hand(1, i * 8 * MS, x, i == 59) {
                        InputEvent::Report(r) => r,
                        _ => unreachable!(),
                    }
                })
                .collect();

            let (mut t, rx) = thread(s.clone());
            let (tx, input) = unbounded();
            tx.send(InputEvent::DeviceAdded(device(1))).unwrap();
            for r in &reports {
                tx.send(InputEvent::Report(r.clone())).unwrap();
            }
            settle_at(&mut t, &input, Micros(10_000 * MS));
            let live: Vec<OutputCommand> = rx.try_iter().flatten().collect();

            let options = mp_replay::Options::default();
            let steps = reports.into_iter().map(Ok);
            let replayed: Vec<OutputCommand> =
                mp_replay::replay_commands(device(1), s, &options, steps)
                    .unwrap()
                    .into_iter()
                    .flat_map(|(_, mapped)| mapped.commands)
                    .collect();
            assert_eq!(replayed, live, "enabled: {enabled}");
            assert_eq!(live.is_empty(), !enabled);
        }
    }

    /// A backlog of one device does not hold back another device's deadline.
    #[test]
    fn a_backlog_of_one_device_does_not_starve_another_devices_deadline() {
        let (mut t, _rx) = thread(linear_drag());
        let (tx, input) = unbounded();
        for id in [1, 2] {
            tx.send(InputEvent::DeviceAdded(device(id))).unwrap();
        }
        let t0 = 1_000 * MS;
        tx.send(hand(2, t0, 200, false)).unwrap();
        for i in 1..=50 {
            tx.send(hand(1, t0 + i * 8 * MS, 200, false)).unwrap();
        }
        let now = Micros(t0 + 400 * MS);
        let mut turns = 0;
        while !t.devices.contains_key(&DeviceId(2))
            || turns < 4
            || t.devices[&DeviceId(2)].assembler.next_deadline().is_some()
        {
            t.turn(&input, now);
            turns += 1;
            assert!(turns < 20, "device 2 lifts after 40 ms worth of reports");
        }
        assert!(input.len() > 30, "most of the backlog is still queued");
    }

    /// MP-05: with the master switch off nothing is acted on, whatever the pause state says, and
    /// switching off in mid-drag releases once.
    #[test]
    fn the_master_switch_outranks_resume() {
        let mut off = linear_drag();
        off.general.enabled = false;
        let (mut t, rx) = thread(off);
        t.on_input(InputEvent::DeviceAdded(device(1)));
        t.on_ctl(EngineCtl::Run(RunMode::Full));
        start_drag(&mut t, 1, 1_000 * MS, 10);
        assert!(buttons(&rx).is_empty(), "off, although not paused");

        t.on_ctl(EngineCtl::Settings(
            Arc::new(linear_drag()),
            Fallback::default(),
        ));
        start_drag(&mut t, 1, 5_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true]);
        let mut off = linear_drag();
        off.general.enabled = false;
        t.on_ctl(EngineCtl::Settings(Arc::new(off), Fallback::default()));
        assert_eq!(buttons(&rx), vec![false]);
        start_drag(&mut t, 1, 9_000 * MS, 10);
        assert!(buttons(&rx).is_empty());
    }

    #[test]
    fn a_thread_that_starts_paused_ignores_input_until_resumed() {
        let (out_tx, rx) = unbounded();
        let (agent_tx, _agent_rx) = unbounded();
        let mut t = EngineThread::new(
            Arc::new(linear_drag()),
            RunMode::Basics,
            out_tx,
            agent_tx,
            mock_sensors(),
        );
        t.on_input(InputEvent::DeviceAdded(device(1)));
        start_drag(&mut t, 1, 1_000 * MS, 10);
        assert!(buttons(&rx).is_empty());
        t.on_ctl(EngineCtl::Run(RunMode::Full));
        start_drag(&mut t, 1, 5_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true]);
    }

    /// The real loop, with a clock running: it ends on Shutdown although input keeps coming, and
    /// survives the input source going away.
    #[test]
    fn shutdown_is_served_with_input_queued_or_gone() {
        for gone in [false, true] {
            let (mut t, _rx) = thread(linear_drag());
            let (tx, input) = unbounded();
            let (ctl_tx, ctl) = unbounded();
            tx.send(InputEvent::DeviceAdded(device(1))).unwrap();
            for i in 0..1_000 {
                tx.send(hand(1, i * 8 * MS, 200, false)).unwrap();
            }
            let tx = (!gone).then_some(tx);
            let worker = std::thread::spawn(move || t.run(input, ctl));
            std::thread::sleep(Duration::from_millis(50));
            ctl_tx.send(EngineCtl::Shutdown).unwrap();
            worker.join().unwrap();
            drop(tx);
        }
    }

    /// Review INT-01: device B's drag never presses, moves or releases while device A's drag owns
    /// the pointer, and removing B leaves A's drag alone. A's drag ends exactly once.
    #[test]
    fn second_device_cannot_take_over_or_end_the_first_devices_drag() {
        let (mut t, rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        t.on_input(InputEvent::DeviceAdded(device(2)));
        let (mut now, a_x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true], "A presses once");

        // A holds still and keeps reporting while B rests, drags, lifts and its release delay
        // runs out; then B is unplugged.
        let mut b_x = 200;
        for i in 0..100 {
            t.on_input(hand(1, now, a_x, false));
            if (13..33).contains(&i) {
                b_x += 10;
            }
            t.on_input(hand(2, now + MS, b_x, i >= 33));
            now += 8 * MS;
            t.on_tick(Micros(now));
        }
        t.on_input(InputEvent::DeviceRemoved(DeviceId(2)));
        let out: Vec<OutputCommand> = rx.try_iter().flatten().collect();
        assert!(
            out.iter()
                .all(|c| !matches!(c, OutputCommand::Button { .. })),
            "B must not press or release: {out:?}"
        );
        assert!(
            out.iter().all(|c| !matches!(c, OutputCommand::Move { .. })),
            "B must not move the pointer, and A held still: {out:?}"
        );

        // A continues: it still moves the pointer, then ends with one release.
        let mut x = a_x;
        for _ in 0..5 {
            x += 10;
            t.on_input(hand(1, now, x, false));
            now += 8 * MS;
        }
        assert!(moves(&rx) > 0, "A still moves after B left");
        t.on_input(hand(1, now, x, true));
        t.on_tick(Micros(now + 2_000 * MS));
        assert_eq!(buttons(&rx), vec![false], "A releases exactly once");
    }

    /// Counts lookups; always reports `name`.
    struct CountingForeground {
        name: &'static str,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl ForegroundApp for CountingForeground {
        fn process_name(&mut self) -> Option<String> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(self.name.to_owned())
        }
    }

    fn counted_thread(
        settings: Settings,
        name: &'static str,
    ) -> (
        EngineThread,
        Receiver<CommandBatch>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (out_tx, out_rx) = unbounded();
        let (agent_tx, _agent_rx) = unbounded();
        let t = EngineThread::new(
            Arc::new(settings),
            RunMode::Full,
            out_tx,
            agent_tx,
            Sensors {
                foreground: Box::new(CountingForeground {
                    name,
                    calls: calls.clone(),
                }),
                ..mock_sensors()
            },
        );
        (t, out_rx, calls)
    }

    fn calls(c: &std::sync::atomic::AtomicUsize) -> usize {
        c.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[test]
    fn foreground_is_not_looked_up_without_app_rules() {
        let (mut t, rx, c) = counted_thread(linear_drag(), "game.exe");
        t.on_input(InputEvent::DeviceAdded(device(1)));
        start_drag(&mut t, 1, 1_000 * MS, 40);
        assert_eq!(buttons(&rx), vec![true]);
        assert_eq!(calls(&c), 0);
    }

    #[test]
    fn foreground_is_looked_up_at_begin_and_then_every_refresh_interval() {
        let mut s = linear_drag();
        s.app_rules.push(mp_config::AppRule {
            process: "other.exe".into(),
            ..Default::default()
        });
        let (mut t, rx, c) = counted_thread(s, "game.exe");
        t.on_input(InputEvent::DeviceAdded(device(1)));
        // 40 moving reports, 8 ms apart: the drag's Begin, then ~320 ms of Change events.
        start_drag(&mut t, 1, 1_000 * MS, 40);
        assert_eq!(buttons(&rx), vec![true]);
        let n = calls(&c);
        assert!(
            (1..=3).contains(&n),
            "one lookup at Begin, one per 250 ms of Change events after it; got {n}"
        );
    }

    #[test]
    fn disable_all_rule_for_the_foreground_app_still_applies() {
        let mut s = linear_drag();
        s.app_rules.push(mp_config::AppRule {
            process: "game.exe".into(),
            disable_all: true,
            ..Default::default()
        });
        let (mut t, rx, _) = counted_thread(s, "game.exe");
        t.on_input(InputEvent::DeviceAdded(device(1)));
        start_drag(&mut t, 1, 1_000 * MS, 40);
        assert!(buttons(&rx).is_empty(), "the rule disables the drag");
    }

    /// Review INT-03: deadlines fire in time order at their own times. A device that goes silent
    /// mid-drag lifts at the silence deadline, and the drag ends at that lift plus the release
    /// delay, however late the tick that finds both.
    #[test]
    fn due_deadlines_fire_in_order_at_their_own_times() {
        let settings = linear_drag();
        let info = device(1);
        let cfg = EngineConfig::compile(&settings, &info);
        let silence = LIFT_SILENCE;
        let mut p = DevicePipeline::new(info, cfg);
        let mut frames = Vec::new();
        let mut events = Vec::new();
        let mut now = 1_000 * MS;
        let mut x = 200;
        let push = |p: &mut DevicePipeline, now: u64, x: i32, events: &mut Vec<GestureEvent>| {
            let InputEvent::Report(r) = hand(1, now, x, false) else {
                unreachable!()
            };
            let mut f = Vec::new();
            p.assembler.push(&r, &mut f);
            for f in &f {
                p.engine.on_frame(f, events);
            }
        };
        for _ in 0..13 {
            push(&mut p, now, x, &mut events);
            now += 8 * MS;
        }
        for _ in 0..10 {
            x += 10;
            push(&mut p, now, x, &mut events);
            now += 8 * MS;
        }
        let last = now - 8 * MS;
        assert!(events
            .iter()
            .any(|e| e.phase == Phase::Begin && matches!(e.kind, GestureKind::Drag { .. })));
        events.clear();

        run_due(&mut p, Micros(last + 5_000 * MS), &mut frames, &mut events);
        let end = events
            .iter()
            .find(|e| e.phase == Phase::End)
            .expect("the drag ends");
        let release = Micros::from_ms(settings.dragging.release_delay_ms.into());
        assert_eq!(end.t, Micros(last) + silence + release);
        assert_eq!(p.assembler.next_deadline(), None);
        assert_eq!(p.engine.next_deadline(), None);
    }

    /// Review INT-02: a settings change mid-drag cancels the gesture and releases the button at
    /// once, and the assembler starts over like after a replug.
    #[test]
    fn settings_change_mid_drag_releases_and_restarts_the_device() {
        let (mut t, rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let (now, x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true]);

        let mut s = linear_drag();
        s.advanced.finger_settle_ms = 200;
        t.on_ctl(EngineCtl::Settings(Arc::new(s), Fallback::default()));
        assert_eq!(buttons(&rx), vec![false], "released by the settings change");

        // The same fingers keep reporting: they are new contacts to a fresh assembler and
        // engine, quarantined for the new 200 ms settle, so nothing presses within 100 ms.
        let mut now = now;
        let mut x = x;
        for _ in 0..12 {
            x += 10;
            t.on_input(hand(1, now, x, false));
            now += 8 * MS;
        }
        assert!(buttons(&rx).is_empty(), "no press inside the new settle");
    }

    /// `device(id)` re-announced with a different layout (axis extent), as a changed descriptor
    /// would report it.
    fn relaid(id: u64) -> DeviceInfo {
        let mut info = device(id);
        info.x.extent_mm = 90.0;
        info
    }

    /// Ticks past the release delay, so a lift's drag end has fired.
    fn settle(t: &mut EngineThread, now: u64) {
        t.on_tick(Micros(now + 2_000 * MS));
    }

    /// An identical re-announce mid-drag (WM_INPUT_DEVICE_CHANGE can repeat an arrival) changes
    /// nothing: the drag carries on and ends once, at the lift.
    #[test]
    fn identical_device_added_mid_drag_keeps_the_drag() {
        let (mut t, rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let (mut now, mut x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true]);

        t.on_input(InputEvent::DeviceAdded(device(1)));
        assert!(rx.try_iter().next().is_none(), "a repeat emits nothing");

        for _ in 0..5 {
            x += 10;
            t.on_input(hand(1, now, x, false));
            now += 8 * MS;
        }
        assert!(moves(&rx) > 0, "the drag still moves the pointer");
        t.on_input(hand(1, now, x, true));
        settle(&mut t, now);
        assert_eq!(
            buttons(&rx),
            vec![false],
            "released exactly once, at the lift"
        );
    }

    /// A re-announce with changed info takes effect: the replaced drag is cancelled and its button
    /// released at once, the new layout is installed, and the lift later releases nothing again.
    #[test]
    fn changed_device_added_mid_drag_releases_once_and_takes_effect() {
        let (mut t, rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let (now, x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true]);

        t.on_input(InputEvent::DeviceAdded(relaid(1)));
        assert_eq!(
            buttons(&rx),
            vec![false],
            "the replaced drag is released at once"
        );
        assert_eq!(t.continuous.owner(), None);
        assert_eq!(t.devices[&DeviceId(1)].assembler.device().x.extent_mm, 90.0);
        assert_eq!(
            t.infos.iter().filter(|d| d.id == DeviceId(1)).count(),
            1,
            "the device table holds one entry per id"
        );

        t.on_input(hand(1, now, x, true));
        settle(&mut t, now);
        assert!(buttons(&rx).is_empty(), "no second release at the lift");
    }

    /// A re-announce of a device that does not own the pointer leaves the owner's drag alone:
    /// nothing is emitted, ownership stays put, and the owner still ends once.
    #[test]
    fn re_add_of_a_non_owning_device_leaves_the_owners_drag_alone() {
        let (mut t, rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        t.on_input(InputEvent::DeviceAdded(device(2)));
        let (mut now, mut a_x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true]);

        // Device 2 drags as well; its gesture is dropped while device 1 owns the pointer.
        let mut b_x = 200;
        for i in 0..30 {
            if i >= 13 {
                b_x += 10;
            }
            a_x += 10;
            t.on_input(hand(1, now, a_x, false));
            t.on_input(hand(2, now + MS, b_x, false));
            now += 8 * MS;
            t.on_tick(Micros(now));
        }
        rx.try_iter().for_each(drop);
        assert_eq!(t.continuous.owner(), Some(DeviceId(1)));

        t.on_input(InputEvent::DeviceAdded(relaid(2)));
        let out: Vec<OutputCommand> = rx.try_iter().flatten().collect();
        assert!(
            out.is_empty(),
            "device 2's re-add must not touch output: {out:?}"
        );
        assert_eq!(t.continuous.owner(), Some(DeviceId(1)));

        for _ in 0..5 {
            a_x += 10;
            t.on_input(hand(1, now, a_x, false));
            now += 8 * MS;
        }
        assert!(moves(&rx) > 0, "device 1 still moves the pointer");
        t.on_input(hand(1, now, a_x, true));
        settle(&mut t, now);
        assert_eq!(buttons(&rx), vec![false], "device 1 releases exactly once");
    }

    /// A re-announce with no gesture in progress emits nothing, identical or changed.
    #[test]
    fn re_add_with_no_gesture_emits_nothing() {
        let (mut t, rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        for i in 0..5 {
            t.on_input(hand(1, 1_000 * MS + i * 8 * MS, 200, false));
        }
        t.on_input(InputEvent::DeviceAdded(device(1)));
        t.on_input(InputEvent::DeviceAdded(relaid(1)));
        assert!(rx.try_iter().next().is_none(), "no output for a re-add");
        assert_eq!(t.continuous.owner(), None);
    }

    /// A panic mid-drag releases the owner's button (`ReleaseAll`) and forgets the owner. The
    /// rebuilt pipeline then emits nothing when the fingers lift.
    #[test]
    fn panic_recovery_releases_the_owners_drag() {
        let (mut t, rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let (now, x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true]);

        t.recover(Box::new("test panic".to_string()));
        let out: Vec<OutputCommand> = rx.try_iter().flatten().collect();
        assert_eq!(out, vec![OutputCommand::ReleaseAll]);
        assert_eq!(t.continuous.owner(), None);

        t.on_input(hand(1, now, x, true));
        settle(&mut t, now);
        assert!(buttons(&rx).is_empty(), "nothing is left to release");
    }

    /// An identical re-announce mid-drag, then the device goes silent (as after a reset that lost
    /// its contacts). Silence lifts the contacts, and the drag ends exactly once.
    #[test]
    fn identical_re_add_then_silence_still_lifts_and_releases_once() {
        let (mut t, rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let (now, _x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        assert_eq!(buttons(&rx), vec![true]);

        t.on_input(InputEvent::DeviceAdded(device(1)));
        assert!(
            rx.try_iter().next().is_none(),
            "identical re-add emits nothing"
        );
        assert!(
            t.devices[&DeviceId(1)].assembler.next_deadline().is_some(),
            "the silence deadline is pending before the tick"
        );

        settle(&mut t, now);
        assert_eq!(buttons(&rx), vec![false], "silence lifts and releases once");
        assert_eq!(t.continuous.owner(), None);
        assert!(t.devices[&DeviceId(1)].assembler.next_deadline().is_none());
        assert!(t.devices[&DeviceId(1)].engine.next_deadline().is_none());
    }

    /// `n` fingers 10 mm apart at `x`, y 30 mm, all touching unless `lift`.
    fn fingers(n: u32, t: u64, x: i32, lift: bool) -> InputEvent {
        let InputEvent::Report(mut r) = hand(1, t, x, lift) else {
            unreachable!()
        };
        r.contacts.truncate(n as usize);
        r.contact_count = Some(n);
        InputEvent::Report(r)
    }

    fn commands(rx: &Receiver<CommandBatch>) -> Vec<OutputCommand> {
        rx.try_iter()
            .flatten()
            .filter(|c| *c != OutputCommand::ReleaseAll)
            .collect()
    }

    /// One finger pointing, then two scrolling, then a two-finger tap.
    fn point_scroll_tap(t: &mut EngineThread, t0: u64) {
        let mut now = t0;
        for n in [1, 2] {
            for i in 0..40 {
                t.on_input(fingers(n, now, 200 + 5 * i, false));
                now += 8 * MS;
            }
            t.on_input(fingers(n, now, 200 + 5 * 39, true));
            settle(t, now);
            now += 3_000 * MS;
        }
        for _ in 0..6 {
            t.on_input(fingers(2, now, 300, false));
            now += 8 * MS;
        }
        t.on_input(fingers(2, now, 300, true));
        settle(t, now);
    }

    /// Windows does not move the pointer, scroll or right-click while MacPadify is set to, and a
    /// pause does not change that: so MacPadify goes on with these, and with nothing else.
    #[test]
    fn a_pause_keeps_what_windows_was_told_to_leave() {
        let mut s = linear_drag();
        s.point_click.pointer_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.pinch_engine = mp_config::Engine::Macpadify;
        let (mut t, rx) = thread(s);
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let kinds = |rx: &Receiver<CommandBatch>| {
            let out = commands(rx);
            let any = |f: fn(&OutputCommand) -> bool| out.iter().any(f);
            (
                any(|c| matches!(c, OutputCommand::Move { .. })),
                any(|c| matches!(c, OutputCommand::Wheel { .. })),
                out.iter()
                    .filter(|c| {
                        matches!(
                            c,
                            OutputCommand::Button {
                                button: Button::Secondary,
                                ..
                            }
                        )
                    })
                    .count(),
            )
        };
        t.on_ctl(EngineCtl::Run(RunMode::Basics));
        point_scroll_tap(&mut t, 1_000 * MS);
        assert_eq!(kinds(&rx), (true, true, 2));
        start_drag(&mut t, 1, 20_000 * MS, 10);
        assert!(buttons(&rx).is_empty(), "no three-finger drag");

        t.on_ctl(EngineCtl::Run(RunMode::Off));
        point_scroll_tap(&mut t, 40_000 * MS);
        assert_eq!(kinds(&rx), (false, false, 0), "Windows has it all back");
    }

    /// The other touchpad keeps Windows' settings changed, so a disabled one still needs them.
    #[test]
    fn a_disabled_touchpad_keeps_the_secondary_click() {
        let mut s = linear_drag();
        let o = mp_config::DeviceOverrides {
            enabled: false,
            ..Default::default()
        };
        s.devices.insert(device(1).key, o);
        let (mut t, rx) = thread(s);
        t.on_input(InputEvent::DeviceAdded(device(1)));
        point_scroll_tap(&mut t, 1_000 * MS);
        let click = [true, false].map(|down| OutputCommand::Button {
            button: Button::Secondary,
            down,
        });
        assert_eq!(commands(&rx), click);
        start_drag(&mut t, 1, 20_000 * MS, 10);
        assert!(buttons(&rx).is_empty());
    }

    /// The secondary click done for Windows comes without smart zoom, which the user has off: two
    /// quick taps are two clicks and no zoom.
    #[test]
    fn a_fallback_click_does_not_bring_smart_zoom() {
        let mut s = linear_drag();
        s.scroll_zoom.smart_zoom = false;
        let (mut t, rx) = thread(s.clone());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let two_taps = |t: &mut EngineThread, mut now: u64| {
            for _ in 0..2 {
                for i in 0..7 {
                    t.on_input(fingers(2, now, 300, i == 6));
                    now += 8 * MS;
                }
                now += 100 * MS;
            }
            settle(t, now);
        };
        let clicks = |rx: &Receiver<CommandBatch>| {
            let down = OutputCommand::Button {
                button: Button::Secondary,
                down: true,
            };
            let all = commands(rx);
            assert!(!all.iter().any(|c| matches!(c, OutputCommand::Keys { .. })));
            all.iter().filter(|c| **c == down).count()
        };
        two_taps(&mut t, 1_000 * MS);
        assert_eq!(clicks(&rx), 0, "Windows clicks");
        let fallback = Fallback {
            secondary_tap: true,
            ..Default::default()
        };
        t.on_ctl(EngineCtl::Settings(Arc::new(s), fallback));
        two_taps(&mut t, 20_000 * MS);
        assert_eq!(clicks(&rx), 2);
    }

    /// The hook has to know before the press: three resting fingers claim it.
    #[test]
    fn three_resting_fingers_claim_the_click_of_their_touchpad() {
        let (mut t, _rx) = thread(linear_drag());
        t.on_input(InputEvent::DeviceAdded(device(1)));
        t.on_input(InputEvent::DeviceAdded(device(2)));
        let mut now = 1_000 * MS;
        for _ in 0..12 {
            t.on_input(fingers(3, now, 300, false));
            now += 8 * MS;
        }
        assert_eq!(
            t.click_claims().collect::<Vec<_>>(),
            [DeviceId(1)],
            "not the other one, whose clicks are its own"
        );
        t.on_ctl(EngineCtl::Run(RunMode::Off));
        assert_eq!(t.click_claims().count(), 0);
    }

    /// Strict palm rejection watches the keyboard only while the pad is touched, and forgets the
    /// typing half a second after the last key.
    #[test]
    fn typing_is_noticed_during_a_touch_with_strict_palms_only() {
        for strict in [true, false] {
            let mut s = linear_drag();
            if strict {
                s.advanced.palm_rejection = PalmRejection::Strict;
            }
            let (mut t, _rx) = thread(s);
            let key = Arc::new(std::sync::atomic::AtomicBool::new(false));
            t.keys = Box::new(MockKeyWatch(key.clone()));
            t.on_input(InputEvent::DeviceAdded(device(1)));
            let now = 1_000 * MS;
            assert_eq!(t.watch_keys(Micros(now)), None, "nothing touches");
            t.on_input(fingers(1, now, 300, false));
            assert_eq!(t.watch_keys(Micros(now)), strict.then_some(TYPING_POLL));
            key.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = t.watch_keys(Micros(now + 20 * MS));
            let until = if strict { now + 520 * MS } else { 0 };
            assert_eq!(t.typing_until, Micros(until));
        }
    }

    /// ThreeFingerDragOnWindows issue #86: a key pressed during the release delay (Ctrl+C right
    /// after selecting text) releases the button at once. Keys before the lift do nothing.
    #[test]
    fn a_key_press_ends_the_release_delay() {
        let (mut t, rx) = thread(linear_drag());
        let key = Arc::new(std::sync::atomic::AtomicBool::new(false));
        t.keys = Box::new(MockKeyWatch(key.clone()));
        let press = || key.store(true, std::sync::atomic::Ordering::Relaxed);
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let (now, x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        press();
        assert!(
            t.watch_keys(Micros(now)).is_none(),
            "not watched while dragging"
        );
        assert_eq!(buttons(&rx), vec![true]);

        t.on_input(hand(1, now, x, true));
        assert!(
            t.watch_keys(Micros(now)).is_some(),
            "watched during the delay"
        );
        assert!(t.watch_keys(Micros(now + 10 * MS)).is_some());
        assert!(buttons(&rx).is_empty(), "no key yet");
        press();
        assert!(t.watch_keys(Micros(now + 20 * MS)).is_none());
        assert_eq!(buttons(&rx), vec![false]);
        assert_eq!(t.continuous.owner(), None);
        settle(&mut t, now);
        assert!(buttons(&rx).is_empty(), "released once");
    }

    /// The engine thread wakes late, past the silence deadline, with the reports of that time
    /// already queued: the fingers never left, so the drag goes on.
    #[test]
    fn a_late_wake_up_reads_queued_reports_before_lifting_fingers() {
        let mut s = linear_drag();
        s.dragging.release_delay_ms = 0;
        let (mut t, rx) = thread(s);
        t.on_input(InputEvent::DeviceAdded(device(1)));
        let (mut now, mut x) = start_drag(&mut t, 1, 1_000 * MS, 10);
        let (tx, input) = unbounded();
        for _ in 0..20 {
            x += 10;
            tx.send(hand(1, now, x, false)).unwrap();
            now += 8 * MS;
        }
        settle_at(&mut t, &input, Micros(now));
        assert_eq!(buttons(&rx), vec![true], "still held");
    }

    /// The real loop looks at the keyboard during the release delay, without any input arriving.
    #[test]
    fn the_running_loop_ends_the_release_delay_on_a_key() {
        let mut s = linear_drag();
        s.dragging.release_delay_ms = 2_000;
        let (mut t, rx) = thread(s);
        let key = Arc::new(std::sync::atomic::AtomicBool::new(false));
        t.keys = Box::new(MockKeyWatch(key.clone()));
        let (tx, input) = unbounded();
        let (ctl_tx, ctl) = unbounded();
        tx.send(InputEvent::DeviceAdded(device(1))).unwrap();
        // Everything up to the lift is already in the past.
        let t0 = mp_platform::now().0 + 1_000 * MS;
        std::thread::sleep(Duration::from_millis(1_200));
        let mut x = 200;
        for i in 0..24u64 {
            if i >= 13 {
                x += 10;
            }
            tx.send(hand(1, t0 + i * 8 * MS, x, i == 23)).unwrap();
        }
        let worker = std::thread::spawn(move || t.run(input, ctl));
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(buttons(&rx), vec![true], "held during the delay");
        key.store(true, std::sync::atomic::Ordering::Relaxed);
        let end = std::time::Instant::now() + Duration::from_millis(1_000);
        let mut released = buttons(&rx);
        while released.is_empty() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            released = buttons(&rx);
        }
        assert_eq!(released, vec![false], "released by the key");
        ctl_tx.send(EngineCtl::Shutdown).unwrap();
        worker.join().unwrap();
        drop(tx);
    }
}
