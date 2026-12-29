//! Engine thread: InputEvent → FrameAssembler → Engine → ActionMapper → output channel.
//! ARCHITECTURE.md §4–5. Never calls Win32 directly (foreground/DPI go through platform traits).

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{select, Receiver, Sender, TrySendError};
use mp_actions::{ActionMapper, MapContext};
use mp_config::Settings;
use mp_core::{CommandBatch, DeviceId, DeviceInfo, Frame, Micros, OutputCommand};
use mp_engine::{DevicePipeline, EngineConfig, GestureEvent, Phase};
use mp_ipc::GestureLogEntry;
use mp_platform::{Displays, ForegroundApp, InputEvent, KeyWatch};

use crate::msg::{AgentMsg, EngineCtl};
use crate::ownership::ContinuousOwner;

/// Engine deadlines closer than this switch on 1 ms timers (`mp_platform::perf::precise_timers`).
const PRECISE_TIMER_HORIZON: Micros = Micros(20_000);
/// The visualizer needs ~60 fps; frames between are skipped unless the finger count changes.
const TEE_INTERVAL: Micros = Micros(16_000);
/// How long a looked-up foreground app name is reused for the `Change` events of a gesture.
/// A gesture's `Begin` and every one-shot gesture look it up afresh.
const FOREGROUND_REFRESH: Micros = Micros(250_000);

/// How often the keyboard is looked at during a drag's release delay. Ctrl goes down well before
/// the C of Ctrl+C, so the button is up in time.
const KEY_POLL: Duration = Duration::from_millis(10);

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
}

pub struct EngineThread {
    settings: Arc<Settings>,
    devices: HashMap<DeviceId, DevicePipeline>,
    infos: Vec<DeviceInfo>,
    mapper: ActionMapper,
    paused: bool,
    sandbox: bool,
    perform_system_actions: bool,
    tee_frames: bool,
    tee_gestures: bool,
    /// The recording in progress, if any; reports go to it before any filtering.
    record: Option<crate::recorder::RecordTap>,
    foreground: Box<dyn ForegroundApp>,
    /// Last foreground app name and when it was looked up; `None` while no app rule exists.
    foreground_name: Option<String>,
    foreground_at: Option<Micros>,
    displays: Box<dyn Displays>,
    keys: Box<dyn KeyWatch>,
    /// `keys` has been started for the release delay in progress.
    watching_keys: bool,
    output: Sender<CommandBatch>,
    /// The agent's bounded inbox. The engine never blocks on it (`notify_agent`).
    agent: Sender<AgentMsg>,
    /// Reused per report so the steady state does not allocate (ARCHITECTURE.md §11).
    frames: Vec<Frame>,
    events: Vec<GestureEvent>,
    precise_timers: bool,
    last_tee: Option<(Micros, usize)>,
    /// Which device's continuous gesture owns the shared pointer and mapper.
    continuous: ContinuousOwner,
}

impl EngineThread {
    pub fn spawn(
        settings: Arc<Settings>,
        input: Receiver<InputEvent>,
        ctl: Receiver<EngineCtl>,
        output: Sender<CommandBatch>,
        agent: Sender<AgentMsg>,
        sensors: Sensors,
    ) -> std::thread::JoinHandle<()> {
        let Sensors {
            foreground,
            displays,
            keys,
        } = sensors;
        let mut t = EngineThread::new(settings, output, agent, foreground, displays, keys);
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
        output: Sender<CommandBatch>,
        agent: Sender<AgentMsg>,
        foreground: Box<dyn ForegroundApp>,
        displays: Box<dyn Displays>,
        keys: Box<dyn KeyWatch>,
    ) -> Self {
        EngineThread {
            mapper: ActionMapper::new(settings.clone()),
            settings,
            devices: HashMap::new(),
            infos: Vec::new(),
            paused: false,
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
            watching_keys: false,
            output,
            agent,
            frames: Vec::with_capacity(4),
            events: Vec::with_capacity(8),
            precise_timers: false,
            last_tee: None,
            continuous: ContinuousOwner::default(),
        }
    }

