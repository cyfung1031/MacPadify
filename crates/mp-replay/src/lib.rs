//! Offline replay of `.mprec` recordings through the gesture pipeline (docs/TESTING.md).
//! The `macpadify-replay` binary is a thin CLI over [`replay`].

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
