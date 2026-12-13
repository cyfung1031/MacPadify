//! HID usages for Windows Precision Touchpad input reports.
//! <https://learn.microsoft.com/windows-hardware/design/component-guidelines/windows-precision-touchpad-required-hid-top-level-collections>

/// HID usage page: Generic Desktop (X and Y axes).
pub const PAGE_GENERIC_DESKTOP: u16 = 0x01;
/// HID usage page: Digitizer (contacts, tip switch, scan time).
pub const PAGE_DIGITIZER: u16 = 0x0D;
/// HID usage page: Button (the physical click).
pub const PAGE_BUTTON: u16 = 0x09;

/// Top-level collection we register for (usage page 0x0D).
pub const USAGE_TOUCHPAD: u16 = 0x05;

/// Generic Desktop usage: contact X position.
pub const USAGE_X: u16 = 0x30; // generic desktop
/// Generic Desktop usage: contact Y position.
pub const USAGE_Y: u16 = 0x31; // generic desktop
/// Digitizer usage: the contact is touching the surface.
pub const USAGE_TIP_SWITCH: u16 = 0x42;
/// Digitizer usage: the device believes the contact is a finger, not a palm.
pub const USAGE_CONFIDENCE: u16 = 0x47;
/// Digitizer usage: contact width.
pub const USAGE_WIDTH: u16 = 0x48;
/// Digitizer usage: contact height.
pub const USAGE_HEIGHT: u16 = 0x49;
/// Digitizer usage: per-contact identifier, stable while the contact is down.
pub const USAGE_CONTACT_ID: u16 = 0x51;
/// Digitizer usage: number of valid contacts in this report.
pub const USAGE_CONTACT_COUNT: u16 = 0x54;
/// Digitizer usage: relative scan time, in 100 µs units.
pub const USAGE_SCAN_TIME: u16 = 0x56;
/// Button usage: the primary (pad) button.
pub const USAGE_BUTTON_1: u16 = 0x01; // button page

/// `RAWINPUTDEVICE.dwFlags` = RIDEV_INPUTSINK | RIDEV_DEVNOTIFY.
pub const RIDEV_FLAGS: u32 = 0x0000_0100 | 0x0000_2000;

/// `dwExtraInfo` tag on every event we inject, so our own hook ignores it (ASCII "MPfy").
pub const MACPADIFY_SIGNATURE: usize = 0x4D50_6679;