    fn run(&mut self, mut input: Receiver<InputEvent>, ctl: Receiver<EngineCtl>) {
        // The overdue deadline last ticked ahead of input. If a tick leaves the same deadline
        // overdue (a timer that does not clear), input and control are served before the next
        // tick, so the thread can never spin past Shutdown.
        let mut ticked_overdue: Option<Micros> = None;
        loop {
            let watching = self.watch_keys(mp_platform::now());
            let deadline = self.next_deadline();
            let wait = deadline.map(|d| Micros(d.0.saturating_sub(mp_platform::now().0)));
            // An overdue deadline runs before any queued input: a steady stream of reports
            // (from this or another device) must not starve timeouts, and a deadline is always
            // processed before input that arrived after it (review INT-03). Input that is already
            // queued arrived before now, though: it is processed first (each report runs its own
            // device's deadlines up to its time), or a late wake-up of this thread would lift
            // fingers whose reports are waiting right here, and drop what they drag.
            if wait == Some(Micros::ZERO) && deadline != ticked_overdue {
                ticked_overdue = deadline;
                let step = catch_unwind(AssertUnwindSafe(|| {
                    self.catch_up(&input, mp_platform::now());
                }));
                if let Err(payload) = step {
                    self.recover(payload);
                }
                continue;
            }
            ticked_overdue = None;
            let precise = wait.is_some_and(|w| w < PRECISE_TIMER_HORIZON);
            if precise != self.precise_timers {
                self.precise_timers = precise;
                mp_platform::perf::precise_timers(precise);
            }
            // No deadline ⇒ sleep until input arrives: zero CPU while nobody touches the pad.
            let timeout = wait.map_or(Duration::from_secs(3600), |w| Duration::from_micros(w.0));
            let timeout = if watching {
                timeout.min(KEY_POLL)
            } else {
                timeout
            };
            // Engine logic panics (including unfilled `todo!`s) must not kill the agent:
            // release buttons, reset, report, keep running (ARCHITECTURE.md §8).
            let step = catch_unwind(AssertUnwindSafe(|| -> bool {
                select! {
                    recv(input) -> ev => match ev {
                        Ok(ev) => { self.on_input(ev); true }
                        Err(_) => {
                            // Input source ended (script finished / input thread died):
                            // keep serving ticks and control messages.
                            log::warn!("input source stopped");
                            input = crossbeam_channel::never();
                            true
                        }
                    },
                    recv(ctl) -> c => match c {
                        Ok(EngineCtl::Shutdown) | Err(_) => false,
                        Ok(c) => { self.on_ctl(c); true }
                    },
                    default(timeout) => { self.on_tick(mp_platform::now()); true }
                }
            }));
            match step {
                Ok(true) => {}
                Ok(false) => break,
                Err(payload) => self.recover(payload),
            }
        }
        if self.precise_timers {
            mp_platform::perf::precise_timers(false);
        }
        let cmds = self.mapper.release_all();
        let _ = self.output.send(cmds);
    }

    /// Processes the input queued by `now`, then the deadlines due at `now`. Bounded: input that
    /// arrives meanwhile waits for the next round.
    fn catch_up(&mut self, input: &Receiver<InputEvent>, now: Micros) {
        for ev in input.try_iter().take(input.len()) {
            self.on_input(ev);
        }
        self.on_tick(now);
    }

