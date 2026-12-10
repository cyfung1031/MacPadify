//! Telling the user something a console would normally show.
//!
//! The release `macpadify.exe` is a Windows GUI executable (`windows_subsystem`), so it has no
//! console: text written to stdout or stderr is lost. There, output goes to a message box, and
//! errors also go to the CLI error log. Other builds print to the console as usual.

use std::path::PathBuf;

use crate::logging;

/// Shows `text` to the user: `--help` and `--version` output.
#[cfg(not(all(windows, not(debug_assertions))))]
pub fn info(text: &str) {
    println!("{text}");
}

#[cfg(all(windows, not(debug_assertions)))]
pub fn info(text: &str) {
    message_box(text, false);
}

/// Reports a failure that stops the process. It is appended to `<logs_dir>/cli-errors.log` when
/// there is a logs folder. Then it is shown to the user: on the console, or, in the Windows release
/// build, in a message box if `dialog` is set (see `cli::should_show_dialog`). The caller exits with
/// a non-zero code afterwards.
#[cfg(not(all(windows, not(debug_assertions))))]
pub fn fatal(logs_dir: Option<PathBuf>, text: &str, _dialog: bool) {
    logging::record_error(logs_dir, text);
    eprintln!("{text}");
}

#[cfg(all(windows, not(debug_assertions)))]
pub fn fatal(logs_dir: Option<PathBuf>, text: &str, dialog: bool) {
    logging::record_error(logs_dir, text);
    if dialog {
        message_box(text, true);
    }
}

#[cfg(all(windows, not(debug_assertions)))]
fn message_box(text: &str, error: bool) {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
    };

    let icon = if error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    // SAFETY: no owner window, and both strings outlive the call.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from("MacPadify"),
            MB_OK | icon,
        );
    }
}
