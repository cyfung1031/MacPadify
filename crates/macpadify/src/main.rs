//! `macpadify.exe` — the one portable executable (ARCHITECTURE.md §2). No installer: copy it
//! anywhere and run it. Add a `MacPadifyData` folder next to it for fully portable mode.
//!
//! ```text
//! macpadify                          start the agent and open settings (or, if an agent is
//!                                    running, bring its settings window to the front)
//! macpadify --background             start the agent only (the autostart entry uses this)
//! macpadify --settings               the settings window (started by the agent)
//! macpadify --restore-windows        stop MacPadify and put Windows' touchpad settings back
//! macpadify --uninstall              --restore-windows + remove autostart and the logon task
//! macpadify --help | --version       usage, or the version
//! macpadify --apply-elevation=on|off --for-user=<SID>
//!                                    (internal) run elevated through UAC by the agent
//! macpadify --mock [--script f.mprec] [--loop]
//!                                    mock platform (macOS/Linux dev loop, TESTING.md §1)
//! ```
//!
//! The command line is parsed in `cli`, and failures are reported through `notify`.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod cli;
mod logging;
mod notify;

use mp_agent::AgentOptions;
use mp_config::Paths;
use mp_platform::mock::MockOptions;

use cli::{Command, Mode, Run};

/// Crash restarts before giving up (a crash loop must not spin forever).
const MAX_RESTARTS: u32 = 3;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match cli::parse(&args) {
        Ok(command) => command,
        Err(e) => {
            // Logging has not started, so the failure goes to the CLI error log and to the user.
            let message = format!("{e}\n\nRun `macpadify --help` for the options.");
            let dialog = cli::error_shows_dialog(&args);
            let logs = if cli::error_is_logged(&args) {
                Paths::resolve().map(|p| p.logs())
            } else {
                None
            };
            notify::fatal(logs, &message, dialog);
            std::process::exit(2);
        }
    };
    // Taken before `command` is matched: a background run must not get a dialog.
    let dialog = cli::should_show_dialog(&command);
    let run = match command {
        Command::Run(run) => run,
        Command::Help => {
            notify::info(cli::USAGE);
            std::process::exit(0);
        }
        Command::Version => {
            notify::info(&format!("macpadify {}", env!("CARGO_PKG_VERSION")));
            std::process::exit(0);
        }
    };

    let paths = Paths::resolve();
    // The settings are read only once the user is known to be the right one.
    mp_agent::use_language(None);
    // Before the log is opened: for another user even that would be in the wrong data folder.
    let refused = match &run.mode {
        Mode::ApplyElevation { user, .. } => mp_agent::check_elevation_user(user)
            .err()
            .map(|message| (message, mp_agent::EXIT_ELEVATION_REFUSED)),
        Mode::RestoreWindows => mp_agent::check_maintenance_user()
            .and_then(|()| match &paths {
                Some(paths) => mp_agent::check_originals_owner(paths),
                None => Ok(()),
            })
            .err()
            .map(|message| (message, 1)),
        Mode::Uninstall => mp_agent::check_maintenance_user()
            .err()
            .map(|message| (message, 1)),
        Mode::Agent | Mode::Settings | Mode::Guard(_) => None,
    };
    if let Some((message, code)) = refused {
        notify::fatal(None, &message, dialog);
        std::process::exit(code);
    }

    let log_name = match run.mode {
        Mode::Settings => "settings",
        Mode::Guard(_) => "guard",
        _ => "agent",
    };
    logging::init(paths.as_ref().map(|p| p.logs()), log_name);
    install_panic_hook(&run);

    let Some(paths) = paths else {
        notify::fatal(
            None,
            "no folder for settings: set APPDATA or create MacPadifyData next to the exe",
            dialog,
        );
        std::process::exit(1);
    };
    if !matches!(run.mode, Mode::Agent | Mode::Settings) {
        mp_agent::use_language(Some(&paths));
    }
    let done = |result: Result<(), String>| match result {
        Ok(()) => 0,
        Err(message) => {
            log::error!("{message}");
            notify::fatal(Some(paths.logs()), &message, dialog);
            1
        }
    };
    let code = match run.mode {
        Mode::Agent => mp_agent::run(
            AgentOptions {
                mock: MockOptions {
                    force_mock: run.mock.enabled,
                    script: run.mock.script,
                    loop_script: run.mock.loop_script,
                },
                open_settings: run.open_settings,
                wait_for_previous: run.restarts > 0,
            },
            paths.clone(),
        ),
        Mode::Settings => mp_settings::run(),
        Mode::Guard(pid) => done(mp_agent::guard(pid, &paths)),
        Mode::RestoreWindows => done(mp_agent::restore_windows(&paths)),
        Mode::Uninstall => done(mp_agent::uninstall(&paths)),
        Mode::ApplyElevation { on, .. } => done(mp_agent::apply_elevation(on, &paths)),
    };
    log::logger().flush();
    std::process::exit(code);
}

/// Every panic is logged with a backtrace. A panic on the engine thread is recovered there, and
/// held buttons are released through the output thread, in order with everything else
/// (ARCHITECTURE.md §8). On any other agent thread the process is no longer trustworthy: held
/// mouse buttons are released here, and it restarts itself (bounded, in the same mode) and exits.
fn install_panic_hook(run: &Run) {
    let is_agent = run.mode == Mode::Agent;
    let restart = (run.restarts < MAX_RESTARTS).then(|| cli::restart_args(run));
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        log::error!(
            "panic on thread {thread}: {info}\n{}",
            std::backtrace::Backtrace::force_capture()
        );
        log::logger().flush();
        if !is_agent {
            return;
        }
        if thread == "engine" {
            return;
        }
        mp_platform::emergency_release();
        if let (Some(args), Ok(exe)) = (&restart, std::env::current_exe()) {
            let _ = std::process::Command::new(exe).args(args).spawn();
        }
        std::process::exit(70);
    }));
}
