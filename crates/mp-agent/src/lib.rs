//! Agent mode of `macpadify.exe` — ARCHITECTURE.md §2. Entry points are called by
//! `crates/macpadify/src/main.rs`, which parses the command line.

#![warn(missing_docs)]

mod activate;
mod app;
mod engine_thread;
mod ipc_server;
mod msg;
mod ownership;
mod recorder;
mod session;
mod system;

use std::time::{Duration, Instant};

use mp_config::{LogLevel, Paths, SecondaryClick, Settings};
use mp_ipc::{write_message, UiToAgent};
use mp_platform::mock::MockOptions;
use mp_platform::{AutostartMode, InstanceRole, SuppressPolicy};

/// How `run` starts the agent.
pub struct AgentOptions {
    /// Mock platform options (`--mock`, `--script`, `--loop`).
    pub mock: MockOptions,
    /// Open the settings window once running (plain double-click start); autostart passes false.
    pub open_settings: bool,
    /// Restarted after a crash: wait for the dying instance to release the mutex.
    pub wait_for_previous: bool,
}

/// Run the agent until Quit / sign-out. Returns the process exit code.
pub fn run(opts: AgentOptions, paths: Paths) -> i32 {
    mp_platform::perf::init_process();
    log::info!(
        "MacPadify {} data folder {} (portable: {})",
        env!("CARGO_PKG_VERSION"),
        paths.root.display(),
        paths.portable
    );
    let mut platform = mp_platform::current(&opts.mock);
    let wait = if opts.wait_for_previous {
        Duration::from_secs(5)
    } else {
        Duration::ZERO
    };
    match claim(platform.instance.as_mut(), wait) {
        Ok(InstanceRole::Primary) => {}
        Ok(InstanceRole::Secondary) => {
            // WINDOWS_INTEGRATION.md §7: the running agent shows its window instead.
            if opts.open_settings {
                // This launch is what the user just started, so it may hand the foreground on
                // to the window the agent focuses or starts.
                mp_platform::allow_foreground_handoff();
                send_to_running_agent(UiToAgent::OpenSettings);
            }
            return 0;
        }
        Err(e) => {
            log::error!("{e}");
            return 1;
        }
    }
    match app::App::start(platform, paths) {
        Ok((mut app, rx)) => {
            if opts.open_settings {
                app.open_settings();
            }
            app.run(rx);
            0
        }
        Err(e) => {
            log::error!("agent failed to start: {e}");
            1
        }
    }
}

/// Claim the agent role, retrying for up to `wait` while another instance holds it.
fn claim(
    instance: &mut dyn mp_platform::SingleInstance,
    wait: Duration,
) -> mp_platform::Result<InstanceRole> {
    let deadline = Instant::now() + wait;
    loop {
        match instance.claim()? {
            InstanceRole::Secondary if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200))
            }
            role => return Ok(role),
        }
    }
}

/// `macpadify --restore-windows`: stop a running agent, put Windows touchpad settings back.
pub fn restore_windows(paths: &Paths) -> i32 {
    let Some(mut platform) = take_over() else {
        return 1;
    };
    let mut originals = system::Originals::load(paths);
    match originals.restore(platform.system_touchpad.as_mut()) {
        Ok(()) => 0,
        Err(e) => {
            report_restore_failure(&e, originals.restore_retry_hint());
            1
        }
    }
}

/// `macpadify --uninstall`: the portable app's uninstaller. Removes autostart and the elevated
/// logon task and restores Windows settings; the user then deletes the exe (and data folder).
pub fn uninstall(paths: &Paths) -> i32 {
    let Some(mut platform) = take_over() else {
        return 1;
    };
    // Autostart goes even when the restore fails, so the agent does not re-apply its settings
    // at the next sign-in. A kept originals file stays for `--restore-windows`.
    let mut originals = system::Originals::load(paths);
    let restored = originals.restore(platform.system_touchpad.as_mut());
    let hint = originals.restore_retry_hint();
    let autostart = platform.autostart.set_mode(AutostartMode::Off);
    if let Err(e) = &autostart {
        log::error!("removing autostart failed: {e}");
    }
    match (restored, autostart) {
        (Ok(()), Ok(())) => 0,
        (restored, _) => {
            if let Err(e) = restored {
                report_restore_failure(&e, hint);
            }
            1
        }
    }
}

