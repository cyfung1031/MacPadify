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
use mp_core::{CommandBatch, DeviceId, DeviceInfo, FrameAssembler, Micros, OutputCommand};
use mp_engine::{Engine, EngineConfig, GestureEvent};
use mp_ipc::GestureLogEntry;
use mp_platform::{Displays, ForegroundApp, InputEvent};

use crate::msg::{AgentMsg, EngineCtl};

/// Engine deadlines closer than this switch on 1 ms timers (`mp_platform::perf::precise_timers`).
const PRECISE_TIMER_HORIZON: Micros = Micros(20_000);
/// The visualizer needs ~60 fps; frames between are skipped unless the finger count changes.
const TEE_INTERVAL: Micros = Micros(16_000);

struct DevicePipeline {
    assembler: FrameAssembler,
    engine: Engine,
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
    output: Sender<CommandBatch>,
    agent: Sender<AgentMsg>,
    /// Reused per report so the steady state does not allocate (ARCHITECTURE.md §11).
    frames: Vec<Frame>,
    events: Vec<GestureEvent>,
    precise_timers: bool,
    last_tee: Option<(Micros, usize)>,
}

impl EngineThread {
    pub fn spawn(
        settings: Arc<Settings>,
        input: Receiver<InputEvent>,
        ctl: Receiver<EngineCtl>,
        output: Sender<CommandBatch>,
        agent: Sender<AgentMsg>,
        foreground: Box<dyn ForegroundApp>,
        displays: Box<dyn Displays>,
    ) -> std::thread::JoinHandle<()> {
        let mut t = EngineThread {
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
        };
        std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || {
                mp_platform::perf::boost_current_thread();
                t.run(input, ctl)
            })
            .expect("spawn engine thread")
    }

    fn run(&mut self, mut input: Receiver<InputEvent>, ctl: Receiver<EngineCtl>) {
        loop {
            let wait = self
                .next_deadline()
                .map(|d| Micros(d.0.saturating_sub(mp_platform::now().0)));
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
                    self.dispatch(&events);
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
                p.assembler.push(&report, &mut frames);
                for f in &frames {
                    p.engine.on_frame(f, &mut events);
                }
                if self.tee_frames {
                    for f in &frames {
                        self.tee_frame(f);
                    }
                }
                self.dispatch(&events);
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
        for p in self.devices.values_mut() {
            p.assembler.on_tick(now, &mut frames);
            for f in &frames {
                p.engine.on_frame(f, &mut events);
            }
            frames.clear();
            p.engine.on_tick(now, &mut events);
        }
        self.dispatch(&events);
        events.clear();
        self.frames = frames;
        self.events = events;
    }

    fn on_ctl(&mut self, c: EngineCtl) {
        match c {
            EngineCtl::Settings(s) => {
                let now = mp_platform::now();
                let mut events = Vec::new();
                for (id, p) in self.devices.iter_mut() {
                    if let Some(info) = self.infos.iter().find(|d| d.id == *id) {
                        p.engine
                            .set_config(EngineConfig::compile(&s, info), now, &mut events);
                    }
                }
                self.dispatch(&events);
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

    fn dispatch(&mut self, events: &[GestureEvent]) {
        if events.is_empty() {
            return;
        }
        let ctx = MapContext {
            foreground_process: self.foreground.process_name(),
            dpi: self.displays.dpi_at_cursor(),
            sandbox: self.sandbox && !self.perform_system_actions,
        };
        for ev in events {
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
        let mut events = Vec::new();
        for p in self.devices.values_mut() {
            p.engine.reset(now, &mut events);
            p.assembler.reset();
        }
        self.dispatch(&events);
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
        let _ = self.agent.send(AgentMsg::EnginePanicked(msg));
    }
}
