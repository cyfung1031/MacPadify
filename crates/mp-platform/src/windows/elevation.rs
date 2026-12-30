//! `OpenProcessToken` + `GetTokenInformation(TokenElevation)`;
//! relaunch: `ShellExecuteExW(lpVerb = "runas")`, ERROR_CANCELLED ⇒ `Error::ElevationCancelled`;
//! its end: `WaitForSingleObject` + `GetExitCodeProcess`.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, WaitForSingleObject, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::token::{is_elevated, os_error};
use crate::sid::UserSid;
use crate::{Elevation, Error, HelperExit, Result};

/// Reports whether the agent runs elevated, and starts an elevated copy of it (UIPI limits).
pub struct WindowsElevation;

/// Joins arguments into one command line, quoting the ones that need it (the
/// `CommandLineToArgvW` rules: backslashes are literal unless they precede a quote).
pub fn command_line(args: &[&str]) -> String {
    let mut out = String::new();
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            out.push_str(arg);
            continue;
        }
        out.push('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    out.extend(std::iter::repeat_n('\\', backslashes));
                    out.push(c);
                    backslashes = 0;
                }
            }
        }
        out.extend(std::iter::repeat_n('\\', backslashes * 2));
        out.push('"');
    }
    out
}

/// Waits for `process` to end and returns its exit code.
fn exit_code(process: &OwnedHandle) -> Result<u32> {
    let handle = HANDLE(process.as_raw_handle());
    // SAFETY: `process` keeps the handle open for the duration of the call.
    if unsafe { WaitForSingleObject(handle, INFINITE) } != WAIT_OBJECT_0 {
        return Err(os_error(
            "WaitForSingleObject",
            &windows::core::Error::from_thread(),
        ));
    }
    let mut code = 0u32;
    // SAFETY: as above, and `code` is a valid out pointer.
    unsafe { GetExitCodeProcess(handle, &mut code) }
        .map_err(|e| os_error("GetExitCodeProcess", &e))?;
    Ok(code)
}

/// See `crate::wait_for_process`.
pub fn wait_for_process(pid: u32) -> Result<u32> {
    let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
    // SAFETY: plain call; the handle is owned below.
    let handle =
        unsafe { OpenProcess(access, false, pid) }.map_err(|e| os_error("OpenProcess", &e))?;
    // SAFETY: a handle this process just opened and nobody else closes.
    exit_code(&unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

impl Elevation for WindowsElevation {
    fn is_elevated(&self) -> bool {
        is_elevated()
    }

    fn user_sid(&self) -> Result<UserSid> {
        crate::user_sid()
    }

    fn relaunch_elevated(&self, args: &[&str]) -> Result<HelperExit> {
        let exe = std::env::current_exe().map_err(|e| Error::Os {
            api: "current_exe",
            detail: e.to_string(),
        })?;
        let file = HSTRING::from(exe.as_os_str());
        let params = HSTRING::from(command_line(args));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            // The agent exits soon after; NOASYNC finishes the launch before returning.
            // NOCLOSEPROCESS returns the process handle, to learn how the helper ended.
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: `info` is a SHELLEXECUTEINFOW with cbSize set, and its strings are owned
        // locals that outlive the call.
        match unsafe { ShellExecuteExW(&mut info) } {
            Ok(()) => {
                // Copied out: the struct is packed on 32-bit Windows.
                let process = info.hProcess;
                if process.is_invalid() {
                    return Ok(Box::new(|| Err(Error::Unsupported("watching the helper"))));
                }
                // SAFETY: with NOCLOSEPROCESS a non-null handle here is a process handle this
                // process owns; nothing else closes it.
                let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
                Ok(Box::new(move || exit_code(&process)))
            }
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Err(Error::ElevationCancelled),
            Err(e) => Err(os_error("ShellExecuteExW", &e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exit_code_of_another_process_is_waited_for() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping -n 2 127.0.0.1 >nul & exit 7"])
            .spawn()
            .unwrap();
        assert_eq!(wait_for_process(child.id()).unwrap(), 7);
        child.wait().unwrap();
    }

    #[test]
    fn the_exit_code_of_a_process_is_read_after_it_ended() {
        let child = std::process::Command::new("cmd.exe")
            .args(["/C", "exit 3"])
            .spawn()
            .unwrap();
        assert_eq!(exit_code(&OwnedHandle::from(child)).unwrap(), 3);
    }

    #[test]
    fn arguments_are_quoted_only_when_needed() {
        assert_eq!(
            command_line(&["--apply-elevation=on"]),
            "--apply-elevation=on"
        );
        assert_eq!(command_line(&["a b", "c"]), "\"a b\" c");
        assert_eq!(command_line(&[""]), "\"\"");
        assert_eq!(command_line(&["say \"hi\""]), "\"say \\\"hi\\\"\"");
        assert_eq!(
            command_line(&["C:\\dir with space\\"]),
            "\"C:\\dir with space\\\\\""
        );
        assert_eq!(command_line(&["C:\\plain\\path"]), "C:\\plain\\path");
    }
}
