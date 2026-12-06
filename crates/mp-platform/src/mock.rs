//! Mock platform: lets the agent + settings UI run on macOS/Linux (docs/TESTING.md §1).
//! Input replays a `.mprec` in real time; output and system calls are logged and kept in memory.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::Sender;
use mp_config::{KeyChord, SystemPlan, SystemTouchpadKey};
use mp_core::{DeviceInfo, OutputCommand};

use crate::*;

#[derive(Debug, Clone, Default)]
pub struct MockOptions {
    /// Use the mock even on Windows (`macpadify --mock`).
    pub force_mock: bool,
    /// `.mprec` to replay as input; `None` = a mock device that never touches.
    pub script: Option<PathBuf>,
    /// Replay the script forever.
    pub loop_script: bool,
}

pub fn platform(options: &MockOptions) -> Platform {
    Platform {
        input: Box::new(MockInput {
            options: options.clone(),
        }),
        output: Box::new(LogOutput::default()),
        suppressor: Box::new(MockSuppressor::default()),
        system_touchpad: Box::new(MemorySystemTouchpad::default()),
        autostart: Box::new(MemoryAutostart(AutostartMode::Off)),
        elevation: Box::new(MockElevation),
        foreground: Box::new(MockForeground),
        displays: Box::new(MockDisplays),
        hotkeys: Box::new(MockHotkeys),
        instance: Box::new(MockInstance),
        tray_factory: Box::new(|_tx| Ok(Box::new(LogTray) as Box<dyn Tray>)),
    }
}

// ───────────────────────────── input ─────────────────────────────

pub struct MockInput {
    options: MockOptions,
}

struct StopOnDrop(Arc<AtomicBool>);

impl InputHandle for StopOnDrop {}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl InputSource for MockInput {
    fn start(self: Box<Self>, sink: Sender<InputEvent>) -> Result<Box<dyn InputHandle>> {
        let stop = Arc::new(AtomicBool::new(false));
        let recording = match &self.options.script {
            Some(path) => {
                let file = std::fs::File::open(path).map_err(|e| Error::Os {
                    api: "open script",
                    detail: format!("{}: {e}", path.display()),
                })?;
                Some(
                    mp_core::record::read(std::io::BufReader::new(file)).map_err(|e| {
                        Error::Os {
                            api: "read script",
                            detail: e.to_string(),
                        }
                    })?,
                )
            }
            None => None,
        };
        let device = recording
            .as_ref()
            .map(|r| r.header.device.clone())
            .unwrap_or_else(DeviceInfo::mock);
        let looping = self.options.loop_script;
        let stop_flag = stop.clone();
        std::thread::Builder::new()
            .name("mock-input".into())
            .spawn(move || {
                if sink.send(InputEvent::DeviceAdded(device)).is_err() {
                    return;
                }
                let Some(rec) = recording else { return };
                loop {
                    let mut prev = None;
                    for report in &rec.reports {
                        if stop_flag.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Some(prev) = prev {
                            std::thread::sleep(Duration::from_micros(
                                report.t.0.saturating_sub(prev),
                            ));
                        }
                        prev = Some(report.t.0);
                        let report = mp_core::RawReport {
                            t: crate::now(),
                            ..report.clone()
                        };
                        if sink.send(InputEvent::Report(report)).is_err() {
                            return;
                        }
                    }
                    if !looping {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            })
            .map_err(|e| Error::Os {
                api: "spawn",
                detail: e.to_string(),
            })?;
        Ok(Box::new(StopOnDrop(stop)))
    }
}

// ───────────────────────────── output ─────────────────────────────

/// Logs every command; `sent` lets tests assert on the stream.
#[derive(Default)]
pub struct LogOutput {
    pub sent: Vec<OutputCommand>,
}

impl OutputSink for LogOutput {
    fn send(&mut self, cmds: &[OutputCommand]) -> Result<()> {
        for c in cmds {
            log::info!("[mock output] {c:?}");
        }
        self.sent.extend_from_slice(cmds);
        Ok(())
    }

    fn release_all(&mut self) -> Result<()> {
        self.send(&[OutputCommand::ReleaseAll])
    }
}

// ───────────────────────────── the rest ─────────────────────────────

#[derive(Default)]
pub struct MockSuppressor(SuppressPolicy);

impl Suppressor for MockSuppressor {
    fn set_policy(&mut self, policy: SuppressPolicy) -> Result<()> {
        self.0 = policy;
        Ok(())
    }
    fn is_active(&self) -> bool {
        !self.0.is_empty()
    }
}

#[derive(Default)]
pub struct MemorySystemTouchpad(BTreeMap<SystemTouchpadKey, u32>);

impl SystemTouchpad for MemorySystemTouchpad {
    fn capabilities(&self) -> Result<SystemCapabilities> {
        Ok(SystemCapabilities {
            touchpad_present: true,
            haptics: false,
            click_force: false,
            live_apply: true,
        })
    }
    fn read(&self, key: SystemTouchpadKey) -> Result<Option<u32>> {
        Ok(self.0.get(&key).copied())
    }
    fn apply(&mut self, plan: &SystemPlan) -> Result<Vec<SystemTouchpadKey>> {
        self.0.extend(plan.0.iter().map(|(k, v)| (*k, *v)));
        Ok(Vec::new())
    }
}

pub struct MemoryAutostart(AutostartMode);

impl Autostart for MemoryAutostart {
    fn mode(&self) -> Result<AutostartMode> {
        Ok(self.0)
    }
    fn set_mode(&mut self, mode: AutostartMode) -> Result<()> {
        self.0 = mode;
        Ok(())
    }
}

pub struct MockElevation;

impl Elevation for MockElevation {
    fn is_elevated(&self) -> bool {
        false
    }
    fn relaunch_elevated(&self, _args: &[&str]) -> Result<()> {
        Err(Error::Unsupported("elevation on mock platform"))
    }
}

pub struct MockForeground;

impl ForegroundApp for MockForeground {
    fn process_name(&mut self) -> Option<String> {
        None
    }
}

pub struct MockDisplays;

impl Displays for MockDisplays {
    fn dpi_at_cursor(&self) -> f32 {
        96.0
    }
}

pub struct MockHotkeys;

impl Hotkeys for MockHotkeys {
    fn set_pause_hotkey(&mut self, _chord: Option<&KeyChord>) -> Result<()> {
        Ok(())
    }
}

pub struct MockInstance;

impl SingleInstance for MockInstance {
    /// An agent is running when its socket accepts a connection.
    fn claim(&mut self) -> Result<InstanceRole> {
        #[cfg(unix)]
        if crate::ipc::connect(&crate::ipc::endpoint_name()).is_ok() {
            return Ok(InstanceRole::Secondary);
        }
        Ok(InstanceRole::Primary)
    }
}

pub struct LogTray;

impl Tray for LogTray {
    fn show(&mut self, visible: bool) -> Result<()> {
        log::info!("[mock tray] visible={visible}");
        Ok(())
    }
    fn set_paused(&mut self, paused: bool) -> Result<()> {
        log::info!("[mock tray] paused={paused}");
        Ok(())
    }
    fn set_tooltip(&mut self, text: &str) -> Result<()> {
        log::info!("[mock tray] tooltip={text}");
        Ok(())
    }
}
