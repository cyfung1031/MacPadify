//! Command-line parsing for `macpadify` (docs/ARCHITECTURE.md §2). Pure: it reads no environment
//! and touches no files, so every rule is covered by the tests below. Each error names the
//! offending option and says what would have been accepted.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use mp_platform::sid::UserSid;

/// Usage text for `--help`. Internal options (`--apply-elevation`, `--guard`, `--for-user`,
/// `--restarts`) are left out.
pub const USAGE: &str = "\
usage: macpadify [option]

With no option, starts the agent and opens its settings window (or brings the running
settings window to the front).

options:
  --background            start the agent only (the autostart entry uses this)
  --settings              open the settings window
  --restore-windows       stop MacPadify and put Windows' touchpad settings back
  --uninstall             --restore-windows, and remove autostart and the logon task
  -h, --help              show this help
  --version               show the version

mock platform (development, docs/TESTING.md section 1):
  --mock                  run the agent on the mock platform
  --script <file.mprec>   replay a recording as input (needs --mock)
  --loop                  replay the --script forever (needs --script)";

/// What one run of `macpadify` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// The agent, with the settings window unless `--background` was given.
    Agent,
    Settings,
    RestoreWindows,
    Uninstall,
    /// Internal: run elevated through UAC by the agent.
    ApplyElevation {
        /// The wanted mode, from `--apply-elevation=on|off`.
        on: bool,
        /// The user of that agent, from `--for-user`. The helper refuses to run as anyone else.
        user: UserSid,
    },
    /// Internal: started by the agent. Gives Windows its touchpad settings back if the agent of this
    /// process id is killed.
    Guard(u32),
}

/// A parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    Run(Run),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub mode: Mode,
    /// Open the settings window once the agent runs. `--background` (autostart) turns it off.
    pub open_settings: bool,
    /// Crash restarts so far, from `--restarts=n` (written by the agent's panic hook).
    pub restarts: u32,
    pub mock: Mock,
}

/// Options for the mock platform. `--script` and `--loop` only make sense with `--mock`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mock {
    pub enabled: bool,
    pub script: Option<PathBuf>,
    pub loop_script: bool,
}

/// The arguments that start the agent of `run` again after a crash: in the background, counting
/// the restart. A mock run stays one; without `--mock` it would come back on the real touchpad.
pub fn restart_args(run: &Run) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "--background".into(),
        format!("--restarts={}", run.restarts + 1).into(),
    ];
    if run.mock.enabled {
        args.push("--mock".into());
        if let Some(script) = &run.mock.script {
            args.push("--script".into());
            args.push(script.into());
        }
        if run.mock.loop_script {
            args.push("--loop".into());
        }
    }
    args
}

/// Why a command line was rejected. The message is shown to the user as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgError {
    /// Not a known option, or a stray word.
    Unknown(String),
    /// An option that takes a value was given none.
    MissingValue {
        flag: &'static str,
        usage: &'static str,
    },
    /// A value that the option cannot use.
    BadValue {
        flag: &'static str,
        value: String,
        expected: &'static str,
    },
    /// `--flag=value` on an option that takes no value.
    UnexpectedValue(&'static str),
    /// The same option given twice.
    Repeated(&'static str),
    /// Two options that cannot be used together.
    Conflict {
        flag: &'static str,
        with: &'static str,
    },
    /// An option that needs another option to be present.
    Requires {
        flag: &'static str,
        needs: &'static str,
    },
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgError::Unknown(arg) => write!(f, "unknown argument `{arg}`"),
            ArgError::MissingValue { flag, usage } => {
                write!(f, "{flag} needs a value, as in {usage}")
            }
            ArgError::BadValue {
                flag,
                value,
                expected,
            } => write!(f, "invalid value `{value}` for {flag}; expected {expected}"),
            ArgError::UnexpectedValue(flag) => write!(f, "{flag} does not take a value"),
            ArgError::Repeated(flag) => write!(f, "{flag} was given more than once"),
            ArgError::Conflict { flag, with } => write!(f, "{flag} cannot be used with {with}"),
            ArgError::Requires { flag, needs } => write!(f, "{flag} needs {needs}"),
        }
    }
}

