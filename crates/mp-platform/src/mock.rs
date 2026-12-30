//! Mock platform: lets the agent + settings UI run on macOS/Linux (docs/TESTING.md §1).
//! Input replays a `.mprec` in real time; output and system calls are logged and kept in memory.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::Sender;
use mp_config::{KeyChord, SystemPlan, SystemTouchpadKey};
use mp_core::{DeviceInfo, OutputCommand};

use crate::sid::UserSid;
use crate::*;

#[derive(Debug, Clone, Default)]
/// Options for the mock platform (`macpadify --mock`).
pub struct MockOptions {
    /// Use the mock even on Windows (`macpadify --mock`).
    pub force_mock: bool,
    /// `.mprec` to replay as input; `None` = a mock device that never touches.
    pub script: Option<PathBuf>,
    /// Replay the script forever.
    pub loop_script: bool,
}

/// The mock platform: replayed or idle input, logged output, in-memory system state.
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
        keys: Box::new(MockKeyWatch::default()),
        hotkeys: Box::new(MockHotkeys),
        instance: Box::new(MockInstance),
        tray_factory: Box::new(|_tx| Ok(Box::new(LogTray) as Box<dyn Tray>)),
    }
}

// ───────────────────────────── input ─────────────────────────────

/// Replays a `.mprec` recording in real time, or reports one idle device.
pub struct MockInput {
    options: MockOptions,
}

/// Keeps the channel open after the script ended, like a real source that waits for the next touch.
struct StopOnDrop(Arc<AtomicBool>, #[allow(dead_code)] Sender<InputEvent>);

impl InputHandle for StopOnDrop {}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl InputSource for MockInput {
    fn start(&mut self, sink: Sender<InputEvent>) -> Result<Box<dyn InputHandle>> {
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
        let keep_open = sink.clone();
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
        Ok(Box::new(StopOnDrop(stop, keep_open)))
    }
}

// ───────────────────────────── output ─────────────────────────────

/// Logs every command and keeps the latest [`LogOutput::CAPACITY`] for tests to assert on.
///
/// The mock platform can replay a script forever (`--mock --loop`), so the record is bounded: once
/// it is full, each new command drops the oldest.
#[derive(Default)]
pub struct LogOutput {
    sent: VecDeque<OutputCommand>,
}

impl LogOutput {
    /// Most commands kept; older ones are dropped first.
    pub const CAPACITY: usize = 4_096;

    /// The commands kept, oldest first.
    pub fn sent(&self) -> impl ExactSizeIterator<Item = &OutputCommand> + '_ {
        self.sent.iter()
    }
}

impl OutputSink for LogOutput {
    fn send(&mut self, cmds: &[OutputCommand]) -> Result<()> {
        for c in cmds {
            log::info!("[mock output] {c:?}");
        }
        // Keep only the newest CAPACITY: skip what a large batch would push straight out.
        let keep = &cmds[cmds.len().saturating_sub(Self::CAPACITY)..];
        let overflow = (self.sent.len() + keep.len()).saturating_sub(Self::CAPACITY);
        self.sent.drain(..overflow);
        self.sent.extend(keep.iter().cloned());
        Ok(())
    }

    fn release_all(&mut self) -> Result<()> {
        self.send(&[OutputCommand::ReleaseAll])
    }
}

// ───────────────────────────── the rest ─────────────────────────────

#[derive(Default)]
/// Remembers the policy; suppresses nothing.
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

/// In-memory touchpad. Its state is shared, so with `test-support` a test keeps a handle
/// (`shared`) to inspect values and the call order, and to inject failures, after the mock has
/// been boxed into the agent. Without it the mock only holds values, as the macOS dev loop needs.
#[derive(Default)]
pub struct MemorySystemTouchpad(Arc<Mutex<TouchpadState>>);

