//! Modal message box for the release executable, which has no console (`MessageBoxW`).
//! Used by `macpadify` for `--help`, `--version` and fatal command-line errors.

use windows::core::HSTRING;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
};

/// Shows `text` in a modal message box titled "MacPadify", with an error or information icon.
/// Blocks until the user closes it.
pub fn message_box(text: &str, error: bool) {
    let icon = if error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    // SAFETY: no owner window, and both strings are owned locals that outlive the call.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from("MacPadify"),
            MB_OK | icon,
        );
    }
}