/// Logs and prints (the GUI-subsystem exe has no console, so the log is the lasting record).
fn report_restore_failure(e: &mp_platform::Error, hint: Option<&str>) {
    let message = restore_failure_message(e, hint);
    log::error!("{message}");
    eprintln!("{message}");
}

/// The text for a failed restore. `hint` says what happens to the originals file when it is
/// kept; a damaged file is instead named by the error itself, with the step the user must take.
fn restore_failure_message(e: &mp_platform::Error, hint: Option<&str>) -> String {
    match hint {
        Some(hint) => {
            format!("MacPadify could not put the Windows touchpad settings back: {e}. {hint}")
        }
        None => format!("MacPadify could not put the Windows touchpad settings back: {e}."),
    }
}

/// `macpadify --apply-elevation=on|off`, started elevated through UAC by the agent.
/// Stops the running agent, switches autostart between the elevated logon task and the `Run`
/// value, and starts the agent again in the new mode. Exit code 0 on success.
pub fn apply_elevation(on: bool) -> i32 {
    let Some(mut platform) = take_over() else {
        return 1;
    };
    let mode = if on {
        AutostartMode::Elevated
    } else {
        AutostartMode::User
    };
    let applied = platform.autostart.set_mode(mode);
    if let Err(e) = &applied {
        log::error!("switching autostart to {mode:?} failed: {e}");
    }
    // Release the agent mutex before the new agent starts. When the switch failed, the agent
    // still starts again (in the old mode), so the user is never left without one.
    drop(platform);
    let elevated = on && applied.is_ok();
    if let Err(e) = mp_platform::launch_agent(elevated) {
        log::error!("starting the agent again failed: {e}");
        return 1;
    }
    i32::from(applied.is_err())
}

/// Ask a running agent to quit and wait until this process can claim the agent role.
fn take_over() -> Option<mp_platform::Platform> {
    let mut platform = mp_platform::current(&MockOptions::default());
    match platform.instance.claim() {
        Ok(InstanceRole::Primary) => return Some(platform),
        Ok(InstanceRole::Secondary) => send_to_running_agent(UiToAgent::Quit),
        Err(e) => {
            log::error!("{e}");
            return None;
        }
    }
    match claim(platform.instance.as_mut(), Duration::from_secs(5)) {
        Ok(InstanceRole::Primary) => Some(platform),
        Ok(InstanceRole::Secondary) => {
            log::error!("the running MacPadify agent did not quit");
            None
        }
        Err(e) => {
            log::error!("{e}");
            None
        }
    }
}

/// One-shot message to the running agent. `OpenSettings` goes alone (the launcher exception);
/// anything else needs a session, so a `Hello` is sent first.
fn send_to_running_agent(msg: UiToAgent) {
    let name = mp_platform::ipc::endpoint_name();
    match mp_platform::ipc::connect(&name) {
        Ok(mut s) => {
            let hello = launcher_hello();
            let sent = if msg == UiToAgent::OpenSettings {
                write_message(&mut s, &msg)
            } else {
                write_message(&mut s, &hello).and_then(|()| write_message(&mut s, &msg))
            };
            if let Err(e) = sent {
                log::warn!("cannot reach the running agent: {e}");
            }
        }
        Err(e) => log::warn!("cannot reach the running agent: {e}"),
    }
}

/// The `Hello` a one-shot launcher (`--uninstall`, `--restore-windows`, `--open-settings`) sends
/// first. `window` is `false`: a launcher is never the settings window, so it may take over while
/// one is open (UI_DESIGN.md §7).
fn launcher_hello() -> UiToAgent {
    UiToAgent::Hello {
        protocol: mp_ipc::PROTOCOL_VERSION,
        window: false,
    }
}

/// Start the settings window: this same executable with `--settings`.
pub fn launch_settings_ui() {
    match std::env::current_exe() {
        Ok(exe) => {
            if let Err(e) = std::process::Command::new(&exe).arg("--settings").spawn() {
                log::error!("cannot start {} --settings: {e}", exe.display());
            }
        }
        Err(e) => log::error!("cannot locate own executable: {e}"),
    }
}

