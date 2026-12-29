//! Launch at login. WINDOWS_INTEGRATION.md §6.
//! User: HKCU\Software\Microsoft\Windows\CurrentVersion\Run "MacPadify" =
//! `"<exe>" --background`.
//! Elevated: Task Scheduler task `\MacPadify\Logon` (RunLevel Highest, LogonTrigger for this
//! user, InteractiveToken, no execution limit, runs on battery), created from a task
//! XML and deleted with `schtasks.exe` (both need elevation), and read through `ITaskService`:
//! `schtasks` prints XML in the console code page, which loses other characters. **VERIFY** on
//! hardware.
//!
//! Which entries to keep is decided, and verified, by the portable `crate::startup`.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::{BSTR, HRESULT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
use windows::Win32::System::Variant::VARIANT;

use super::registry;
use super::token::{account_sid, user_sid};
use crate::startup::{self, same_path, Entry, Foreign, Ownership, StartupEntries};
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

/// The `Run` entry with the value `command`.
fn run_entry(command: &str, exe: &Path) -> Entry {
    let target = command_exe(command).filter(|t| !t.is_empty());
    if target.is_some_and(|t| same_path(t, &exe.to_string_lossy())) {
        return Entry::Current;
    }
    Entry::Other(Foreign {
        exe: target.unwrap_or(command).to_owned(),
        command: command.to_owned(),
        definition: command.to_owned(),
    })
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

/// The text of the first `<tag>` of a task XML.
fn element<'x>(xml: &'x str, tag: &str) -> Option<&'x str> {
    let (_, rest) = xml.split_once(&format!("<{tag}>"))?;
    let (text, _) = rest.split_once(&format!("</{tag}>"))?;
    Some(text.trim())
}

fn unescape_xml(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The `<Command>` of a task XML, unescaped.
pub fn task_command(xml: &str) -> Option<String> {
    Some(unescape_xml(element(xml, "Command")?.trim_matches('"')))
}

/// The logon task with the definition `xml`. `sid` is this user, and `lookup` finds the SID of an
/// account name. Whose task it is counts before what it starts: when this user, or the user the
/// task runs as, cannot be told, the task is unknown.
fn task_entry(
    xml: &str,
    exe: &Path,
    sid: Result<&str>,
    lookup: impl Fn(&str) -> Result<String>,
) -> Entry {
    let unknown = |why: &str| Entry::Unknown(format!("the logon task's {why}"));
    // Windows may give an account as a SID or by name.
    let user_in = |part: &str| {
        let user = unescape_xml(element(element(xml, part)?, "UserId")?);
        Some(if user.starts_with("S-1-") {
            Ok(user)
        } else {
            lookup(&user)
        })
    };
    let Some(command) = task_command(xml) else {
        return unknown("definition cannot be read");
    };
    let me = match sid {
        Ok(sid) => sid,
        Err(e) => return unknown(&format!("owner cannot be compared with this user: {e}")),
    };
    let owner = match user_in("Principals") {
        Some(Ok(owner)) => owner,
        Some(Err(e)) => return unknown(&format!("user cannot be found: {e}")),
        None => return unknown("definition names no user"),
    };
    let arguments = element(xml, "Arguments").map(unescape_xml);
    let foreign = Foreign {
        exe: command.clone(),
        command: match arguments {
            Some(a) if !a.is_empty() => format!("{command} {a}"),
            _ => command,
        },
        definition: xml.to_owned(),
    };
    if !owner.eq_ignore_ascii_case(me) {
        return Entry::OtherUser(foreign);
    }
    if !same_path(&foreign.exe, &exe.to_string_lossy()) {
        return Entry::Other(foreign);
    }
    // MacPadify's own task starts at the sign-in of the user it runs as. One that was changed to
    // start at another time is not the right entry any more.
    match user_in("LogonTrigger") {
        Some(Ok(user)) if user.eq_ignore_ascii_case(me) => Entry::Current,
        Some(Err(e)) => unknown(&format!("trigger cannot be read: {e}")),
        _ => Entry::Other(foreign),
    }
}

/// The Windows `System32` folder. Windows programs are started by full path: a bare name is looked
/// up in this program's own folder first, so a file planted there would run with administrator
/// rights.
fn system_dir() -> PathBuf {
    let mut buf = [0u16; 260];
    // SAFETY: the buffer's length is passed with it.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    match buf.get(..len) {
        Some(dir) if len > 0 => String::from_utf16_lossy(dir).into(),
        _ => r"C:\Windows\System32".into(),
    }
}