    /// During a drag's release delay, releases the button as soon as a key is pressed. Returns
    /// whether such a delay is running, so the caller keeps looking.
    fn watch_keys(&mut self, now: Micros) -> bool {
        let waiting = self.devices.values().any(|p| p.engine.in_release_delay());
        if !waiting {
            self.watching_keys = false;
            return false;
        }
        if !self.watching_keys {
            self.watching_keys = true;
            self.keys.start();
            return true;
        }
        if !self.keys.pressed() {
            return true;
        }
        let ids: Vec<DeviceId> = self.devices.keys().copied().collect();
        for id in ids {
            let mut events = Vec::new();
            if let Some(p) = self.devices.get_mut(&id) {
                p.engine.end_release_delay(now, &mut events);
            }
            self.dispatch(id, &events);
        }
        self.watching_keys = false;
        false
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
    /// no `Cancel` arrived, so a dropped owner never leaves the primary button down.
    fn teardown_device(&mut self, id: DeviceId) {
        if let Some(mut p) = self.devices.remove(&id) {
            let mut events = Vec::new();
            p.engine.reset(mp_platform::now(), &mut events);
            self.dispatch(id, &events);
        }
        if self.continuous.owner() == Some(id) {
            // The engine's Cancel should have ended it; never leave a lost device's button held.
            self.continuous.clear();
            let cmds = self.mapper.release_all();
            let _ = self.output.send(cmds);
        }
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
                let cfg = EngineConfig::compile(&self.settings, &info);
                self.devices
                    .insert(info.id, DevicePipeline::new(info.clone(), cfg));
                self.infos.retain(|d| d.id != info.id);
                self.infos.push(info);
                self.notify_agent(AgentMsg::Devices(self.infos.clone()));
            }
            InputEvent::DeviceRemoved(id) => {
                self.teardown_device(id);
                self.infos.retain(|d| d.id != id);
                self.notify_agent(AgentMsg::Devices(self.infos.clone()));
            }
            InputEvent::Report(report) => {
                // Recorded as the device sent it, paused or not: the recording is for replay.
                if let Some(tap) = self.record.as_mut() {
                    tap.offer(&report);
                }
                if self.paused || !self.device_enabled(report.device) {
                    return;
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

    fn device_enabled(&self, id: DeviceId) -> bool {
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
        let ids: Vec<DeviceId> = self.devices.keys().copied().collect();
        for id in ids {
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
        self.frames = frames;
        self.events = events;
    }

    fn on_ctl(&mut self, c: EngineCtl) {
        match c {
            EngineCtl::Settings(s) => {
                // Engine, assembler and mapper switch together (review INT-02): the engine
                // cancels its gesture and forgets its contacts, so the assembler drops its
                // contact set and partial frame too (its lift silence is the fixed
                // `LIFT_SILENCE`, not a setting). The same physical input then behaves exactly as after a replug.
                let now = mp_platform::now();
                let ids: Vec<DeviceId> = self.devices.keys().copied().collect();
                for id in ids {
                    let Some(info) = self.infos.iter().find(|d| d.id == id).cloned() else {
                        continue;
                    };
                    let Some(p) = self.devices.get_mut(&id) else {
                        continue;
                    };
                    let cfg = EngineConfig::compile(&s, &info);
                    let mut events = Vec::new();
                    p.assembler.reset();
                    p.engine.set_config(cfg, now, &mut events);
                    self.dispatch(id, &events);
                }
                self.mapper.set_settings(s.clone());
                self.settings = s;
            }
            EngineCtl::Paused(paused) => {
                if paused {
                    self.reset_all();
                }
                self.paused = paused;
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
            EngineCtl::Record(tap) => self.record = tap,
            EngineCtl::Shutdown => unreachable!("handled in run"),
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
        let ctx = MapContext {
            foreground_process: self.foreground_name.as_deref(),
            dpi: self.displays.dpi_at_cursor(),
            sandbox: self.sandbox && !self.perform_system_actions,
            device,
        };
        for ev in events {
            if !self.continuous.admit(source, ev) {
                continue;
            }
            let mapped = self.mapper.map(ev, &ctx);
            if self.tee_gestures {
                let entry = GestureLogEntry {
                    t_ms: ev.t.0 / 1000,
                    gesture: format!("{:?} ({:?})", ev.kind, ev.phase),
                    binding: mapped.binding_key.map(str::to_string),
                    action: mapped.action.as_ref().map(|a| format!("{a:?}")),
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

    /// Sends a message the agent must see (device list, engine panic) without blocking the
    /// engine thread. The inbox only fills when the agent thread has stopped reading, for
    /// example while it shuts down and joins this thread; blocking here would deadlock that.
    fn notify_agent(&self, msg: AgentMsg) {
        if let Err(TrySendError::Full(msg)) = self.agent.try_send(msg) {
            let what = match msg {
                AgentMsg::Devices(_) => "device list",
                AgentMsg::EnginePanicked(_) => "engine panic notice",
                _ => "message",
            };
            log::warn!("agent inbox full; dropped the {what}");
        }
    }

    fn reset_all(&mut self) {
        let now = mp_platform::now();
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
        let mut release = CommandBatch::new();
        release.push(OutputCommand::ReleaseAll);
        let _ = self.output.send(release);
        // A panicking pipeline is rebuilt from scratch; the device stays registered.
        for info in &self.infos {
            let cfg = EngineConfig::compile(&self.settings, info);
            self.devices
                .insert(info.id, DevicePipeline::new(info.clone(), cfg));
        }
        self.mapper = ActionMapper::new(self.settings.clone());
        self.continuous.clear();
        self.notify_agent(AgentMsg::EnginePanicked(msg));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{unbounded, Receiver};
    use mp_core::{Button, DeviceKey, RawContact, RawContacts, RawReport, LIFT_SILENCE};
    use mp_engine::{GestureKind, Phase};
    use mp_platform::mock::{MockDisplays, MockForeground, MockKeyWatch};

    const MS: u64 = 1_000;

    fn linear_drag() -> Settings {
        let mut s = Settings::default();
        s.dragging.cursor_acceleration = 0.0;
        s
    }

    fn thread(settings: Settings) -> (EngineThread, Receiver<CommandBatch>) {
        let (out_tx, out_rx) = unbounded();
        let (agent_tx, _agent_rx) = unbounded();
        let t = EngineThread::new(
            Arc::new(settings),
            out_tx,
            agent_tx,
            Box::new(MockForeground),
            Box::new(MockDisplays),
            Box::new(MockKeyWatch::default()),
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
            out_tx,
            agent_tx,
            Box::new(CountingForeground {
                name,
                calls: calls.clone(),
            }),
            Box::new(MockDisplays),
            Box::new(MockKeyWatch::default()),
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
        t.on_ctl(EngineCtl::Settings(Arc::new(s)));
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
        assert!(!t.watch_keys(Micros(now)), "not watched while dragging");
        assert_eq!(buttons(&rx), vec![true]);

        t.on_input(hand(1, now, x, true));
        assert!(t.watch_keys(Micros(now)), "watched during the delay");
        assert!(t.watch_keys(Micros(now + 10 * MS)));
        assert!(buttons(&rx).is_empty(), "no key yet");
        press();
        assert!(!t.watch_keys(Micros(now + 20 * MS)));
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
        t.catch_up(&input, Micros(now));
        assert_eq!(buttons(&rx), vec![true], "still held");
    }
}