/// The `log` filter for the settings' log level (`general.log_level`).
pub fn level_filter(level: LogLevel) -> log::LevelFilter {
    match level {
        LogLevel::Off => log::LevelFilter::Off,
        LogLevel::Error => log::LevelFilter::Error,
        LogLevel::Warn => log::LevelFilter::Warn,
        LogLevel::Info => log::LevelFilter::Info,
        LogLevel::Debug => log::LevelFilter::Debug,
        LogLevel::Trace => log::LevelFilter::Trace,
    }
}

/// Which OS mouse events must be swallowed for the current settings (SETTINGS_SPEC.md §9).
pub fn suppress_policy(s: &Settings) -> SuppressPolicy {
    if !s.general.enabled {
        return SuppressPolicy::default();
    }
    SuppressPolicy {
        // Only an engine that works may take input away from Windows (ENGINE_*_READY).
        pointer_motion: mp_config::runs_macpadify_pointer(s),
        wheel: mp_config::runs_macpadify_scroll(s),
        bottom_left_click: s.point_click.secondary_click == SecondaryClick::BottomLeft,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_config::{SystemPlan, SystemTouchpadKey as K};
    use mp_platform::mock::MemorySystemTouchpad;

    /// The unfinished MacPadify pointer and scroll engines never take input away from Windows:
    /// choosing them suppresses nothing until they work (ROADMAP P5).
    #[test]
    fn unfinished_engines_suppress_no_windows_input() {
        let mut s = Settings::default();
        s.point_click.pointer_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
        let policy = suppress_policy(&s);
        assert!(!policy.pointer_motion && !policy.wheel);
        assert_eq!(policy, SuppressPolicy::default());
    }

    #[test]
    fn every_log_level_maps_to_its_filter() {
        assert_eq!(level_filter(LogLevel::Off), log::LevelFilter::Off);
        assert_eq!(level_filter(LogLevel::Warn), log::LevelFilter::Warn);
        assert_eq!(level_filter(LogLevel::Debug), log::LevelFilter::Debug);
        assert_eq!(level_filter(LogLevel::default()), log::LevelFilter::Info);
    }

    #[test]
    fn damaged_file_message_names_the_quarantine_and_the_manual_step() {
        let paths = system::scratch_paths("damaged-restore-message");
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.windows_originals(), "TapEnabled = [ broken").unwrap();
        let mut originals = system::Originals::load(&paths);
        let mut touchpad = MemorySystemTouchpad::default();

        let e = originals.restore(&mut touchpad).unwrap_err();
        let message = restore_failure_message(&e, originals.restore_retry_hint());

        let quarantine = paths.root.join("windows-originals.corrupt.toml");
        assert!(
            message.contains(&quarantine.display().to_string()),
            "{message}"
        );
        assert!(message.contains("then delete"), "{message}");
        assert!(!message.contains("kept"), "{message}");
    }

    #[test]
    fn failed_write_message_says_the_file_is_kept() {
        let paths = system::scratch_paths("failed-restore-message");
        let mut touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        state.lock().unwrap().values.insert(K::TapEnabled, 1);
        let mut originals = system::Originals::load(&paths);
        let plan = SystemPlan([(K::TapEnabled, 0)].into_iter().collect());
        originals.apply_plan(&mut touchpad, &plan, true).unwrap();
        state.lock().unwrap().fail_applies = 1;

        let e = originals.restore(&mut touchpad).unwrap_err();
        let message = restore_failure_message(&e, originals.restore_retry_hint());

        assert!(
            message.contains("windows-originals.toml is kept"),
            "{message}"
        );
        assert!(paths.windows_originals().exists());
    }

    #[test]
    fn the_launcher_hello_is_a_session_opener_that_is_not_a_settings_window() {
        match launcher_hello() {
            UiToAgent::Hello { protocol, window } => {
                assert_eq!(protocol, mp_ipc::PROTOCOL_VERSION);
                assert!(!window, "a launcher must not count as the settings window");
            }
            other => panic!("the launcher sent {other:?} instead of a Hello"),
        }
    }
}
