//! Which Windows shell runs: Windows 10 and 11 differ in a few shortcuts. The build number is read
//! from the registry (`CurrentBuildNumber`), because the version functions report an old version to
//! programs without a compatibility manifest. Also what the shell is set to: its language, and whether
//! it moves things.

use mp_config::Shell;
use windows::core::BOOL;
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Globalization::LCIDToLocaleName;
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use super::registry;

const VERSION_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

/// The shell of this Windows. Windows 11 when the build number cannot be read.
pub fn current() -> Shell {
    let build = registry::read_machine_string(VERSION_KEY, "CurrentBuildNumber");
    match build {
        Ok(Some(text)) => Shell::from_build(&text),
        Ok(None) => Shell::default(),
        Err(e) => {
            log::warn!("the Windows build number cannot be read: {e}");
            Shell::default()
        }
    }
}

/// The tag of the language Windows shows its own windows in.
pub fn ui_language() -> String {
    // LOCALE_NAME_MAX_LENGTH, with the terminating zero.
    let mut name = [0u16; 85];
    // SAFETY: takes nothing.
    let language = unsafe { GetUserDefaultUILanguage() };
    // SAFETY: `name` outlives the call, which gets its length from the slice.
    let len = unsafe { LCIDToLocaleName(u32::from(language), Some(&mut name), 0) };
    let len = usize::try_from(len).unwrap_or(0).saturating_sub(1);
    if len == 0 {
        log::warn!("the language {language:#x} of Windows has no name");
    }
    String::from_utf16_lossy(&name[..len])
}

/// Whether "Animation effects" is off (Settings, Accessibility, Visual effects).
pub fn reduce_motion() -> bool {
    let mut animations = BOOL(1);
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL, and `animations` outlives the call.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut animations).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if let Err(e) = read {
        log::warn!("the animation setting of Windows cannot be read: {e}");
    }
    !animations.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_names_its_language() {
        let tag = ui_language();
        assert!(tag.len() >= 2 && tag.is_ascii(), "{tag:?}");
    }
}