/// Parses the arguments after the program name.
pub fn parse<S: AsRef<str>>(args: impl IntoIterator<Item = S>) -> Result<Command, ArgError> {
    let args: Vec<String> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let mut rest = args.iter();
    let mut run = Run {
        mode: Mode::Agent,
        open_settings: true,
        restarts: 0,
        mock: Mock::default(),
    };
    let mut elevation: Option<bool> = None;
    let mut user: Option<UserSid> = None;
    // Canonical names of every option given, in order. Drives the duplicate and conflict checks.
    let mut given: Vec<&'static str> = Vec::new();

    while let Some(arg) = rest.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let flag = canonical(name).ok_or_else(|| ArgError::Unknown(arg.clone()))?;
        if given.contains(&flag) {
            return Err(ArgError::Repeated(flag));
        }
        given.push(flag);

        match flag {
            "--background" => {
                no_value(flag, inline)?;
                run.open_settings = false;
            }
            "--settings" => {
                no_value(flag, inline)?;
                run.mode = Mode::Settings;
            }
            "--restore-windows" => {
                no_value(flag, inline)?;
                run.mode = Mode::RestoreWindows;
            }
            "--uninstall" => {
                no_value(flag, inline)?;
                run.mode = Mode::Uninstall;
            }
            "--mock" => {
                no_value(flag, inline)?;
                run.mock.enabled = true;
            }
            "--loop" => {
                no_value(flag, inline)?;
                run.mock.loop_script = true;
            }
            "--help" | "--version" => no_value(flag, inline)?,
            "--apply-elevation" => {
                let value = take_value(flag, "--apply-elevation=on", inline, &mut rest)?;
                elevation = Some(match value {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::BadValue {
                            flag,
                            value: value.to_owned(),
                            expected: "on or off",
                        })
                    }
                });
            }
            "--for-user" => {
                let value = take_value(flag, "--for-user=<SID>", inline, &mut rest)?;
                user = Some(UserSid::parse(value).ok_or_else(|| ArgError::BadValue {
                    flag,
                    value: value.to_owned(),
                    expected: "a user SID",
                })?);
            }
            "--guard" => {
                let value = take_value(flag, "--guard=<process id>", inline, &mut rest)?;
                run.mode = Mode::Guard(value.parse().map_err(|_| ArgError::BadValue {
                    flag,
                    value: value.to_owned(),
                    expected: "a process id",
                })?);
            }
            "--restarts" => {
                let value = take_value(flag, "--restarts=<number>", inline, &mut rest)?;
                run.restarts = value.parse().map_err(|_| ArgError::BadValue {
                    flag,
                    value: value.to_owned(),
                    expected: "a whole number",
                })?;
            }
            "--script" => {
                let value = take_value(flag, "--script <file.mprec>", inline, &mut rest)?;
                run.mock.script = Some(PathBuf::from(value));
            }
            _ => unreachable!("canonical() returns only the names matched here"),
        }
    }

    let modes: Vec<&'static str> = given.iter().copied().filter(|f| is_mode(f)).collect();
    if modes.len() > 1 {
        return Err(ArgError::Conflict {
            flag: modes[1],
            with: modes[0],
        });
    }
    if let Some(&only) = modes.first() {
        if let Some(agent_only) = given.iter().copied().find(|f| is_agent_only(f)) {
            return Err(ArgError::Conflict {
                flag: agent_only,
                with: only,
            });
        }
        match only {
            "--help" => return Ok(Command::Help),
            "--version" => return Ok(Command::Version),
            _ => {}
        }
    }
    match (elevation, user) {
        (None, None) => {}
        (Some(on), Some(user)) => run.mode = Mode::ApplyElevation { on, user },
        (Some(_), None) => {
            return Err(ArgError::Requires {
                flag: "--apply-elevation",
                needs: "--for-user",
            })
        }
        (None, Some(_)) => {
            return Err(ArgError::Requires {
                flag: "--for-user",
                needs: "--apply-elevation",
            })
        }
    }

    if run.mock.loop_script && run.mock.script.is_none() {
        return Err(ArgError::Requires {
            flag: "--loop",
            needs: "--script",
        });
    }
    if !run.mock.enabled {
        if run.mock.script.is_some() {
            return Err(ArgError::Requires {
                flag: "--script",
                needs: "--mock",
            });
        }
        if run.mock.loop_script {
            return Err(ArgError::Requires {
                flag: "--loop",
                needs: "--mock",
            });
        }
    }
    Ok(Command::Run(run))
}