/// What the touchpad mock holds.
#[derive(Default)]
pub struct TouchpadState {
    /// Current value of each key that is set.
    pub values: BTreeMap<SystemTouchpadKey, u32>,
    /// Every call in the order it was made, including calls that then failed.
    #[cfg(feature = "test-support")]
    pub calls: Vec<TouchpadCall>,
    /// Keys that cannot be read.
    #[cfg(feature = "test-support")]
    pub unreadable: std::collections::BTreeSet<SystemTouchpadKey>,
    /// How many upcoming reads fail.
    #[cfg(feature = "test-support")]
    pub fail_reads: u32,
    /// How many upcoming applies fail.
    #[cfg(feature = "test-support")]
    pub fail_applies: u32,
    /// How many upcoming removes fail.
    #[cfg(feature = "test-support")]
    pub fail_removes: u32,
    /// The settings SPI holds (every key but the three- and four-finger ones); `None` while SPI is
    /// unavailable. `values` is then the registry. By default everything is in `values`.
    #[cfg(feature = "test-support")]
    pub live: Option<BTreeMap<SystemTouchpadKey, u32>>,
    /// The next apply writes this many keys, then fails.
    #[cfg(feature = "test-support")]
    pub fail_after_keys: Option<usize>,
    /// Applying a registry value that differs reports it as needing a sign-out.
    #[cfg(feature = "test-support")]
    pub registry_needs_signout: bool,
    /// What such a value was before its first change (`SystemTouchpad::at_sign_in`). Clearing it is
    /// a sign-out.
    #[cfg(feature = "test-support")]
    pub at_sign_in: BTreeMap<SystemTouchpadKey, Option<u32>>,
    /// Windows follows such a change at once, and says so.
    #[cfg(feature = "test-support")]
    pub shell_listens: bool,
    /// `at_sign_in` cannot be read or added to.
    #[cfg(feature = "test-support")]
    pub no_records: bool,
    /// `SystemTouchpad::change_unrecorded` was called.
    #[cfg(feature = "test-support")]
    pub change_unrecorded: bool,
    /// What the touchpad supports besides the basics: haptic feedback, click force.
    #[cfg(feature = "test-support")]
    pub haptics: bool,
    /// See `haptics`.
    #[cfg(feature = "test-support")]
    pub click_force: bool,
}

#[cfg(feature = "test-support")]
impl TouchpadState {
    /// Records a change of `key` to `value` that waits for a sign-out. `false`: it must not be made.
    fn record(
        &mut self,
        key: SystemTouchpadKey,
        value: Option<u32>,
        changed: &mut Changes,
    ) -> bool {
        let before = self.values.get(&key).copied();
        if self.shell_listens {
            self.at_sign_in.remove(&key);
            return true;
        }
        if !self.registry_needs_signout || before == value {
            return true;
        }
        if !self.no_records {
            self.at_sign_in.entry(key).or_insert(before);
        } else if !self.at_sign_in.contains_key(&key) && !self.change_unrecorded {
            return false;
        }
        changed.push((key, before));
        true
    }
}

/// One call on the touchpad mock, for tests that check the order of writes.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TouchpadCall {
    /// A read of these keys.
    Read(Vec<SystemTouchpadKey>),
    /// An apply that set these keys.
    Apply(Vec<SystemTouchpadKey>),
    /// A remove that restored these keys.
    Remove(Vec<SystemTouchpadKey>),
}

impl MemorySystemTouchpad {
    /// The state behind this mock, for tests to inspect or to inject failures.
    #[cfg(feature = "test-support")]
    pub fn shared(&self) -> Arc<Mutex<TouchpadState>> {
        self.0.clone()
    }
}

/// Consumes one injected failure, if any is pending.
#[cfg(feature = "test-support")]
fn take_failure(pending: &mut u32, api: &'static str) -> Result<()> {
    if *pending == 0 {
        return Ok(());
    }
    *pending -= 1;
    Err(Error::Os {
        api,
        detail: "injected failure".into(),
    })
}

