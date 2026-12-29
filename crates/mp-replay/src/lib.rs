//! Offline replay of `.mprec` recordings through the gesture pipeline (docs/TESTING.md).
//! The `macpadify-replay` binary is a thin CLI over [`replay_commands`].

pub mod capture;
pub mod cli;

use std::sync::Arc;

use mp_actions::{ActionMapper, MapContext, Mapped};
use mp_config::Settings;
use mp_core::record::RecordError;
use mp_core::{DeviceInfo, Frame, RawReport};
use mp_engine::{DevicePipeline, EngineConfig, GestureEvent};

/// Replays `reports` for one device through the same pipeline as the agent's engine thread,
/// deadlines included (`DevicePipeline`, docs/ARCHITECTURE.md §5). Reports are pulled one at a
/// time, so a long recording is never held in memory.
pub fn replay(
    device: DeviceInfo,
    settings: &Settings,
    reports: impl IntoIterator<Item = Result<RawReport, RecordError>>,
) -> Result<Vec<GestureEvent>, String> {
    let cfg = EngineConfig::compile(settings, &device);
    let mut pipeline = DevicePipeline::new(device, cfg);
    let mut frames: Vec<Frame> = Vec::new();
    let mut events = Vec::new();
    for report in reports {
        let report = report.map_err(|e| e.to_string())?;
        frames.clear();
        pipeline
            .push_report(&report, &mut frames, &mut events)
            .map_err(|e| e.to_string())?;
    }
    // The recording ended: the silence lifts whatever is still touching, and the deadlines that
    // follow run out, as they would on the live device.
    frames.clear();
    pipeline
        .drain(&mut frames, &mut events)
        .map_err(|e| e.to_string())?;
    Ok(events)
}

/// What a replay stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// What the agent would do with these settings: nothing when MacPadify or this touchpad is
    /// switched off.
    #[default]
    Agent,
    /// What the recognizers see, also when the settings switch them off.
    Raw,
}

/// What a recording does not contain and the agent reads from the system.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// See [`Mode`].
    pub mode: Mode,
    /// DPI of the monitor under the cursor.
    pub dpi: f32,
    /// The foreground program, for app rules (lower case). `None`: no rule matches.
    pub app: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: Mode::Agent,
            dpi: 96.0,
            app: None,
        }
    }
}

/// [`replay`], with each event mapped to its output commands as the agent does it: the settings
/// of the recorded touchpad apply (drag speed and acceleration, three-finger drag, enabled).
/// `settings` must be normalized (`mp_config::read_settings`).
pub fn replay_commands(
    device: DeviceInfo,
    settings: Settings,
    options: &Options,
    reports: impl IntoIterator<Item = Result<RawReport, RecordError>>,
) -> Result<Vec<(GestureEvent, Mapped)>, String> {
    let overrides = settings.devices.get(&device.key).cloned();
    let on = settings.general.enabled && overrides.as_ref().is_none_or(|o| o.enabled);
    if options.mode == Mode::Agent && !on {
        return Ok(Vec::new());
    }
    let events = replay(device, &settings, reports)?;
    let mut mapper = ActionMapper::new(Arc::new(settings.in_effect()));
    let ctx = MapContext {
        foreground_process: options.app.as_deref(),
        dpi: options.dpi,
        shell: Default::default(),
        sandbox: false,
        device: overrides.as_ref(),
    };
    Ok(events
        .into_iter()
        .map(|ev| {
            let mapped = mapper.map(&ev, &ctx);
            (ev, mapped)
        })
        .collect())
}
