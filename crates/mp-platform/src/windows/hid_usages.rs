//! HID usages for Windows Precision Touchpad input reports.
//! <https://learn.microsoft.com/windows-hardware/design/component-guidelines/windows-precision-touchpad-required-hid-top-level-collections>

pub const PAGE_GENERIC_DESKTOP: u16 = 0x01;
pub const PAGE_DIGITIZER: u16 = 0x0D;
pub const PAGE_BUTTON: u16 = 0x09;

/// Top-level collection we register for (usage page 0x0D).
pub const USAGE_TOUCHPAD: u16 = 0x05;

pub const USAGE_X: u16 = 0x30; // generic desktop
pub const USAGE_Y: u16 = 0x31; // generic desktop
pub const USAGE_TIP_SWITCH: u16 = 0x42;
pub const USAGE_CONFIDENCE: u16 = 0x47;
pub const USAGE_WIDTH: u16 = 0x48;
pub const USAGE_HEIGHT: u16 = 0x49;
pub const USAGE_CONTACT_ID: u16 = 0x51;
pub const USAGE_CONTACT_COUNT: u16 = 0x54;
pub const USAGE_SCAN_TIME: u16 = 0x56;
pub const USAGE_BUTTON_1: u16 = 0x01; // button page

/// `RAWINPUTDEVICE.dwFlags` = RIDEV_INPUTSINK | RIDEV_DEVNOTIFY.
pub const RIDEV_FLAGS: u32 = 0x0000_0100 | 0x0000_2000;

/// `dwExtraInfo` tag on every event we inject, so our own hook ignores it (ASCII "MPfy").
pub const MACPADIFY_SIGNATURE: usize = 0x4D50_6679;