impl SystemTouchpad for MemorySystemTouchpad {
    fn capabilities(&self) -> Result<SystemCapabilities> {
        #[cfg(feature = "test-support")]
        let (haptics, click_force) = {
            let s = self.0.lock().expect("touchpad mock lock");
            (s.haptics, s.click_force)
        };
        #[cfg(not(feature = "test-support"))]
        let (haptics, click_force) = (false, false);
        Ok(SystemCapabilities {
            touchpad_present: true,
            haptics,
            click_force,
            live_apply: true,
        })
    }
    fn read(&self, keys: &[SystemTouchpadKey]) -> Readings {
        #[cfg_attr(not(feature = "test-support"), allow(unused_mut))]
        let mut s = self.0.lock().expect("touchpad mock lock");
        #[cfg(feature = "test-support")]
        {
            s.calls.push(TouchpadCall::Read(keys.to_vec()));
            if take_failure(&mut s.fail_reads, "read touchpad").is_err() {
                let failed = || take_failure(&mut 1, "read touchpad").map(|()| unreachable!());
                return keys.iter().map(|key| (*key, failed())).collect();
            }
        }
        keys.iter()
            .map(|key| {
                #[cfg(feature = "test-support")]
                if s.unreadable.contains(key) {
                    let failed = take_failure(&mut 1, "read touchpad");
                    return (*key, failed.map(|()| unreachable!()));
                }
                #[cfg(feature = "test-support")]
                if let Some(v) = s.live.as_ref().and_then(|l| l.get(key)) {
                    let reading = Reading {
                        backend: TouchpadBackend::Live,
                        value: Some(*v),
                    };
                    return (*key, Ok(reading));
                }
                let reading = Reading {
                    backend: TouchpadBackend::Registry,
                    value: s.values.get(key).copied(),
                };
                (*key, Ok(reading))
            })
            .collect()
    }
    #[cfg_attr(not(feature = "test-support"), allow(unused_variables))]
    fn apply(
        &mut self,
        backend: TouchpadBackend,
        plan: &SystemPlan,
        changed: &mut Changes,
    ) -> Result<()> {
        let mut s = self.0.lock().expect("touchpad mock lock");
        #[cfg(feature = "test-support")]
        {
            s.calls
                .push(TouchpadCall::Apply(plan.0.keys().copied().collect()));
            take_failure(&mut s.fail_applies, "apply touchpad")?;
            if backend == TouchpadBackend::Live {
                let live = s.live.as_mut().ok_or(Error::Unsupported("live settings"))?;
                live.extend(plan.0.iter().map(|(k, v)| (*k, *v)));
                return Ok(());
            }
        }
        #[cfg(feature = "test-support")]
        let (count, mut fails) = match s.fail_after_keys.take() {
            Some(n) => (n, true),
            None => (usize::MAX, false),
        };
        #[cfg(not(feature = "test-support"))]
        let (count, fails) = (usize::MAX, false);
        for (k, v) in plan.0.iter().take(count) {
            #[cfg(feature = "test-support")]
            if !s.record(*k, Some(*v), changed) {
                fails = true;
                continue;
            }
            s.values.insert(*k, *v);
        }
        if fails {
            return Err(Error::Os {
                api: "apply touchpad",
                detail: "injected failure".into(),
            });
        }
        Ok(())
    }
    #[cfg_attr(not(feature = "test-support"), allow(unused_variables))]
    fn remove(&mut self, keys: &[SystemTouchpadKey], changed: &mut Changes) -> Result<()> {
        let mut s = self.0.lock().expect("touchpad mock lock");
        #[cfg(feature = "test-support")]
        {
            s.calls.push(TouchpadCall::Remove(keys.to_vec()));
            take_failure(&mut s.fail_removes, "remove touchpad")?;
        }
        let mut result = Ok(());
        for key in keys {
            #[cfg(feature = "test-support")]
            if !s.record(*key, None, changed) {
                result = Err(Error::Unsupported("records"));
                continue;
            }
            s.values.remove(key);
        }
        #[cfg(not(feature = "test-support"))]
        let _ = &mut result;
        result
    }
    fn at_sign_in(&self) -> Result<BTreeMap<SystemTouchpadKey, Option<u32>>> {
        #[cfg(feature = "test-support")]
        {
            let s = self.0.lock().expect("touchpad mock lock");
            if s.no_records {
                return Err(Error::Unsupported("records"));
            }
            Ok(s.at_sign_in.clone())
        }
        #[cfg(not(feature = "test-support"))]
        Ok(BTreeMap::new())
    }
    fn change_unrecorded(&mut self) {
        #[cfg(feature = "test-support")]
        {
            self.0.lock().expect("touchpad mock lock").change_unrecorded = true;
        }
    }
}