fn schtasks_ok(args: &[&str]) -> Result<()> {
    let out = Command::new(system_dir().join("schtasks.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| Error::Os {
            api: "schtasks",
            detail: e.to_string(),
        })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::Os {
            api: "schtasks",
            detail: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)` and `(ERROR_PATH_NOT_FOUND)`: the task, or its
/// folder, does not exist.
const NOT_FOUND: [HRESULT; 2] = [
    HRESULT(0x8007_0002_u32 as i32),
    HRESULT(0x8007_0003_u32 as i32),
];

/// The XML definition of the logon task.
fn query_task() -> windows::core::Result<String> {
    /// Balances a successful `CoInitializeEx` on this thread.
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: made only after CoInitializeEx succeeded on this thread.
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: balanced by `Com`, which is dropped after every interface below. A thread that
    // already uses another apartment model reports an error here, and COM works on it all the same.
    let _com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .is_ok()
        .then_some(Com);
    let local = VARIANT::default();
    // SAFETY: COM is initialized; empty variants mean this computer and the current user.
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        service.Connect(&local, &local, &local, &local)?;
        let task = service
            .GetFolder(&BSTR::from("\\"))?
            .GetTask(&BSTR::from(TASK_NAME))?;
        Ok(String::from_utf16_lossy(&task.Xml()?))
    }
}

/// What the answer of [`query_task`] says about the task. Only the "not found" codes mean that
/// there is none: "not allowed to look" is something else.
fn task_state(answer: windows::core::Result<String>, parse: impl Fn(&str) -> Entry) -> Entry {
    match answer {
        Ok(xml) => parse(&xml),
        Err(e) if NOT_FOUND.contains(&e.code()) => Entry::Absent,
        Err(e) => Entry::Unknown(format!("the logon task cannot be queried: {e}")),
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

/// Starts the logon task now (the elevated agent, without a UAC prompt). Only when it starts `exe`:
/// a task of someone else under this name must not be started with administrator rights.
fn run_task(exe: &Path) -> Result<()> {
    let entries = Entries {
        exe: exe.to_owned(),
    };
    match entries.task() {
        Entry::Current => schtasks_ok(&["/Run", "/TN", TASK_NAME]),
        other => Err(Error::Os {
            api: "logon task",
            detail: format!("not this program's: {other:?}"),
        }),
    }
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
        match run_task(&exe) {
            Ok(()) => Ok(()),
            Err(e) => {
                log::warn!("starting the logon task failed ({e}); starting the agent directly");
                spawn(Command::new(&exe).arg("--background"))
            }
        }
    } else {
        spawn(Command::new(system_dir().with_file_name("explorer.exe")).arg(&exe))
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
    fn task(&self) -> Entry {
        task_state(query_task(), |xml| {
            task_entry(xml, &self.exe, user_sid(), account_sid)
        })
    }

    fn create_task(&mut self) -> Result<()> {
        create_task(&self.exe)
    }

    fn delete_task(&mut self) -> Result<()> {
        schtasks_ok(&["/Delete", "/TN", TASK_NAME, "/F"])
    }

    fn run_value(&self) -> Entry {
        match registry::read_string(RUN_KEY, RUN_VALUE) {
            Ok(Some(run)) => run_entry(&run, &self.exe),
            Ok(None) => Entry::Absent,
            Err(e) => Entry::Unknown(e.to_string()),
        }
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

    fn owns_task(&self, ownership: &Ownership) -> Result<bool> {
        let entries = Entries {
            exe: current_exe()?,
        };
        startup::owns_task(&entries, ownership)
    }

    fn set_mode(&mut self, mode: AutostartMode, ownership: &Ownership) -> Result<()> {
        startup::set_mode(
            &mut Entries {
                exe: current_exe()?,
            },
            mode,
            ownership,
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
        assert_eq!(run_entry(&cmd, exe), Entry::Current);
        assert_eq!(command_exe(r"C:\x.exe --background"), Some(r"C:\x.exe"));
        let other_case = r"c:\USERS\a b\macpadify\MACPADIFY.EXE";
        assert_eq!(run_entry(&format!("\"{other_case}\""), exe), Entry::Current);
        // The same file name elsewhere, or no executable at all, is someone else's.
        for (command, exe_in_it) in [
            (r"D:\macpadify.exe -a", r"D:\macpadify.exe"),
            ("\"\" -x", "\"\" -x"),
        ] {
            let Entry::Other(f) = run_entry(command, exe) else {
                panic!("{command}");
            };
            assert_eq!((f.exe.as_str(), f.command.as_str()), (exe_in_it, command));
        }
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
        let parse = |_: &str| Entry::Current;
        let failed = |code| Err(windows::core::Error::from_hresult(code));
        assert_eq!(task_state(Ok(String::new()), parse), Entry::Current);
        for code in NOT_FOUND {
            assert_eq!(task_state(failed(code), parse), Entry::Absent);
        }
        let denied = task_state(failed(HRESULT(0x8007_0005_u32 as i32)), parse);
        assert!(matches!(denied, Entry::Unknown(_)), "{denied:?}");
    }

    const ME: &str = "S-1-5-21-1";

    /// `task_entry` for the user [`ME`], who is also known as `PC\me`. `PC\you` is someone else.
    fn entry(xml: &str, exe: &str) -> Entry {
        task_entry(xml, Path::new(exe), Ok(ME), |name| match name {
            r"PC\me" => Ok(ME.into()),
            r"PC\you" => Ok("S-1-5-21-2".into()),
            _ => Err(no_sid()),
        })
    }

    fn no_sid() -> Error {
        Error::Os {
            api: "sid",
            detail: "not found".into(),
        }
    }

    #[test]
    fn the_task_belongs_to_the_user_it_runs_as() {
        let exe = r"C:\a.exe";
        let xml = task_xml(ME, Path::new(exe));
        assert_eq!(entry(&xml, exe), Entry::Current);
        assert_eq!(entry(&xml.replace(ME, r"PC\me"), exe), Entry::Current);
        let Entry::Other(moved) = entry(&xml, r"D:\a.exe") else {
            panic!("another executable");
        };
        assert_eq!(moved.exe, exe);
        assert_eq!(moved.command, r"C:\a.exe --background");
        assert_eq!(moved.definition, xml, "any change of the task shows");

        for user in ["S-1-5-21-2", r"PC\you"] {
            let theirs = entry(&xml.replace(ME, user), exe);
            assert!(matches!(theirs, Entry::OtherUser(_)), "{user}");
        }
    }

    /// MP-09: without both users nobody can say whose task it is, whatever it starts.
    #[test]
    fn a_missing_identity_keeps_the_ownership_unknown() {
        let exe = Path::new(r"C:\Tools\macpadify.exe");
        for owner in [ME, "S-1-5-21-2"] {
            let xml = task_xml(owner, exe);
            let got = task_entry(&xml, exe, Err(no_sid()), account_sid);
            assert!(matches!(got, Entry::Unknown(_)), "{owner}");
        }
        let xml = task_xml(ME, exe);
        let exe = r"C:\Tools\macpadify.exe";
        let gone = xml.replace(ME, r"PC\gone");
        let nobody = xml.replace(&format!("<UserId>{ME}</UserId>"), "");
        for xml in [&gone, &nobody, "<Task/>", ""] {
            assert!(matches!(entry(xml, exe), Entry::Unknown(_)), "{xml}");
        }
    }

    /// The task runs as this user and starts this executable, but not at this user's sign-in.
    #[test]
    fn a_task_with_another_trigger_is_not_macpadifys_own() {
        let exe = r"C:\a.exe";
        let xml = task_xml(ME, Path::new(exe));
        let trigger = format!("<UserId>{ME}</UserId></LogonTrigger>");
        for (other, unknown) in [
            ("<UserId>S-1-5-21-2</UserId></LogonTrigger>", false),
            ("</LogonTrigger>", false),
            (r"<UserId>PC\gone</UserId></LogonTrigger>", true),
        ] {
            let got = entry(&xml.replace(&trigger, other), exe);
            assert_eq!(matches!(got, Entry::Unknown(_)), unknown, "{other}");
            assert_eq!(matches!(got, Entry::Other(_)), !unknown, "{other}");
        }
    }

    #[test]
    fn this_users_name_resolves_to_this_users_sid() {
        let name = std::env::var("USERNAME").unwrap();
        assert_eq!(account_sid(&name).unwrap(), user_sid().unwrap());
        assert!(account_sid(r"no such\account").is_err());
    }

    /// The definition is read as UTF-16, so a path outside the console code page survives.
    /// Creating the task needs elevation, which the Windows CI runner has; skipped without it, and
    /// never touches a task that is there already.
    #[test]
    fn a_task_with_a_non_ascii_path_reads_back_as_current() {
        let exe = Path::new(r"C:\Usérs\觸控板\macpadify.exe");
        let entries = Entries {
            exe: exe.to_owned(),
        };
        if !crate::windows::token::is_elevated() || entries.task() != Entry::Absent {
            assert!(std::env::var_os("CI").is_none(), "CI must not skip this");
            eprintln!("skipped: not elevated, or a logon task exists");
            return;
        }
        create_task(exe).unwrap();
        let found = entries.task();
        schtasks_ok(&["/Delete", "/TN", TASK_NAME, "/F"]).unwrap();
        assert_eq!(found, Entry::Current);
        assert_eq!(entries.task(), Entry::Absent);
    }

    #[test]
    fn the_mode_can_be_read_without_changing_anything() {
        WindowsAutostart::new().mode().unwrap();
    }
}
