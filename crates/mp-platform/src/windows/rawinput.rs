//! Raw Input → `RawReport`. WINDOWS_INTEGRATION.md §1. Background: references/windows-precision-touchpad.md.
//!
//! Thread: own message-only window ([`window_thread`](super::window_thread)),
//! `RegisterRawInputDevices` (page 0x0D / usage 0x05, `hid_usages::RIDEV_FLAGS`), `GetMessageW` loop.
//! - `WM_INPUT` → `GetRawInputData(RID_INPUT)` into a reused buffer → the device's cached
//!   [`Layout`] → `HidP_GetUsageValue` / `HidP_GetUsages` per link collection → `RawReport`,
//!   timestamped with [`crate::now`]. A `WM_INPUT` may carry several reports (`dwCount`).
//! - `WM_INPUT_DEVICE_CHANGE` (GIDC_ARRIVAL/REMOVAL) → `DeviceAdded/DeviceRemoved`.
//! - Initial enumeration: `GetRawInputDeviceList` filtered to HID touchpads. A device first
//!   seen in a `WM_INPUT` is queried then.
//! - Per device, once: `GetRawInputDeviceInfoW` (`RIDI_DEVICEINFO`, `RIDI_DEVICENAME`,
//!   `RIDI_PREPARSEDDATA`), `HidP_GetCaps` / `HidP_GetValueCaps` / `HidP_GetButtonCaps`
//!   (turned into a [`Layout`] by the portable [`crate::hid`]) and `HidD_GetProductString`.
//! - The thread calls `crate::perf::boost_current_thread()` first. Finger collections beyond
//!   `mp_core::MAX_CONTACTS` are ignored, logged once per device.
//! - X/Y are read as unsigned values: precision touchpads use non-negative logical ranges.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};

use crossbeam_channel::Sender;
use mp_core::{DeviceId, DeviceInfo, DeviceKey, RawContact, RawContacts, RawReport};
use windows::core::HSTRING;
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_GetProductString, HidP_GetButtonCaps, HidP_GetCaps, HidP_GetUsageValue, HidP_GetUsages,
    HidP_GetValueCaps, HidP_Input, HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS,
    HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices,
    HRAWINPUT, RAWHID, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTDEVICE_FLAGS,
    RAWINPUTHEADER, RIDEV_REMOVE, RIDI_DEVICEINFO, RIDI_DEVICENAME, RIDI_PREPARSEDDATA,
    RID_DEVICE_INFO, RID_INPUT, RIM_TYPEHID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GIDC_ARRIVAL, GIDC_REMOVAL, WM_INPUT, WM_INPUT_DEVICE_CHANGE,
};

use super::hid_usages::{
    PAGE_BUTTON, PAGE_DIGITIZER, PAGE_GENERIC_DESKTOP, RIDEV_FLAGS, USAGE_BUTTON_1,
    USAGE_CONFIDENCE, USAGE_CONTACT_COUNT, USAGE_CONTACT_ID, USAGE_HEIGHT, USAGE_SCAN_TIME,
    USAGE_TIP_PRESSURE, USAGE_TIP_SWITCH, USAGE_TOUCHPAD, USAGE_WIDTH, USAGE_X, USAGE_Y,
};
use super::token::os_error;
use super::window_thread::{create_window, pump, quit_on_destroy, WindowThread};
use crate::hid::{layout, ButtonCap, Layout, SlotCounter, ValueCap};
use crate::probe::{DeviceTable, Probe, Seen};
use crate::{InputEvent, InputHandle, InputSource, Result};

/// `GetRawInputData` / `GetRawInputDeviceInfoW` / `GetRawInputDeviceList` error value.
const FAILED: u32 = u32::MAX;
/// Room for the buttons pressed in one link collection (tip switch, confidence, button 1, …).
const MAX_USAGES: usize = 16;

/// Cached per device: the layout to read its reports with, and its preparsed data.
pub struct HidLayout {
    /// Device identity and axis ranges, from the HID value caps.
    pub info: DeviceInfo,
    /// Where each value lives in a report.
    pub layout: Layout,
    /// The `RIDI_PREPARSEDDATA` blob passed to the `HidP_*` calls (u64 for alignment).
    preparsed: Vec<u64>,
    /// Contacts still due in the current hybrid frame.
    slots: SlotCounter,
}

