//! Command line of `macpadify-replay`. Pure; every mistake is reported before a file is opened
//! or created.

use std::path::PathBuf;

use crate::{Mode, Options};

/// Shown for `--help` and after a usage error.
pub const USAGE: &str = "\
usage:
  macpadify-replay info   <file.mprec>
  macpadify-replay run    <file.mprec> [--settings s.toml] [--mode agent|raw] [--dpi n] [--app name.exe]
  macpadify-replay record <file.mprec> [--note text] [--seconds n]";

/// Default and longest recording, in seconds.
const RECORD_DEFAULT_SECONDS: u64 = 20;
const RECORD_MAX_SECONDS: u64 = 300;

/// A parsed command line.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Print the usage.
    Help,
    /// Print the header and statistics of a recording.
    Info(PathBuf),
    /// Replay a recording.
    Run {
        /// The recording.
        file: PathBuf,
        /// A settings file, read like the agent reads it; defaults without one.
        settings: Option<PathBuf>,
        /// How to replay.
        options: Options,
    },
    /// Capture raw reports.
    Record {
        /// The file to create.
        file: PathBuf,
        /// Free text stored in the header.
        note: String,
        /// How long.
        seconds: u64,
    },
}

/// The value of each option in `known`, in that order.
type Values<'a, const N: usize> = [Option<&'a str>; N];

/// One file and the options in `known`, each with a value (`--name value` or `--name=value`) and
/// given at most once.
fn split<'a, const N: usize>(
    args: &'a [String],
    known: [&str; N],
) -> Result<(PathBuf, Values<'a, N>), String> {
    let mut file = None;
    let mut values: Values<'a, N> = [None; N];
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if !arg.starts_with("--") {
            if file.replace(arg).is_some() {
                return Err(format!("unexpected argument `{arg}`"));
            }
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let Some(i) = known.iter().position(|k| *k == name) else {
            return Err(format!("unknown option `{name}`"));
        };
        if values[i].is_some() {
            return Err(format!("{name} was given more than once"));
        }
        // The next option is not taken for the missing value; `--name=--text` still allows one.
        let value = inline.or_else(|| {
            let next = rest.as_slice().first()?;
            if next.starts_with("--") {
                return None;
            }
            rest.next();
            Some(next.as_str())
        });
        values[i] = Some(value.ok_or_else(|| format!("{name} needs a value"))?);
    }
    let file = file.ok_or("missing file")?;
    Ok((PathBuf::from(file), values))
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let (command, rest) = args.split_first().ok_or("missing command")?;
    match command.as_str() {
        "-h" | "--help" => Ok(Command::Help),
        "info" => split(rest, []).map(|(file, [])| Command::Info(file)),
        "run" => {
            let (file, [settings, mode, dpi, app]) =
                split(rest, ["--settings", "--mode", "--dpi", "--app"])?;
            let mut options = Options::default();
            match mode {
                None | Some("agent") => {}
                Some("raw") => options.mode = Mode::Raw,
                Some(v) => return Err(format!("--mode takes agent or raw, not `{v}`")),
            }
            if let Some(v) = dpi {
                options.dpi = v
                    .parse()
                    .ok()
                    .filter(|d: &f32| (48.0..=960.0).contains(d))
                    .ok_or_else(|| format!("--dpi takes 48 to 960, not `{v}`"))?;
            }
            options.app = app.map(str::to_lowercase);
            Ok(Command::Run {
                file,
                settings: settings.map(PathBuf::from),
                options,
            })
        }
        "record" => {
            let (file, [note, seconds]) = split(rest, ["--note", "--seconds"])?;
            let seconds = match seconds {
                None => RECORD_DEFAULT_SECONDS,
                Some(v) => v
                    .parse()
                    .ok()
                    .filter(|n| (1..=RECORD_MAX_SECONDS).contains(n))
                    .ok_or_else(|| {
                        format!("--seconds takes 1 to {RECORD_MAX_SECONDS}, not `{v}`")
                    })?,
            };
            Ok(Command::Record {
                file,
                note: note.unwrap_or_default().to_owned(),
                seconds,
            })
        }
        other => Err(format!("unknown command `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &[&str]) -> Result<Command, String> {
        parse(&line.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn options_are_read_in_any_order_and_either_form() {
        let want = Command::Run {
            file: "f".into(),
            settings: Some("s.toml".into()),
            options: Options {
                mode: Mode::Raw,
                dpi: 144.0,
                app: Some("editor.exe".into()),
            },
        };
        let a = [
            "run",
            "f",
            "--settings",
            "s.toml",
            "--mode",
            "raw",
            "--dpi",
            "144",
            "--app",
            "Editor.exe",
        ];
        let b = [
            "run",
            "--dpi=144",
            "--app=editor.exe",
            "--mode=raw",
            "f",
            "--settings=s.toml",
        ];
        assert_eq!(parsed(&a), Ok(want.clone()));
        assert_eq!(parsed(&b), Ok(want));
        assert_eq!(
            parsed(&["record", "f"]),
            Ok(Command::Record {
                file: "f".into(),
                note: String::new(),
                seconds: 20
            }),
            "the default only without the flag"
        );
    }

    /// MP-29: nothing falls back to a default because it was mistyped.
    #[test]
    fn mistakes_are_errors() {
        for (line, says) in [
            (&["run", "f", "--settings"][..], "needs a value"),
            (
                &["run", "f", "--settings", "--mode", "raw"],
                "needs a value",
            ),
            (&["record", "f", "--seconds"], "needs a value"),
            (
                &["record", "f", "--seconds", "5", "--seconds=6"],
                "more than once",
            ),
            (&["record", "f", "--seconds", "0"], "1 to 300"),
            (&["record", "f", "--seconds", "301"], "1 to 300"),
            (&["record", "f", "--seconds", "x"], "1 to 300"),
            (&["run", "f", "--setings", "s"], "unknown option"),
            (&["info", "f", "--note", "x"], "unknown option"),
            (&["info", "f", "g"], "unexpected argument"),
            (&["run", "f", "--mode", "live"], "agent or raw"),
            (&["run", "f", "--dpi", "NaN"], "48 to 960"),
            (&["info"], "missing file"),
            (&["replay", "f"], "unknown command"),
            (&[], "missing command"),
        ] {
            let err = parsed(line).expect_err(&line.join(" "));
            assert!(err.contains(says), "{line:?}: {err}");
        }
    }
}
