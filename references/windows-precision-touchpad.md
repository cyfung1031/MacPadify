# Windows Precision Touchpad input

What a Precision Touchpad (PTP) sends, and how a user-mode app reads it through Raw Input.
MacPadify reads the touchpad *in parallel* with Windows: Raw Input is not exclusive, so
Windows keeps running its own pointer, scroll and gesture handling on the same contacts
(see [windows-touchpad-settings.md](windows-touchpad-settings.md) for switching those off).

Sources (checked 2026-12-06):
- PTP device overview: https://learn.microsoft.com/en-us/windows-hardware/design/component-guidelines/touchpad-devices
- Required top-level collections: https://learn.microsoft.com/en-us/windows-hardware/design/component-guidelines/touchpad-required-hid-top-level-collections
- PTP collection (usages, scan time, confidence): https://learn.microsoft.com/en-us/windows-hardware/design/component-guidelines/touchpad-windows-precision-touchpad-collection
- Configuration collection (input mode): https://learn.microsoft.com/en-us/windows-hardware/design/component-guidelines/touchpad-configuration-collection
- Sample report descriptors: https://learn.microsoft.com/en-us/windows-hardware/design/component-guidelines/touchpad-sample-report-descriptors
- Raw Input: https://learn.microsoft.com/en-us/windows/win32/inputdev/raw-input
- `RegisterRawInputDevices`: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registerrawinputdevices
- `RAWINPUTDEVICE` flags: https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-rawinputdevice
- `GetRawInputDeviceInfoW`: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getrawinputdeviceinfow
- `HidP_GetUsageValue`: https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/hidpi/nf-hidpi-hidp_getusagevalue
- Community reference implementation (C#, read for understanding only): https://github.com/emoacht/RawInput.Touchpad

## 1. Device shape

A PTP exposes several HID top-level collections. The ones that matter to us:

| Collection | Usage page / usage | Purpose |
|---|---|---|
| Precision Touchpad | `0x0D` / `0x05` (Digitizer / Touch Pad) | Finger contacts and the physical button. **This is what we register for.** |
| Configuration | `0x0D` / `0x0E` (Device Configuration) | Host-only feature reports: input mode, surface/button switch. |
| Mouse | `0x01` / `0x02` | Legacy mouse reports, used until the host selects PTP mode. |

Input mode (`0x0D`/`0x52`, feature report on the configuration collection): `0` = report as a
mouse, `3` = report as a Precision Touchpad. Windows sets mode 3 itself; a device reports
through only one collection at a time and is not required to remember the mode across power
cycles. Consequence for us: **never** write the input-mode feature report; if Windows'
touchpad driver is disabled the device may fall back to mouse mode and we will see no PTP
reports at all (surface that as "touchpad not available", not as a crash).

A PTP supports at least 3 and at most 5 concurrent contacts. The maximum is advertised by
Contact Count Maximum (`0x0D`/`0x55`) in a feature report. If a frame claims more contacts than
the maximum, Windows discards the whole frame.

## 2. Usages in an input report

Per-contact values live inside a logical collection per finger (the HID "link collection");
per-frame values live at the report level (link collection 0 in practice).

| Usage | Page / ID | Level | Meaning |
|---|---|---|---|
| Contact ID | `0x0D`/`0x51` | contact | Stable for the lifetime of one touch; may be reused after that touch ends. No numeric range is promised. |
| Tip Switch | `0x0D`/`0x42` (button) | contact | 1 while the finger touches. A lift is reported as one last report with tip switch 0 at the last position. |
| Confidence | `0x0D`/`0x47` (button) | contact | 0 = device thinks the contact is accidental (palm; required when width or height > 25 mm). Devices forward such contacts instead of hiding them. Since Windows 11 24H2 a contact may switch between confident and non-confident; Windows treats each confident stretch as its own contact lifetime. |
| X / Y | `0x01`/`0x30`, `0x01`/`0x31` | contact | Logical units; resolution must be ≥ 300 DPI. Convert with logical/physical min/max and the unit exponent (see §4). |
| Width / Height | `0x0D`/`0x48`, `0x0D`/`0x49` | contact | Optional contact size. |
| Pressure | `0x0D`/`0x30` | contact | Optional (pressure pads / haptic pads). |
| Scan Time | `0x0D`/`0x56` | frame | Relative digitizer time in **100 µs units**, 16-bit, **wraps**. Same value for every contact of a frame. First value after inactivity is a base, not an absolute time. |
| Contact Count | `0x0D`/`0x54` | frame | Number of contacts in this frame, counting those with tip switch 0. |
| Button 1 | `0x09`/`0x01` | frame | Physical click (clickpad). |

Implications we rely on:
- Use **Tip Switch** to detect lifts. Falling back to "no report for N ms" (what
  ThreeFingerDragOnWindows did with 40 ms) is only a backup for devices that stop reporting
  without a final tip-switch-0 report. **VERIFY** how common that is on real hardware.
- Use **Scan Time** deltas (with wrap-around) for velocities, not wall-clock arrival time:
  messages can be delivered in bursts when our thread is descheduled.
- Ignore contacts with Confidence 0 for gesture finger counts, but keep tracking them so a palm
  that becomes confident later does not appear as a new finger mid-gesture.

## 3. Hybrid (multi-report) frames

A device may split one frame across several input reports. The first report carries the real
Contact Count and a subset of contacts; the following reports of the same frame carry Contact
Count **0** and the remaining contacts. A frame is complete once the number of contacts
received equals the first report's count. Raw Input may also deliver several reports in one
`WM_INPUT` (`RAWHID.dwCount` > 1, each `dwSizeHid` bytes).

What goes wrong in practice (observed in ThreeFingerDragOnWindows' code paths, see
[threefingerdragonwindows.md](threefingerdragonwindows.md) §3): a new "first" report arriving
while a frame is still incomplete, duplicate contact IDs across the parts, and more contacts
than announced. `mp-core::FrameAssembler` must handle each case explicitly and must never
invent contacts to fill a gap; drop or flush the incomplete frame instead and log it.

## 4. Units

For X and Y, `HidP_GetValueCaps` gives `LogicalMin/Max`, `PhysicalMin/Max`, `Units` and
`UnitExponent`. Physical size = (PhysicalMax − PhysicalMin) × 10^exponent in the unit's base
(centimetres or inches for the usual "length" units). mm per logical unit = physical size in
mm ÷ (LogicalMax − LogicalMin). Every engine threshold in MacPadify is in mm and ms, so this
conversion is done once per device and cached. **VERIFY** on hardware: some devices report a
physical range of 0; then fall back to an assumed 300 DPI and log a warning.

## 5. Raw Input API usage

- Register `{usage page 0x0D, usage 0x05}` with `RIDEV_INPUTSINK` (0x0100: receive input while
  another window is in the foreground; requires a target window) and `RIDEV_DEVNOTIFY`
  (0x2000: receive `WM_INPUT_DEVICE_CHANGE` on arrival/removal). A message-only window works.
- One registration per usage per *process*: registering the same usage again from another
  window in the same process replaces the first. Keep exactly one registration in the agent.
- `WM_INPUT` = `0x00FF`, `WM_INPUT_DEVICE_CHANGE` = `0x00FE`. Read data with
  `GetRawInputData(…, RID_INPUT, …)` into a reused buffer.
- Device information with `GetRawInputDeviceInfoW`: `RIDI_DEVICENAME` (stable path, used as the
  per-device settings key), `RIDI_DEVICEINFO` (vendor/product IDs, usage page/usage),
  `RIDI_PREPARSEDDATA` (input to every `HidP_*` call). Fetch these once per device and on
  device change, never per report — ThreeFingerDragOnWindows fetched preparsed data and value
  caps on every report, which allocates at the report rate.
- Parse with `HidP_GetUsageValue` (values) and `HidP_GetUsages` (buttons: tip switch,
  confidence, button 1), passing the link collection of each finger.
- Report rate is device-dependent; ThreeFingerDragOnWindows assumes roughly one report every
  10 ms. **VERIFY** on target devices; the engine must not hard-code a rate.