impl HidLayout {
    fn preparsed(&self) -> PHIDP_PREPARSED_DATA {
        PHIDP_PREPARSED_DATA(self.preparsed.as_ptr() as isize)
    }

    /// Queries a Raw Input device: a precision touchpad in PTP mode, certainly something else,
    /// or a query that failed (the device may be starting up or going away).
    pub fn query(device_handle: isize) -> Probe<HidLayout> {
        let handle = HANDLE(device_handle as *mut c_void);
        let (vendor_id, product_id) = match touchpad_ids(handle) {
            Probe::Touchpad(ids) => ids,
            Probe::NotATouchpad => return Probe::NotATouchpad,
            Probe::Failed(why) => return Probe::Failed(why),
        };
        // The path is part of the settings key, so a pad is not announced without it.
        let Some(path) = device_name(handle) else {
            return Probe::Failed("the device name could not be read");
        };
        let Some(preparsed) = preparsed_data(handle) else {
            return Probe::Failed("the HID preparsed data could not be read");
        };
        let pp = PHIDP_PREPARSED_DATA(preparsed.as_ptr() as isize);
        let Some((values, buttons)) = capabilities(pp) else {
            return Probe::Failed("the HID capabilities could not be read");
        };
        let Some(layout) = layout(&values, &buttons) else {
            return Probe::NotATouchpad;
        };
        if layout.dropped_fingers > 0 {
            log::warn!(
                "touchpad {vendor_id:04x}:{product_id:04x}: ignoring {} finger collections beyond {}",
                layout.dropped_fingers,
                mp_core::MAX_CONTACTS
            );
        }
        if layout.size_is_guess {
            log::warn!(
                "touchpad {vendor_id:04x}:{product_id:04x} reports no physical size; assuming {} × {} mm",
                layout.x.extent_mm,
                layout.y.extent_mm
            );
        }
        let display_name = product_string(&path)
            .unwrap_or_else(|| format!("Touchpad {vendor_id:04X}:{product_id:04X}"));
        let info = DeviceInfo {
            id: DeviceId(device_handle as u64),
            key: DeviceKey::new(vendor_id, product_id, &path),
            display_name,
            vendor_id,
            product_id,
            x: layout.x,
            y: layout.y,
            size_is_guess: layout.size_is_guess,
            max_contacts: layout.max_contacts,
            reports_tip_switch: layout.reports_tip_switch,
            reports_confidence: layout.reports_confidence,
            reports_contact_size: layout.reports_contact_size,
            reports_pressure: layout.reports_pressure,
            has_button: layout.button_link.is_some(),
        };
        Probe::Touchpad(HidLayout {
            info,
            layout,
            preparsed,
            slots: SlotCounter::default(),
        })
    }

    /// Parses one HID input report.
    fn parse(&mut self, report: &mut [u8], usages: &mut [u16; MAX_USAGES]) -> RawReport {
        let pp = self.preparsed();
        let l = &self.layout;
        let scan_time = l
            .scan_time_link
            .and_then(|link| usage_value(pp, report, PAGE_DIGITIZER, link, USAGE_SCAN_TIME))
            .map(|v| v as u16);
        let contact_count = l
            .contact_count_link
            .and_then(|link| usage_value(pp, report, PAGE_DIGITIZER, link, USAGE_CONTACT_COUNT));
        let button = l.button_link.is_some_and(|link| {
            pressed(pp, report, PAGE_BUTTON, link, usages).contains(&USAGE_BUTTON_1)
        });
        let n = self.slots.take(contact_count, l.fingers.len());
        let mut contacts = RawContacts::new();
        for slot in &l.fingers[..n] {
            let value = |usage_page, usage| usage_value(pp, report, usage_page, slot.link, usage);
            let (Some(id), Some(x), Some(y)) = (
                value(PAGE_DIGITIZER, USAGE_CONTACT_ID),
                value(PAGE_GENERIC_DESKTOP, USAGE_X),
                value(PAGE_GENERIC_DESKTOP, USAGE_Y),
            ) else {
                continue;
            };
            let (width, height) = if slot.has_size {
                (
                    value(PAGE_DIGITIZER, USAGE_WIDTH).map(|v| v as i32),
                    value(PAGE_DIGITIZER, USAGE_HEIGHT).map(|v| v as i32),
                )
            } else {
                (None, None)
            };
            let pressure = slot
                .pressure
                .and_then(|_| value(PAGE_DIGITIZER, USAGE_TIP_PRESSURE))
                .and_then(|v| slot.pressure_permille(v as i32));
            let down = pressed(pp, report, PAGE_DIGITIZER, slot.link, usages);
            let contact = RawContact {
                id,
                x: x as i32,
                y: y as i32,
                // A pad without the usage reports only touching contacts.
                tip: !l.reports_tip_switch || down.contains(&USAGE_TIP_SWITCH),
                confidence: !l.reports_confidence || down.contains(&USAGE_CONFIDENCE),
                width,
                height,
                pressure,
            };
            // Cannot overflow: `fingers` holds at most MAX_CONTACTS slots.
            let _ = contacts.try_push(contact);
        }
        RawReport {
            device: self.info.id,
            t: crate::now(),
            scan_time,
            contact_count,
            contacts,
            button,
        }
    }
}

