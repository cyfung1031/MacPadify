//! Windows implementation. The only place with `unsafe` and the `windows` crate.
//! Each file names its Win32 APIs; spec: docs/WINDOWS_INTEGRATION.md.

pub mod app_windows;
pub mod autostart;
pub mod desktop_swipe;
pub mod dialog;
pub mod displays;
pub mod elevation;
pub mod foreground;
pub mod hid_usages;
pub mod hook;
pub mod hotkeys;
pub mod instance;
pub mod keys;
pub mod lookup;
pub mod lookup_popup;
pub mod panel;
pub mod perf;
pub mod pipe;
pub mod rawinput;
pub mod registry;
pub mod sendinput;
pub mod shell;
pub mod shell_settings;
pub mod system_touchpad;
pub mod token;
mod touch_device;
pub mod tray;
pub mod window_thread;

use crate::Platform;

/// Builds the Windows [`Platform`]: Raw Input, `SendInput` and the other Windows services.
pub fn platform() -> Platform {
    Platform {
        input: Box::new(rawinput::RawInputSource::new()),
        output: Box::new(sendinput::sink()),
        suppressor: Box::new(hook::MouseHook::new()),
        system_touchpad: Box::new(system_touchpad::WindowsSystemTouchpad::new()),
        autostart: Box::new(autostart::WindowsAutostart::new()),
        elevation: Box::new(elevation::WindowsElevation),
        foreground: Box::new(foreground::WindowsForeground::new()),
        displays: Box::new(displays::WindowsDisplays),
        keys: Box::new(keys::WindowsKeyWatch::new()),
        hotkeys: Box::new(hotkeys::WindowsHotkeys::new()),
        instance: Box::new(instance::NamedMutexInstance::new()),
        tray_factory: Box::new(|tx| {
            Ok(Box::new(tray::NotifyIconTray::new(tx)?) as Box<dyn crate::Tray>)
        }),
    }
}
