//! Engine thread: InputEvent → FrameAssembler → Engine → ActionMapper → output channel.
//! ARCHITECTURE.md §4–5. Never calls Win32 directly (foreground/DPI go through platform traits).

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

use mp_core::Frame;

use crossbeam_channel::{select, Receiver, Sender};
use mp_actions::{ActionMapper, MapContext};
use mp_config::Settings;
use mp_core::{DeviceId, DeviceInfo, FrameAssembler, Micros, OutputCommand};
use mp_engine::{Engine, EngineConfig, GestureEvent};
use mp_ipc::GestureLogEntry;
use mp_platform::{Displays, ForegroundApp, InputEvent};

use crate::msg::{AgentMsg, EngineCtl};
use crate::ownership::ContinuousOwner;

/// Engine deadlines closer than this switch on 1 ms timers (`mp_platform::perf::precise_timers`).
const PRECISE_TIMER_HORIZON: Micros = Micros(20_000);
/// The visualizer needs ~60 fps; frames between are skipped unless the finger count changes.
const TEE_INTERVAL: Micros = Micros(16_000);

struct DevicePipeline {
    assembler: FrameAssembler,
    engine: Engine,
}

/// Upper bound on deadlines fired in one `run_due`; a deadline that never clears would spin.
const MAX_DUE_STEPS: usize = 1_000;