/// `HidP_GetUsageValue`, or `None` when the report does not carry the usage.
fn usage_value(
    pp: PHIDP_PREPARSED_DATA,
    report: &[u8],
    page: u16,
    link: u16,
    usage: u16,
) -> Option<u32> {
    let mut value = 0u32;
    // SAFETY: valid preparsed data for this device and a report of its input length.
    let status =
        unsafe { HidP_GetUsageValue(HidP_Input, page, Some(link), usage, &mut value, pp, report) };
    (status == HIDP_STATUS_SUCCESS).then_some(value)
}

/// The buttons on `page` that are pressed in link collection `link`, in `usages`' storage.
fn pressed<'a>(
    pp: PHIDP_PREPARSED_DATA,
    report: &mut [u8],
    page: u16,
    link: u16,
    usages: &'a mut [u16; MAX_USAGES],
) -> &'a [u16] {
    let mut len = MAX_USAGES as u32;
    // SAFETY: `usages` holds `len` entries; valid preparsed data and report as above. The
    // function does not modify the report despite taking it mutably.
    let status = unsafe {
        HidP_GetUsages(
            HidP_Input,
            page,
            Some(link),
            usages.as_mut_ptr(),
            &mut len,
            pp,
            report,
        )
    };
    if status == HIDP_STATUS_SUCCESS {
        &usages[..(len as usize).min(MAX_USAGES)]
    } else {
        &[]
    }
}