/// Whether a failure while running `command` may open a message box in the Windows release build.
/// A background run (autostart, or the panic hook's restart) has nobody watching it, so a dialog
/// would sit on screen at every logon: it logs only. Every other run was started by a person, or by
/// the agent for a person (settings, maintenance, UAC elevation), and may show one.
pub fn should_show_dialog(command: &Command) -> bool {
    !matches!(
        command,
        Command::Run(Run {
            mode: Mode::Agent,
            open_settings: false,
            ..
        }) | Command::Run(Run {
            mode: Mode::Guard(_),
            ..
        })
    )
}

/// The same decision for a command line that did not parse, so there is no `Command`. A line with
/// `--background` in it is a background launch.
pub fn error_shows_dialog(args: &[String]) -> bool {
    !args
        .iter()
        .any(|arg| matches!(arg.split('=').next(), Some("--background" | "--guard")))
}

/// Whether a command line that did not parse is written to the error log. Not one for the elevated
/// helper: it may run as another user, whose data folder is the wrong place, and without a valid
/// `--for-user` nobody can tell.
pub fn error_is_logged(args: &[String]) -> bool {
    !args.iter().any(|arg| {
        matches!(
            arg.split('=').next(),
            Some("--apply-elevation" | "--for-user")
        )
    })
}

/// The canonical name of an option, or `None` if it is not one.
fn canonical(name: &str) -> Option<&'static str> {
    Some(match name {
        "--help" | "-h" => "--help",
        "--version" => "--version",
        "--background" => "--background",
        "--settings" => "--settings",
        "--restore-windows" => "--restore-windows",
        "--uninstall" => "--uninstall",
        "--apply-elevation" => "--apply-elevation",
        "--for-user" => "--for-user",
        "--guard" => "--guard",
        "--restarts" => "--restarts",
        "--mock" => "--mock",
        "--script" => "--script",
        "--loop" => "--loop",
        _ => return None,
    })
}

/// Options that select what the process does. At most one may be given.
fn is_mode(flag: &str) -> bool {
    matches!(
        flag,
        "--help"
            | "--version"
            | "--settings"
            | "--restore-windows"
            | "--uninstall"
            | "--apply-elevation"
            | "--guard"
    )
}

/// Options that only make sense when the process runs the agent.
fn is_agent_only(flag: &str) -> bool {
    matches!(
        flag,
        "--background" | "--restarts" | "--mock" | "--script" | "--loop"
    )
}

fn no_value(flag: &'static str, inline: Option<&str>) -> Result<(), ArgError> {
    match inline {
        Some(_) => Err(ArgError::UnexpectedValue(flag)),
        None => Ok(()),
    }
}

