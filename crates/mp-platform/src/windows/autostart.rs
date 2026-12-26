//! Launch at login. WINDOWS_INTEGRATION.md §6.
//! User: HKCU\Software\Microsoft\Windows\CurrentVersion\Run "MacPadify" =
//! `"<exe>" --background`.
//! Elevated: Task Scheduler task `\MacPadify\Logon` (RunLevel Highest, LogonTrigger for this
//! user, InteractiveToken, no execution limit, runs on battery), managed with `schtasks.exe`
//! and a task XML (creating or deleting it needs elevation). **VERIFY** on hardware; the
//! `ITaskService` COM route of the reference can replace `schtasks` later.
//!
//! Which entries to keep is decided, and verified, by the portable `crate::startup`.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::registry;
use super::token::user_sid;
use crate::startup::{self, StartupEntries, TaskState};
use crate::{Autostart, AutostartMode, Error, Result};

/// The per-user Run key.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The value name under [`RUN_KEY`].
pub const RUN_VALUE: &str = "MacPadify";
/// The elevated logon task.
pub const TASK_NAME: &str = r"\MacPadify\Logon";
/// `CREATE_NO_WINDOW`: no console window flashes when `schtasks` runs.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The Run value for `exe`.
pub fn run_command(exe: &Path) -> String {
    format!("\"{}\" --background", exe.display())
}

/// The executable path at the start of a command line (quoted or not).
pub fn command_exe(command: &str) -> Option<&str> {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        rest.split('"').next()
    } else {
        command.split_whitespace().next()
    }
}

