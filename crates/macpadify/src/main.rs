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
//! macpadify --apply-elevation=on|off (internal) run elevated through UAC by the agent
//! macpadify --mock [--script f.mprec] [--loop]
//!                                    mock platform (macOS/Linux dev loop, TESTING.md §1)
//! ```

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod logging;

use std::path::PathBuf;

use mp_agent::AgentOptions;
use mp_config::Paths;
use mp_platform::mock::MockOptions;

/// Crash restarts before giving up (a crash loop must not spin forever).
const MAX_RESTARTS: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Agent,
    Settings,
    RestoreWindows,
    Uninstall,
    ApplyElevation(bool),
}

struct Cli {
    mode: Mode,
    open_settings: bool,
    restarts: u32,
    mock: MockOptions,
}

fn parse_args() -> Result<Cli, String> {
    let mut cli = Cli {
        mode: Mode::Agent,
        open_settings: true,
        restarts: 0,
        mock: MockOptions::default(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--background" => cli.open_settings = false,
            "--settings" => cli.mode = Mode::Settings,
            "--restore-windows" => cli.mode = Mode::RestoreWindows,
            "--uninstall" => cli.mode = Mode::Uninstall,
            "--apply-elevation=on" => cli.mode = Mode::ApplyElevation(true),
            "--apply-elevation=off" => cli.mode = Mode::ApplyElevation(false),
            "--mock" => cli.mock.force_mock = true,
            "--script" => {
                cli.mock.script = Some(PathBuf::from(args.next().ok_or("--script needs a path")?))
            }
            "--loop" => cli.mock.loop_script = true,
            other => match other.strip_prefix("--restarts=") {
                Some(n) => cli.restarts = n.parse().map_err(|_| format!("bad {other}"))?,
                None => return Err(format!("unknown argument {other}")),
            },
        }
    }
    Ok(cli)
}

fn main() {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let paths = Paths::resolve();
    let log_name = if cli.mode == Mode::Settings {
        "settings"
    } else {
        "agent"
    };
    logging::init(paths.as_ref().map(|p| p.logs()), log_name);
    install_panic_hook(cli.mode, cli.restarts);

    let Some(paths) = paths else {
        log::error!("no folder for settings: set APPDATA or create MacPadifyData next to the exe");
        std::process::exit(1);
    };
    let code = match cli.mode {
        Mode::Agent => mp_agent::run(
            AgentOptions {
                mock: cli.mock,
                open_settings: cli.open_settings,
                wait_for_previous: cli.restarts > 0,
            },
            paths,
        ),
        Mode::Settings => mp_settings::run(),
        Mode::RestoreWindows => mp_agent::restore_windows(&paths),
        Mode::Uninstall => mp_agent::uninstall(&paths),
        Mode::ApplyElevation(on) => mp_agent::apply_elevation(on),
    };
    log::logger().flush();
    std::process::exit(code);
}

/// Every panic is logged with a backtrace. In the agent, held mouse buttons are released at
/// once. A panic on the engine thread is recovered there (ARCHITECTURE.md §8); on any other
/// agent thread the process is no longer trustworthy, so it restarts itself (bounded) and exits.
fn install_panic_hook(mode: Mode, restarts: u32) {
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
        if mode != Mode::Agent {
            return;
        }
        mp_platform::emergency_release();
        if thread == "engine" {
            return;
        }
        if restarts < MAX_RESTARTS {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe)
                    .arg("--background")
                    .arg(format!("--restarts={}", restarts + 1))
                    .spawn();
            }
        }
        std::process::exit(70);
    }));
}