/// The value of an option that takes one: `--flag=value`, or the next argument as `--flag value`.
/// The next argument is not taken when it looks like another option, so `--script --mock` reports
/// the missing path instead of using `--mock` as one.
fn take_value<'a>(
    flag: &'static str,
    usage: &'static str,
    inline: Option<&'a str>,
    rest: &mut std::slice::Iter<'a, String>,
) -> Result<&'a str, ArgError> {
    let value = match inline {
        Some(value) => value,
        None => match rest.as_slice().first() {
            Some(next) if !next.starts_with("--") => {
                rest.next();
                next.as_str()
            }
            _ => "",
        },
    };
    if value.is_empty() {
        Err(ArgError::MissingValue { flag, usage })
    } else {
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Run {
        match parse(args) {
            Ok(Command::Run(run)) => run,
            other => panic!("expected a run for {args:?}, got {other:?}"),
        }
    }

    fn error(args: &[&str]) -> ArgError {
        match parse(args) {
            Err(e) => e,
            other => panic!("expected an error for {args:?}, got {other:?}"),
        }
    }

    fn message(args: &[&str]) -> String {
        error(args).to_string()
    }

    #[test]
    fn no_arguments_start_the_agent_and_open_settings() {
        let r = run(&[]);
        assert_eq!(r.mode, Mode::Agent);
        assert!(r.open_settings);
        assert_eq!(r.restarts, 0);
        assert_eq!(r.mock, Mock::default());
    }

    #[test]
    fn background_starts_the_agent_without_settings() {
        let r = run(&["--background"]);
        assert_eq!(r.mode, Mode::Agent);
        assert!(!r.open_settings);
    }

    #[test]
    fn each_maintenance_mode_is_selected() {
        assert_eq!(run(&["--settings"]).mode, Mode::Settings);
        assert_eq!(run(&["--restore-windows"]).mode, Mode::RestoreWindows);
        assert_eq!(run(&["--uninstall"]).mode, Mode::Uninstall);
    }

    #[test]
    fn the_guard_takes_a_process_id_and_stays_silent() {
        assert_eq!(run(&["--guard=1234"]).mode, Mode::Guard(1234));
        assert!(parse(&["--guard=x".to_string()]).is_err());
        assert!(!dialog(&["--guard=1234"]));
        assert!(!error_shows_dialog(&["--guard=x".to_string()]));
    }

    #[test]
    fn apply_elevation_takes_on_or_off_and_the_user() {
        let sid = "S-1-5-21-1-2-3-1001";
        let mode = |on| Mode::ApplyElevation {
            on,
            user: UserSid::parse(sid).unwrap(),
        };
        let user = format!("--for-user={sid}");
        assert_eq!(run(&["--apply-elevation=on", &user]).mode, mode(true));
        assert_eq!(run(&[&user, "--apply-elevation=off"]).mode, mode(false));
        assert_eq!(
            run(&["--apply-elevation", "off", "--for-user", sid]).mode,
            mode(false)
        );
    }

    /// Without the user the helper could not tell that it runs as someone else.
    #[test]
    fn apply_elevation_and_its_user_need_each_other() {
        assert_eq!(
            message(&["--apply-elevation=on"]),
            "--apply-elevation needs --for-user"
        );
        for args in [
            &["--for-user=S-1-5-21-1"][..],
            &["--uninstall", "--for-user=S-1-5-21-1"],
        ] {
            assert_eq!(message(args), "--for-user needs --apply-elevation");
        }
    }

    #[test]
    fn for_user_rejects_values_that_are_not_sids() {
        assert_eq!(
            message(&["--apply-elevation=on", "--for-user=me"]),
            "invalid value `me` for --for-user; expected a user SID"
        );
        for args in [&["--for-user"][..], &["--for-user="]] {
            assert_eq!(
                message(args),
                "--for-user needs a value, as in --for-user=<SID>"
            );
        }
    }

    #[test]
    fn apply_elevation_rejects_other_values() {
        assert_eq!(
            message(&["--apply-elevation=maybe"]),
            "invalid value `maybe` for --apply-elevation; expected on or off"
        );
        assert_eq!(
            message(&["--apply-elevation"]),
            "--apply-elevation needs a value, as in --apply-elevation=on"
        );
    }

    /// MP-01: a crashed mock run restarts as the same mock run, a real one as a real one.
    #[test]
    fn a_restart_keeps_the_mock_options() {
        for args in [
            vec!["--mock"],
            vec!["--mock", "--script", "my dir/a=b.mprec", "--loop"],
            vec!["--background", "--restarts=2"],
        ] {
            let before = run(&args);
            let again: Vec<String> = restart_args(&before)
                .into_iter()
                .map(|a| a.into_string().unwrap())
                .collect();
            let again: Vec<&str> = again.iter().map(String::as_str).collect();
            let after = run(&again);
            assert_eq!(after.mock, before.mock, "{args:?}");
            assert_eq!(after.restarts, before.restarts + 1);
            assert!(!after.open_settings);
        }
    }

    #[test]
    fn restarts_takes_a_count() {
        assert_eq!(run(&["--restarts=0"]).restarts, 0);
        assert_eq!(run(&["--background", "--restarts=3"]).restarts, 3);
        assert_eq!(run(&["--restarts", "2"]).restarts, 2);
    }

    #[test]
    fn restarts_rejects_values_that_are_not_counts() {
        assert_eq!(
            message(&["--restarts=abc"]),
            "invalid value `abc` for --restarts; expected a whole number"
        );
        assert_eq!(
            message(&["--restarts=-1"]),
            "invalid value `-1` for --restarts; expected a whole number"
        );
        assert_eq!(
            message(&["--restarts"]),
            "--restarts needs a value, as in --restarts=<number>"
        );
    }

    #[test]
    fn mock_is_off_by_default_and_on_with_mock() {
        assert!(!run(&[]).mock.enabled);
        assert!(run(&["--mock"]).mock.enabled);
    }

    #[test]
    fn script_and_loop_with_mock_are_accepted() {
        let r = run(&["--mock", "--script", "fixtures/demo.mprec", "--loop"]);
        assert!(r.mock.enabled);
        assert_eq!(r.mock.script, Some(PathBuf::from("fixtures/demo.mprec")));
        assert!(r.mock.loop_script);
    }

    #[test]
    fn script_accepts_the_equals_form_and_keeps_later_equals_signs() {
        let r = run(&["--mock", "--script=a=b.mprec"]);
        assert_eq!(r.mock.script, Some(PathBuf::from("a=b.mprec")));
    }

    #[test]
    fn script_path_may_contain_spaces_when_passed_as_one_argument() {
        let r = run(&["--mock", "--script", "my dir/demo.mprec"]);
        assert_eq!(r.mock.script, Some(PathBuf::from("my dir/demo.mprec")));
    }

    #[test]
    fn script_without_mock_is_rejected() {
        assert_eq!(
            message(&["--script", "demo.mprec"]),
            "--script needs --mock"
        );
        assert_eq!(
            message(&["--script=demo.mprec", "--loop"]),
            "--script needs --mock"
        );
    }

    #[test]
    fn loop_without_script_is_rejected() {
        assert_eq!(message(&["--mock", "--loop"]), "--loop needs --script");
        assert_eq!(message(&["--loop"]), "--loop needs --script");
    }

    #[test]
    fn script_without_a_path_is_rejected() {
        assert_eq!(
            message(&["--mock", "--script"]),
            "--script needs a value, as in --script <file.mprec>"
        );
        assert_eq!(
            message(&["--mock", "--script="]),
            "--script needs a value, as in --script <file.mprec>"
        );
    }

    #[test]
    fn script_does_not_take_the_next_option_as_its_path() {
        assert_eq!(
            message(&["--script", "--mock"]),
            "--script needs a value, as in --script <file.mprec>"
        );
    }

    #[test]
    fn unknown_options_and_stray_words_are_rejected() {
        assert_eq!(
            message(&["--frobnicate"]),
            "unknown argument `--frobnicate`"
        );
        assert_eq!(message(&["settings"]), "unknown argument `settings`");
        assert_eq!(message(&["--mock", "-x"]), "unknown argument `-x`");
        assert_eq!(message(&["--Mock"]), "unknown argument `--Mock`");
    }

    #[test]
    fn options_that_take_no_value_reject_one() {
        assert_eq!(message(&["--mock=yes"]), "--mock does not take a value");
        assert_eq!(message(&["--mock="]), "--mock does not take a value");
        assert_eq!(
            message(&["--settings=1"]),
            "--settings does not take a value"
        );
        assert_eq!(message(&["--help=me"]), "--help does not take a value");
    }

    #[test]
    fn repeated_options_are_rejected() {
        assert_eq!(
            message(&["--mock", "--mock"]),
            "--mock was given more than once"
        );
        assert_eq!(
            message(&["--settings", "--settings"]),
            "--settings was given more than once"
        );
        assert_eq!(
            message(&["--background", "--background"]),
            "--background was given more than once"
        );
        assert_eq!(
            message(&["--mock", "--script", "a.mprec", "--script", "b.mprec"]),
            "--script was given more than once"
        );
        assert_eq!(
            message(&["--restarts=1", "--restarts=2"]),
            "--restarts was given more than once"
        );
        assert_eq!(
            message(&["--apply-elevation=on", "--apply-elevation=off"]),
            "--apply-elevation was given more than once"
        );
    }

    #[test]
    fn short_and_long_help_count_as_the_same_option() {
        assert_eq!(
            message(&["--help", "-h"]),
            "--help was given more than once"
        );
    }

    #[test]
    fn maintenance_modes_cannot_be_combined() {
        assert_eq!(
            message(&["--settings", "--uninstall"]),
            "--uninstall cannot be used with --settings"
        );
        assert_eq!(
            message(&["--uninstall", "--settings"]),
            "--settings cannot be used with --uninstall"
        );
        assert_eq!(
            message(&["--restore-windows", "--uninstall"]),
            "--uninstall cannot be used with --restore-windows"
        );
        assert_eq!(
            message(&["--apply-elevation=on", "--settings"]),
            "--settings cannot be used with --apply-elevation"
        );
    }

    #[test]
    fn agent_only_options_cannot_be_used_with_a_maintenance_mode() {
        assert_eq!(
            message(&["--background", "--settings"]),
            "--background cannot be used with --settings"
        );
        assert_eq!(
            message(&["--mock", "--settings"]),
            "--mock cannot be used with --settings"
        );
        assert_eq!(
            message(&["--restore-windows", "--background"]),
            "--background cannot be used with --restore-windows"
        );
        assert_eq!(
            message(&["--uninstall", "--restarts=1"]),
            "--restarts cannot be used with --uninstall"
        );
        assert_eq!(
            message(&["--apply-elevation=on", "--script", "a.mprec", "--mock"]),
            "--script cannot be used with --apply-elevation"
        );
    }

    #[test]
    fn help_and_version_stand_alone() {
        assert_eq!(parse(["--help"]), Ok(Command::Help));
        assert_eq!(parse(["-h"]), Ok(Command::Help));
        assert_eq!(parse(["--version"]), Ok(Command::Version));
        assert_eq!(
            message(&["--help", "--version"]),
            "--version cannot be used with --help"
        );
        assert_eq!(
            message(&["--version", "--settings"]),
            "--settings cannot be used with --version"
        );
        assert_eq!(
            message(&["--help", "--background"]),
            "--background cannot be used with --help"
        );
        assert_eq!(
            message(&["--mock", "--version"]),
            "--mock cannot be used with --version"
        );
    }

    #[test]
    fn agent_restart_arguments_from_the_panic_hook_parse() {
        let r = run(&["--background", "--restarts=1"]);
        assert_eq!(r.mode, Mode::Agent);
        assert!(!r.open_settings);
        assert_eq!(r.restarts, 1);
    }

    #[test]
    fn the_first_error_in_the_line_is_reported() {
        assert_eq!(
            message(&["--frobnicate", "--mock", "--mock"]),
            "unknown argument `--frobnicate`"
        );
        assert_eq!(
            message(&["--mock", "--mock", "--frobnicate"]),
            "--mock was given more than once"
        );
    }

    #[test]
    fn conflicts_are_checked_before_mock_requirements() {
        assert_eq!(
            message(&["--settings", "--script", "a.mprec"]),
            "--script cannot be used with --settings"
        );
    }

    #[test]
    fn every_error_message_is_one_line() {
        let cases: &[&[&str]] = &[
            &["--x"],
            &["--script"],
            &["--restarts=q"],
            &["--mock=1"],
            &["--mock", "--mock"],
            &["--settings", "--uninstall"],
            &["--loop"],
        ];
        for case in cases {
            assert!(!message(case).contains('\n'), "{case:?}");
        }
    }

    /// The dialog decision for a parsed command line.
    fn dialog(args: &[&str]) -> bool {
        should_show_dialog(&parse(args).expect("valid command line"))
    }

    #[test]
    fn background_runs_never_show_a_dialog() {
        assert!(!dialog(&["--background"]));
        assert!(!dialog(&["--background", "--restarts=2"]));
        assert!(!dialog(&["--mock", "--background"]));
    }

    #[test]
    fn interactive_runs_may_show_a_dialog() {
        assert!(dialog(&[]), "a plain launch");
        assert!(dialog(&["--mock"]), "a plain mock launch");
        assert!(dialog(&["--settings"]));
        assert!(dialog(&["--restore-windows"]));
        assert!(dialog(&["--uninstall"]));
        assert!(dialog(&["--apply-elevation=on", "--for-user=S-1-5-21-1"]));
        assert!(dialog(&["--help"]));
        assert!(dialog(&["--version"]));
    }

    #[test]
    fn a_failed_background_command_line_logs_only() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        assert!(!error_shows_dialog(&args(&[
            "--background",
            "--frobnicate"
        ])));
        assert!(!error_shows_dialog(&args(&["--background=1"])));
        assert!(!error_shows_dialog(&args(&[
            "--restarts=q",
            "--background"
        ])));
    }

    #[test]
    fn a_failed_helper_command_line_is_not_logged() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        assert!(!error_is_logged(&args(&["--apply-elevation=on"])));
        assert!(!error_is_logged(&args(&["--apply-elevation", "on"])));
        assert!(!error_is_logged(&args(&["--x", "--for-user=me"])));
        assert!(error_is_logged(&args(&["--uninstall", "--x"])));
    }

    #[test]
    fn a_failed_interactive_command_line_may_show_a_dialog() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        assert!(error_shows_dialog(&args(&[])));
        assert!(error_shows_dialog(&args(&["--settings", "--frobnicate"])));
        assert!(error_shows_dialog(&args(&["--backgroundx"])));
        assert!(error_shows_dialog(&args(&[
            "--script",
            "--background-file"
        ])));
    }

    #[test]
    fn usage_lists_every_user_facing_option() {
        for flag in [
            "--background",
            "--settings",
            "--restore-windows",
            "--uninstall",
            "--help",
            "--version",
            "--mock",
            "--script",
            "--loop",
        ] {
            assert!(USAGE.contains(flag), "{flag} missing from USAGE");
        }
    }
}