/// Windows paths compare case-insensitively.
fn same_path(a: &str, b: &Path) -> bool {
    a.eq_ignore_ascii_case(&b.to_string_lossy())
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The task definition for `exe`, run at `sid`'s logon with that user's highest rights.
pub fn task_xml(sid: &str, exe: &Path) -> String {
    let sid = escape_xml(sid);
    let exe = escape_xml(&exe.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts MacPadify at sign-in so it can work with administrator apps.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{sid}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>--background</Arguments></Exec></Actions>
</Task>
"#
    )
}

/// The `<Command>` of a task XML, unescaped.
pub fn task_command(xml: &str) -> Option<String> {
    let start = xml.find("<Command>")? + "<Command>".len();
    let end = start + xml[start..].find("</Command>")?;
    let raw = xml[start..end].trim().trim_matches('"');
    Some(
        raw.replace("&quot;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

/// `schtasks` output: UTF-16LE when it starts with a BOM or has NULs, else UTF-8 (lossy).
fn decode(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xFF, 0xFE])
        || (bytes.len() > 2 && bytes.iter().skip(1).step_by(2).take(64).all(|&b| b == 0));
    if utf16 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        String::from_utf16_lossy(&units)
            .trim_start_matches('\u{feff}')
            .to_owned()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn schtasks(args: &[&str]) -> Result<std::process::Output> {
    Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| Error::Os {
            api: "schtasks",
            detail: e.to_string(),
        })
}

fn schtasks_ok(args: &[&str]) -> Result<()> {
    let out = schtasks(args)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::Os {
            api: "schtasks",
            detail: decode(&out.stderr).trim().to_owned(),
        })
    }
}

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)` and `(ERROR_PATH_NOT_FOUND)`: the exit codes of
/// `schtasks /Query /HRESULT` when the task, or its folder, does not exist.
const NOT_FOUND: [i32; 2] = [0x8007_0002_u32 as i32, 0x8007_0003_u32 as i32];

/// What a finished `schtasks /Query /XML /HRESULT` says about the task. The text of the errors
/// is localized, so only the exit code tells "no such task" from "not allowed to look".
fn task_state(code: Option<i32>, stdout: &str, stderr: &str, exe: &Path) -> TaskState {
    match code {
        Some(0) => match task_command(stdout) {
            Some(command) => TaskState::Present {
                ours: same_path(&command, exe),
            },
            None => TaskState::Unknown("the logon task's definition cannot be read".into()),
        },
        Some(c) if NOT_FOUND.contains(&c) => TaskState::Absent,
        _ => TaskState::Unknown(format!(
            "the logon task cannot be queried: {}",
            stderr.trim()
        )),
    }
}

fn current_exe() -> Result<PathBuf> {
    std::env::current_exe().map_err(|e| Error::Os {
        api: "current_exe",
        detail: e.to_string(),
    })
}

fn create_task(exe: &Path) -> Result<()> {
    let xml = task_xml(user_sid()?, exe);
    let file = std::env::temp_dir().join(format!("macpadify-task-{}.xml", std::process::id()));
    // schtasks reads task XML as UTF-16 with a BOM.
    let bytes: Vec<u8> = std::iter::once(0xFEFFu16)
        .chain(xml.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(&file, bytes).map_err(|e| Error::Os {
        api: "write task XML",
        detail: e.to_string(),
    })?;
    let path = file.to_string_lossy().into_owned();
    let result = schtasks_ok(&["/Create", "/TN", TASK_NAME, "/XML", &path, "/F"]);
    let _ = std::fs::remove_file(&file);
    result
}

/// Starts the logon task now (the elevated agent, without a UAC prompt).
pub fn run_task() -> Result<()> {
    schtasks_ok(&["/Run", "/TN", TASK_NAME])
}

/// Starts the agent after the autostart mode changed: the logon task when `elevated` (falling
/// back to starting this exe directly, which inherits the caller's elevation), else
/// `explorer.exe <exe>`, which starts it unelevated from an elevated caller. Explorer passes no
/// arguments, so that agent starts like a double-click and opens the settings window.
pub fn launch_agent(elevated: bool) -> Result<()> {
    let exe = current_exe()?;
    let spawn = |cmd: &mut Command| {
        cmd.spawn().map(drop).map_err(|e| Error::Os {
            api: "start agent",
            detail: e.to_string(),
        })
    };
    if elevated {
        match run_task() {
            Ok(()) => Ok(()),
            Err(e) => {
                log::warn!("starting the logon task failed ({e}); starting the agent directly");
                spawn(Command::new(&exe).arg("--background"))
            }
        }
    } else {
        spawn(Command::new("explorer.exe").arg(&exe))
    }
}

/// Windows autostart: the per-user `Run` value, or the elevated logon task.
pub struct WindowsAutostart;

impl Default for WindowsAutostart {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsAutostart {
    /// Creates the autostart handle; no system call is made until it is used.
    pub fn new() -> Self {
        WindowsAutostart
    }
}

/// The entries for one executable.
struct Entries {
    exe: PathBuf,
}

impl StartupEntries for Entries {
    fn task(&self) -> TaskState {
        match schtasks(&["/Query", "/TN", TASK_NAME, "/XML", "/HRESULT"]) {
            Ok(out) => task_state(
                out.status.code(),
                &decode(&out.stdout),
                &decode(&out.stderr),
                &self.exe,
            ),
            Err(e) => TaskState::Unknown(e.to_string()),
        }
    }

    fn create_task(&mut self) -> Result<()> {
        create_task(&self.exe)
    }

    fn delete_task(&mut self) -> Result<()> {
        schtasks_ok(&["/Delete", "/TN", TASK_NAME, "/F"])
    }

    fn run_value(&self) -> Result<Option<bool>> {
        Ok(registry::read_string(RUN_KEY, RUN_VALUE)?
            .map(|run| command_exe(&run).is_some_and(|p| same_path(p, &self.exe))))
    }

    fn write_run(&mut self) -> Result<()> {
        registry::write_string(RUN_KEY, RUN_VALUE, &run_command(&self.exe))
    }

    fn delete_run(&mut self) -> Result<()> {
        registry::delete_value(RUN_KEY, RUN_VALUE)
    }
}

impl Autostart for WindowsAutostart {
    fn mode(&self) -> Result<AutostartMode> {
        startup::mode(&Entries {
            exe: current_exe()?,
        })
    }

    fn set_mode(&mut self, mode: AutostartMode) -> Result<()> {
        startup::set_mode(
            &mut Entries {
                exe: current_exe()?,
            },
            mode,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_command_quotes_the_path_and_round_trips() {
        let exe = Path::new(r"C:\Users\A B\MacPadify\macpadify.exe");
        let cmd = run_command(exe);
        assert_eq!(
            cmd,
            r#""C:\Users\A B\MacPadify\macpadify.exe" --background"#
        );
        assert!(same_path(command_exe(&cmd).unwrap(), exe));
        assert_eq!(command_exe(r"C:\x.exe --background"), Some(r"C:\x.exe"));
        assert!(same_path(r"c:\USERS\a b\macpadify\MACPADIFY.EXE", exe));
    }

    #[test]
    fn the_task_xml_names_the_user_and_exe_and_parses_back() {
        let exe = Path::new(r"C:\Tools & More\macpadify.exe");
        let xml = task_xml("S-1-5-21-1", exe);
        assert!(xml.contains("<UserId>S-1-5-21-1</UserId>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("&amp;"));
        assert_eq!(
            task_command(&xml).as_deref(),
            Some(r"C:\Tools & More\macpadify.exe")
        );
    }

    /// MP-09: an error is never read as "no task".
    #[test]
    fn only_the_not_found_codes_mean_there_is_no_task() {
        let exe = Path::new(r"C:\a.exe");
        let xml = task_xml("S-1-5-21-1", exe);
        let ours = TaskState::Present { ours: true };
        assert_eq!(task_state(Some(0), &xml, "", exe), ours);
        let moved = task_state(Some(0), &xml, "", Path::new(r"D:\a.exe"));
        assert_eq!(moved, TaskState::Present { ours: false });
        for code in NOT_FOUND {
            assert_eq!(task_state(Some(code), "", "", exe), TaskState::Absent);
        }
        for (code, out) in [
            (Some(0x8007_0005_u32 as i32), ""),
            (Some(1), ""),
            (None, ""),
            (Some(0), "<Task/>"),
        ] {
            let state = task_state(code, out, "denied", exe);
            assert!(matches!(state, TaskState::Unknown(_)), "{code:?}");
        }
    }

    #[test]
    fn schtasks_output_decodes_from_utf16_or_utf8() {
        let text = "<Command>C:\\a.exe</Command>";
        let utf16: Vec<u8> = std::iter::once(0xFEFFu16)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode(&utf16), text);
        assert_eq!(decode(text.as_bytes()), text);
    }

    #[test]
    fn the_mode_can_be_read_without_changing_anything() {
        WindowsAutostart::new().mode().unwrap();
    }
}
