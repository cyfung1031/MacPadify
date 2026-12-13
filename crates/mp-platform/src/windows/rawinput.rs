//! Raw Input → `RawReport`. WINDOWS_INTEGRATION.md §1. Background: references/windows-precision-touchpad.md.
//!
//! Thread: own message-only window (`CreateWindowExW(HWND_MESSAGE)`), `RegisterRawInputDevices`
//! (page 0x0D / usage 0x05, `hid_usages::RIDEV_FLAGS`), `GetMessageW` loop.
//! - `WM_INPUT` → `GetRawInputData(RID_INPUT)` → per-device `HidLayout` (cached) →
//!   `HidP_GetUsageValue` / `HidP_GetUsages` per link collection → `RawReport`, timestamp from
//!   `QueryPerformanceCounter`.
//! - `WM_INPUT_DEVICE_CHANGE` (GIDC_ARRIVAL/REMOVAL) → `DeviceAdded/DeviceRemoved`.
//! - Initial enumeration: `GetRawInputDeviceList` filtered to HID touchpads.
//! - The thread calls `crate::perf::boost_current_thread()` first. Contacts beyond
//!   `mp_core::MAX_CONTACTS` are dropped (`try_push`), logged once per device.

use crossbeam_channel::Sender;
use mp_core::DeviceInfo;

use crate::{InputEvent, InputHandle, InputSource, Result};

/// Cached per device: preparsed data, value caps, link collections with finger usages,
/// axis conversion (`DeviceInfo.x/y`). Built from `RIDI_PREPARSEDDATA` + `HidP_GetCaps`.
pub struct HidLayout {
    /// Device identity and axis ranges, from the HID value caps.
    pub info: DeviceInfo,
    /// The `RIDI_PREPARSEDDATA` blob passed to the `HidP_*` calls.
    pub preparsed: Vec<u8>,
    /// Link collections that carry per-finger usages.
    pub finger_collections: Vec<u16>,
}

impl HidLayout {
    /// `GetRawInputDeviceInfoW(RIDI_DEVICENAME | RIDI_DEVICEINFO | RIDI_PREPARSEDDATA)`,
    /// `HidP_GetValueCaps` for X/Y logical+physical ranges (units/exponent → mm).
    pub fn query(device_handle: isize) -> Result<HidLayout> {
        let _ = device_handle;
        todo!("[P2] HidLayout::query")
    }
}

/// Touchpad input from Raw Input on a dedicated message-only window thread.
pub struct RawInputSource;

impl Default for RawInputSource {
    fn default() -> Self {
        Self::new()
    }
}

impl RawInputSource {
    /// Creates the source; the input thread starts when the source is started.
    pub fn new() -> Self {
        RawInputSource
    }
}

impl InputSource for RawInputSource {
    fn start(self: Box<Self>, sink: Sender<InputEvent>) -> Result<Box<dyn InputHandle>> {
        let _ = sink;
        todo!("[P2] RawInputSource::start — spawn input thread, register, pump messages")
    }
}