/// Autostart mode held in memory.
pub struct MemoryAutostart(AutostartMode);

impl Autostart for MemoryAutostart {
    fn mode(&self) -> Result<AutostartMode> {
        Ok(self.0)
    }
    fn owns_task(&self, _: &startup::Ownership) -> Result<bool> {
        Ok(self.0 == AutostartMode::Elevated)
    }
    fn set_mode(&mut self, mode: AutostartMode, _: &startup::Ownership) -> Result<()> {
        self.0 = mode;
        Ok(())
    }
}

/// Never elevated; relaunching is unsupported.
pub struct MockElevation;

impl Elevation for MockElevation {
    fn is_elevated(&self) -> bool {
        false
    }
    fn user_sid(&self) -> Result<UserSid> {
        Err(Error::Unsupported("elevation on mock platform"))
    }
    fn relaunch_elevated(&self, _args: &[&str]) -> Result<crate::HelperExit> {
        Err(Error::Unsupported("elevation on mock platform"))
    }
}

/// Reports no foreground app.
pub struct MockForeground;

impl ForegroundApp for MockForeground {
    fn process_name(&mut self) -> Option<String> {
        None
    }
}

/// Reports 96 DPI everywhere.
pub struct MockDisplays;

impl Displays for MockDisplays {
    fn dpi_at_cursor(&self) -> f32 {
        96.0
    }
}

/// Reports a key press once each time the shared flag is set.
#[derive(Default)]
pub struct MockKeyWatch(pub Arc<AtomicBool>);

impl KeyWatch for MockKeyWatch {
    fn start(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
    fn pressed(&mut self) -> bool {
        self.0.swap(false, Ordering::Relaxed)
    }
}

/// Accepts any hotkey and registers nothing.
pub struct MockHotkeys;

impl Hotkeys for MockHotkeys {
    fn set_pause_hotkey(&mut self, _chord: Option<&KeyChord>) -> Result<()> {
        Ok(())
    }
}

/// Secondary when an agent already accepts on the IPC socket.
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

/// Logs tray calls.
pub struct LogTray;

impl Tray for LogTray {
    fn show(&mut self, visible: bool) -> Result<()> {
        log::info!("[mock tray] visible={visible}");
        Ok(())
    }
    fn set_state(&mut self, state: TrayState) -> Result<()> {
        log::info!("[mock tray] {state:?}");
        Ok(())
    }
    fn set_tooltip(&mut self, text: &str) -> Result<()> {
        log::info!("[mock tray] tooltip={text}");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_core::Button;

    fn button(down: bool) -> OutputCommand {
        OutputCommand::Button {
            button: Button::Primary,
            down,
        }
    }

    #[test]
    fn log_output_keeps_the_newest_commands_up_to_capacity() {
        let mut out = LogOutput::default();
        for _ in 0..LogOutput::CAPACITY {
            out.send(&[button(true)]).unwrap();
        }
        assert_eq!(out.sent().len(), LogOutput::CAPACITY);

        out.send(&[button(false), OutputCommand::ReleaseAll])
            .unwrap();
        assert_eq!(out.sent().len(), LogOutput::CAPACITY);
        let tail: Vec<_> = out.sent().skip(LogOutput::CAPACITY - 3).cloned().collect();
        assert_eq!(
            tail,
            vec![button(true), button(false), OutputCommand::ReleaseAll]
        );
    }

    #[test]
    fn log_output_batch_larger_than_capacity_keeps_its_tail() {
        let mut out = LogOutput::default();
        out.send(&[OutputCommand::ReleaseAll]).unwrap();
        let mut batch = vec![button(true); LogOutput::CAPACITY];
        batch.push(button(false));
        out.send(&batch).unwrap();
        assert_eq!(out.sent().len(), LogOutput::CAPACITY);
        assert_eq!(out.sent().next(), Some(&button(true)));
        assert_eq!(out.sent().last(), Some(&button(false)));
    }
}