/// Fires every assembler and engine deadline up to `until`, earliest first and each at its own
/// time (review INT-03): an assembler silence expiry and an engine timer are seen in the order
/// they fall due, as `pipeline.rs` and mp-replay run them. Frames produced are left in `frames`
/// (for the visualizer tee); events are appended to `events`.
fn run_due(
    p: &mut DevicePipeline,
    until: Micros,
    frames: &mut Vec<Frame>,
    events: &mut Vec<GestureEvent>,
) {
    for _ in 0..MAX_DUE_STEPS {
        let asm = p.assembler.next_deadline().filter(|d| *d <= until);
        let eng = p.engine.next_deadline().filter(|d| *d <= until);
        match (asm, eng) {
            (None, None) => return,
            (Some(a), Some(e)) if e < a => p.engine.on_tick(e, events),
            (None, Some(e)) => p.engine.on_tick(e, events),
            (Some(a), _) => {
                let start = frames.len();
                p.assembler.on_tick(a, frames);
                for f in &frames[start..] {
                    p.engine.on_frame(f, events);
                }
            }
        }
    }
    log::error!("deadlines did not clear after {MAX_DUE_STEPS} steps");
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
    foreground: Box<dyn ForegroundApp>,
    displays: Box<dyn Displays>,
    output: Sender<Vec<OutputCommand>>,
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
        output: Sender<Vec<OutputCommand>>,
        agent: Sender<AgentMsg>,
        foreground: Box<dyn ForegroundApp>,
        displays: Box<dyn Displays>,
    ) -> std::thread::JoinHandle<()> {
        let mut t = EngineThread::new(settings, output, agent, foreground, displays);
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
        output: Sender<Vec<OutputCommand>>,
        agent: Sender<AgentMsg>,
        foreground: Box<dyn ForegroundApp>,
        displays: Box<dyn Displays>,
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
            foreground,
            displays,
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
            let deadline = self.next_deadline();
            let wait = deadline.map(|d| Micros(d.0.saturating_sub(mp_platform::now().0)));
            // An overdue deadline runs before any queued input: a steady stream of reports
            // (from this or another device) must not starve timeouts, and a deadline is always
            // processed before input that arrived after it (review INT-03).
            if wait == Some(Micros::ZERO) && deadline != ticked_overdue {
                ticked_overdue = deadline;
                let step = catch_unwind(AssertUnwindSafe(|| self.on_tick(mp_platform::now())));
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

    fn next_deadline(&self) -> Option<Micros> {
        self.devices
            .values()
            .flat_map(|d| [d.assembler.next_deadline(), d.engine.next_deadline()])
            .flatten()
            .min()
    }

    fn on_input(&mut self, ev: InputEvent) {
        match ev {
            InputEvent::DeviceAdded(info) => {
                let cfg = EngineConfig::compile(&self.settings, &info);
                let settle = cfg.settle;
                self.devices.insert(
                    info.id,
                    DevicePipeline {
                        assembler: FrameAssembler::new(info.clone(), settle),
                        engine: Engine::new(cfg),
                    },
                );
                self.infos.retain(|d| d.id != info.id);
                self.infos.push(info);
                let _ = self.agent.send(AgentMsg::Devices(self.infos.clone()));
            }
            InputEvent::DeviceRemoved(id) => {
                if let Some(mut p) = self.devices.remove(&id) {
                    let mut events = Vec::new();
                    p.engine.reset(mp_platform::now(), &mut events);
                    self.dispatch(id, &events);
                }
                if self.continuous.owner() == Some(id) {
                    // The engine's Cancel should have ended it; never leave a lost device's
                    // button held.
                    self.continuous.clear();
                    let cmds = self.mapper.release_all();
                    let _ = self.output.send(cmds);
                }
                self.infos.retain(|d| d.id != id);
                let _ = self.agent.send(AgentMsg::Devices(self.infos.clone()));
            }
            InputEvent::Report(report) => {
                if self.paused || !self.device_enabled(report.device) {
                    return;
                }
                let Some(p) = self.devices.get_mut(&report.device) else {
                    return;
                };
                let mut frames = std::mem::take(&mut self.frames);
                let mut events = std::mem::take(&mut self.events);
                // Deadlines up to this report's time come first, in time order, exactly as the
                // offline pipeline (replay, tests) runs them.
                run_due(p, report.t, &mut frames, &mut events);
                let start = frames.len();
                p.assembler.push(&report, &mut frames);
                for f in &frames[start..] {
                    p.engine.on_frame(f, &mut events);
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
            let _ = self.agent.send(AgentMsg::Frame(f.clone()));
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
                // contact set and partial frame too and takes the new silence timeout. The same
                // physical input then behaves exactly as after a replug.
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
                    p.assembler.set_silence(cfg.settle);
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
            EngineCtl::Shutdown => unreachable!("handled in run"),
        }
    }

    /// Maps `events` of device `source`. Continuous events pass only for the device that owns
    /// continuous output (see `ownership`).
    fn dispatch(&mut self, source: DeviceId, events: &[GestureEvent]) {
        if events.is_empty() {
            return;
        }
        let ctx = MapContext {
            foreground_process: self.foreground.process_name(),
            dpi: self.displays.dpi_at_cursor(),
            sandbox: self.sandbox && !self.perform_system_actions,
        };
        for ev in events {
            if !self.continuous.admit(source, ev) {
                continue;
            }
            let mapped = self.mapper.map(ev, &ctx);
            if self.tee_gestures {
                let _ = self.agent.send(AgentMsg::Gesture(GestureLogEntry {
                    t_ms: ev.t.0 / 1000,
                    gesture: format!("{:?} ({:?})", ev.kind, ev.phase),
                    binding: mapped.binding_key.map(str::to_string),
                    action: mapped.action.as_ref().map(|a| format!("{a:?}")),
                    skipped_in_sandbox: mapped.skipped_in_sandbox,
                }));
            }
            if !mapped.commands.is_empty() {
                let _ = self.output.send(mapped.commands);
            }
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
        let _ = self.output.send(vec![OutputCommand::ReleaseAll]);
        // A panicking pipeline is rebuilt from scratch; the device stays registered.
        for info in &self.infos {
            let cfg = EngineConfig::compile(&self.settings, info);
            let settle = cfg.settle;
            self.devices.insert(
                info.id,
                DevicePipeline {
                    assembler: FrameAssembler::new(info.clone(), settle),
                    engine: Engine::new(cfg),
                },
            );
        }
        self.mapper = ActionMapper::new(self.settings.clone());
        self.continuous.clear();
        let _ = self.agent.send(AgentMsg::EnginePanicked(msg));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{unbounded, Receiver};
    use mp_core::{Button, DeviceKey, RawContact, RawContacts, RawReport};
    use mp_engine::{GestureKind, Phase};
    use mp_platform::mock::{MockDisplays, MockForeground};

    const MS: u64 = 1_000;

    fn linear_drag() -> Settings {
        let mut s = Settings::default();
        s.dragging.cursor_acceleration = 0.0;
        s
    }

    fn thread(settings: Settings) -> (EngineThread, Receiver<Vec<OutputCommand>>) {
        let (out_tx, out_rx) = unbounded();
        let (agent_tx, _agent_rx) = unbounded();
        let t = EngineThread::new(
            Arc::new(settings),
            out_tx,
            agent_tx,
            Box::new(MockForeground),
            Box::new(MockDisplays),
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

    fn buttons(rx: &Receiver<Vec<OutputCommand>>) -> Vec<bool> {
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

    fn moves(rx: &Receiver<Vec<OutputCommand>>) -> usize {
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

    /// Review INT-03: deadlines fire in time order at their own times. A device that goes silent
    /// mid-drag lifts at the silence deadline, and the drag ends at that lift plus the release
    /// delay, however late the tick that finds both.
    #[test]
    fn due_deadlines_fire_in_order_at_their_own_times() {
        let settings = linear_drag();
        let info = device(1);
        let cfg = EngineConfig::compile(&settings, &info);
        let silence = cfg.settle;
        let mut p = DevicePipeline {
            assembler: FrameAssembler::new(info, silence),
            engine: Engine::new(cfg),
        };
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
}