/// Vendor and product id when the device is a precision touchpad collection.
fn touchpad_ids(handle: HANDLE) -> Probe<(u16, u16)> {
    let mut info = RID_DEVICE_INFO {
        cbSize: size_of::<RID_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let mut size = size_of::<RID_DEVICE_INFO>() as u32;
    // SAFETY: `info` is a RID_DEVICE_INFO with cbSize set, and `size` matches it.
    let got = unsafe {
        GetRawInputDeviceInfoW(
            Some(handle),
            RIDI_DEVICEINFO,
            Some((&mut info as *mut RID_DEVICE_INFO).cast()),
            &mut size,
        )
    };
    if got == FAILED {
        return Probe::Failed("the device information could not be read");
    }
    if info.dwType != RIM_TYPEHID {
        return Probe::NotATouchpad;
    }
    // SAFETY: dwType is RIM_TYPEHID, so the `hid` member is the one written.
    let hid = unsafe { info.Anonymous.hid };
    if hid.usUsagePage == PAGE_DIGITIZER && hid.usUsage == USAGE_TOUCHPAD {
        Probe::Touchpad((hid.dwVendorId as u16, hid.dwProductId as u16))
    } else {
        Probe::NotATouchpad
    }
}

/// The device interface path (`\\?\HID#…`), the stable part of the settings key.
fn device_name(handle: HANDLE) -> Option<String> {
    let mut chars = 0u32;
    // SAFETY: a size query (no buffer); `chars` receives the length in characters.
    unsafe { GetRawInputDeviceInfoW(Some(handle), RIDI_DEVICENAME, None, &mut chars) };
    let mut buf = vec![0u16; chars as usize + 1];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 units.
    let got = unsafe {
        GetRawInputDeviceInfoW(
            Some(handle),
            RIDI_DEVICENAME,
            Some(buf.as_mut_ptr().cast()),
            &mut len,
        )
    };
    if got == FAILED {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// The preparsed data every `HidP_*` call needs, in an 8-byte aligned buffer.
fn preparsed_data(handle: HANDLE) -> Option<Vec<u64>> {
    let mut bytes = 0u32;
    // SAFETY: a size query (no buffer); `bytes` receives the size.
    unsafe { GetRawInputDeviceInfoW(Some(handle), RIDI_PREPARSEDDATA, None, &mut bytes) };
    if bytes == 0 {
        return None;
    }
    let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
    let mut len = (buf.len() * 8) as u32;
    // SAFETY: `buf` holds `len` bytes.
    let got = unsafe {
        GetRawInputDeviceInfoW(
            Some(handle),
            RIDI_PREPARSEDDATA,
            Some(buf.as_mut_ptr().cast()),
            &mut len,
        )
    };
    (got != FAILED).then_some(buf)
}

/// The input value and button capabilities, reduced to the portable structs.
fn capabilities(pp: PHIDP_PREPARSED_DATA) -> Option<(Vec<ValueCap>, Vec<ButtonCap>)> {
    let mut caps = HIDP_CAPS::default();
    // SAFETY: valid preparsed data and an out struct.
    if unsafe { HidP_GetCaps(pp, &mut caps) } != HIDP_STATUS_SUCCESS {
        return None;
    }
    let mut raw_values = vec![HIDP_VALUE_CAPS::default(); caps.NumberInputValueCaps as usize];
    let mut n = raw_values.len() as u16;
    if n > 0 {
        // SAFETY: `raw_values` holds `n` entries.
        let status = unsafe { HidP_GetValueCaps(HidP_Input, raw_values.as_mut_ptr(), &mut n, pp) };
        if status != HIDP_STATUS_SUCCESS {
            return None;
        }
    }
    raw_values.truncate(n as usize);
    let values = raw_values
        .iter()
        .map(|c| {
            // SAFETY: IsRange says which union member Windows wrote.
            let (usage_min, usage_max) = unsafe {
                if c.IsRange != 0 {
                    (c.Anonymous.Range.UsageMin, c.Anonymous.Range.UsageMax)
                } else {
                    (c.Anonymous.NotRange.Usage, c.Anonymous.NotRange.Usage)
                }
            };
            ValueCap {
                page: c.UsagePage,
                usage_min,
                usage_max,
                link: c.LinkCollection,
                logical_min: c.LogicalMin,
                logical_max: c.LogicalMax,
                physical_min: c.PhysicalMin,
                physical_max: c.PhysicalMax,
                units: c.Units,
                units_exp: c.UnitsExp,
            }
        })
        .collect();

    let mut raw_buttons = vec![HIDP_BUTTON_CAPS::default(); caps.NumberInputButtonCaps as usize];
    let mut n = raw_buttons.len() as u16;
    if n > 0 {
        // SAFETY: `raw_buttons` holds `n` entries.
        let status =
            unsafe { HidP_GetButtonCaps(HidP_Input, raw_buttons.as_mut_ptr(), &mut n, pp) };
        if status != HIDP_STATUS_SUCCESS {
            return None;
        }
    }
    raw_buttons.truncate(n as usize);
    let buttons = raw_buttons
        .iter()
        .map(|c| {
            // SAFETY: IsRange says which union member Windows wrote.
            let (usage_min, usage_max) = unsafe {
                if c.IsRange != 0 {
                    (c.Anonymous.Range.UsageMin, c.Anonymous.Range.UsageMax)
                } else {
                    (c.Anonymous.NotRange.Usage, c.Anonymous.NotRange.Usage)
                }
            };
            ButtonCap {
                page: c.UsagePage,
                usage_min,
                usage_max,
                link: c.LinkCollection,
            }
        })
        .collect();
    Some((values, buttons))
}

/// The product name the device reports, for the device picker.
fn product_string(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    // No access rights are needed to query strings, and none are taken from Windows' own
    // touchpad handling.
    // SAFETY: an owned path string; the handle is closed below.
    let file = unsafe {
        CreateFileW(
            &HSTRING::from(path),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok()?;
    let mut buf = [0u16; 127];
    // SAFETY: `buf` holds the byte count passed.
    let ok =
        unsafe { HidD_GetProductString(file, buf.as_mut_ptr().cast(), (buf.len() * 2) as u32) };
    // SAFETY: the handle came from CreateFileW and is closed once.
    let _ = unsafe { CloseHandle(file) };
    if ok == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// State of the input thread.
struct Reader {
    sink: Sender<InputEvent>,
    /// Every Raw Input HID device seen.
    devices: DeviceTable<HidLayout>,
    /// `GetRawInputData` buffer, reused (u64 for RAWINPUT alignment).
    buf: Vec<u64>,
    usages: [u16; MAX_USAGES],
    /// The last `DeviceUnavailable` sent.
    unavailable: bool,
}

impl Reader {
    /// Sends `event`; `false` once the engine side is gone.
    fn send(&self, event: InputEvent) -> bool {
        self.sink.send(event).is_ok()
    }

    /// Learns about `handle` if it is new or a failed query is due again; `announced` when
    /// Windows just reported its arrival. `false` once the engine side is gone.
    fn add_device(&mut self, handle: isize, announced: bool) -> bool {
        self.look_at(handle, announced) && self.report_unavailable()
    }

    /// Tells the engine when "a possible touchpad cannot be read" starts or stops being true.
    fn report_unavailable(&mut self) -> bool {
        let now = self.devices.any_unreadable();
        if now == self.unavailable {
            return true;
        }
        self.unavailable = now;
        self.send(InputEvent::DeviceUnavailable(now))
    }

    fn look_at(&mut self, handle: isize, announced: bool) -> bool {
        let query = || HidLayout::query(handle);
        match self.devices.see(handle, crate::now(), announced, query) {
            Seen::Known => true,
            Seen::Added => {
                let Some(info) = self.devices.get_mut(handle).map(|d| d.info.clone()) else {
                    return true;
                };
                log::info!("touchpad added: {} ({})", info.display_name, info.key.0);
                self.send(InputEvent::DeviceAdded(info))
            }
            Seen::Unavailable(why) => {
                log::warn!("a possible touchpad cannot be read yet, trying again: {why}");
                true
            }
        }
    }

    fn remove_device(&mut self, handle: isize) -> bool {
        let gone = self.devices.remove(handle);
        let alive = gone.is_none_or(|d| {
            log::info!("touchpad removed: {}", d.info.display_name);
            self.send(InputEvent::DeviceRemoved(d.info.id))
        });
        alive && self.report_unavailable()
    }

    /// The HID devices present now.
    fn enumerate(&mut self) -> bool {
        let mut count = 0u32;
        let item = size_of::<RAWINPUTDEVICELIST>() as u32;
        // SAFETY: a count query (no buffer).
        if unsafe { GetRawInputDeviceList(None, &mut count, item) } == FAILED {
            return true;
        }
        let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
        // SAFETY: `list` holds `count` entries of the size passed.
        let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, item) };
        if got == FAILED {
            return true;
        }
        list.truncate(got as usize);
        list.iter()
            .filter(|d| d.dwType == RIM_TYPEHID)
            .all(|d| self.add_device(d.hDevice.0 as isize, true))
    }

    /// One `WM_INPUT`; `false` once the engine side is gone.
    fn on_input(&mut self, input: HRAWINPUT) -> bool {
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let mut size = 0u32;
        // SAFETY: a size query (no buffer).
        if unsafe { GetRawInputData(input, RID_INPUT, None, &mut size, header) } == FAILED {
            return true;
        }
        let words = (size as usize).div_ceil(8);
        if self.buf.len() < words {
            self.buf.resize(words, 0);
        }
        // SAFETY: `buf` holds at least `size` bytes.
        let got = unsafe {
            GetRawInputData(
                input,
                RID_INPUT,
                Some(self.buf.as_mut_ptr().cast()),
                &mut size,
                header,
            )
        };
        if got == FAILED || (got as usize) < size_of::<RAWINPUTHEADER>() {
            return true;
        }
        let total = got as usize;
        // SAFETY: the buffer starts with a RAWINPUT header that GetRawInputData wrote.
        let raw = unsafe { &*self.buf.as_ptr().cast::<RAWINPUT>() };
        if raw.header.dwType != RIM_TYPEHID.0 {
            return true;
        }
        let handle = raw.header.hDevice.0 as isize;
        // SAFETY: dwType is RIM_TYPEHID, so `hid` is the member written.
        let (report_len, count) = unsafe { (raw.data.hid.dwSizeHid, raw.data.hid.dwCount) };
        if !self.add_device(handle, false) {
            return false;
        }
        let Some(device) = self.devices.get_mut(handle) else {
            return true;
        };
        let offset = offset_of!(RAWINPUT, data) + offset_of!(RAWHID, bRawData);
        let (report_len, count) = (report_len as usize, count as usize);
        if report_len == 0 || offset + report_len * count > total {
            return true;
        }
        // SAFETY: the bytes up to `total` were written by GetRawInputData and lie inside `buf`.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(self.buf.as_mut_ptr().cast::<u8>(), total) };
        for i in 0..count {
            let start = offset + i * report_len;
            let report = device.parse(&mut bytes[start..start + report_len], &mut self.usages);
            super::hook::note_touchpad_report(report.t);
            if self.sink.send(InputEvent::Report(report)).is_err() {
                return false;
            }
        }
        true
    }
}

fn register(hwnd: HWND, flags: RAWINPUTDEVICE_FLAGS) -> windows::core::Result<()> {
    let device = RAWINPUTDEVICE {
        usUsagePage: PAGE_DIGITIZER,
        usUsage: USAGE_TOUCHPAD,
        dwFlags: flags,
        hwndTarget: hwnd,
    };
    // SAFETY: one initialized RAWINPUTDEVICE and its size.
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }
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

/// Stops the input thread when dropped.
struct RawInputHandle(#[allow(dead_code)] WindowThread);

impl InputHandle for RawInputHandle {}

impl InputSource for RawInputSource {
    fn start(&mut self, sink: Sender<InputEvent>) -> Result<Box<dyn InputHandle>> {
        let thread = WindowThread::spawn("input", move |ready| {
            crate::perf::boost_current_thread();
            let hwnd = match create_window("MacPadify.RawInput", Some(quit_on_destroy), true) {
                Ok(h) => h,
                Err(e) => return ready.fail(e),
            };
            if let Err(e) = register(hwnd, RAWINPUTDEVICE_FLAGS(RIDEV_FLAGS)) {
                // SAFETY: our own window, on its thread.
                let _ = unsafe { DestroyWindow(hwnd) };
                return ready.fail(os_error("RegisterRawInputDevices", &e));
            }
            ready.ok(hwnd);
            let mut reader = Reader {
                sink,
                devices: DeviceTable::default(),
                buf: Vec::with_capacity(64),
                usages: [0; MAX_USAGES],
                unavailable: false,
            };
            if reader.enumerate() {
                pump(|msg| match msg.message {
                    WM_INPUT => reader.on_input(HRAWINPUT(msg.lParam.0 as *mut c_void)),
                    WM_INPUT_DEVICE_CHANGE => match msg.wParam.0 as u32 {
                        GIDC_ARRIVAL => reader.add_device(msg.lParam.0, true),
                        GIDC_REMOVAL => reader.remove_device(msg.lParam.0),
                        _ => true,
                    },
                    _ => true,
                });
            }
            let _ = register(HWND::default(), RIDEV_REMOVE);
            // SAFETY: our own window, on its thread; fails harmlessly if already destroyed.
            let _ = unsafe { DestroyWindow(hwnd) };
        })?;
        Ok(Box::new(RawInputHandle(thread)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_thread_starts_and_stops_without_a_touchpad() {
        let (tx, rx) = crossbeam_channel::bounded(64);
        let handle = RawInputSource::new().start(tx).unwrap();
        drop(handle);
        // Whatever was enumerated (a CI runner has no touchpad) is a device event, never a
        // report, and the channel closes once the thread is gone.
        for event in rx.iter() {
            assert!(!matches!(event, InputEvent::Report(_)));
        }
    }
}
