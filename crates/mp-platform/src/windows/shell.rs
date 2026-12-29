//! Which Windows shell runs: Windows 10 and 11 differ in a few shortcuts. The build number is read
//! from the registry (`CurrentBuildNumber`), because the version functions report an old version to
//! programs without a compatibility manifest.

use mp_config::Shell;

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
