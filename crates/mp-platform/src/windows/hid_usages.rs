//! HID usages for Windows Precision Touchpad input reports.
//! <https://learn.microsoft.com/windows-hardware/design/component-guidelines/windows-precision-touchpad-required-hid-top-level-collections>
//! The per-contact and per-frame usages live in the portable [`crate::hid`] module, which
//! builds the report layout; they are re-exported here for the Windows code.

pub use crate::hid::{
    PAGE_BUTTON, PAGE_DIGITIZER, PAGE_GENERIC_DESKTOP, USAGE_BUTTON_1, USAGE_CONFIDENCE,
    USAGE_CONTACT_COUNT, USAGE_CONTACT_ID, USAGE_HEIGHT, USAGE_SCAN_TIME, USAGE_TIP_PRESSURE,
    USAGE_TIP_SWITCH, USAGE_WIDTH, USAGE_X, USAGE_Y,
};

/// Top-level collection we register for (usage page 0x0D).
pub const USAGE_TOUCHPAD: u16 = 0x05;

/// `RAWINPUTDEVICE.dwFlags` = RIDEV_INPUTSINK | RIDEV_DEVNOTIFY.
pub const RIDEV_FLAGS: u32 = 0x0000_0100 | 0x0000_2000;

/// `dwExtraInfo` tag on every event we inject, so our own hook ignores it (ASCII "MPfy").
pub const MACPADIFY_SIGNATURE: usize = 0x4D50_6679;
