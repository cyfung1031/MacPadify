//! Portable half of the touchpad reader: turns a device's HID capabilities into the layout
//! the Windows Raw Input thread parses reports with (WINDOWS_INTEGRATION.md §1,
//! references/windows-precision-touchpad.md §2–§4). No system calls, so it is tested on every
//! platform; `windows/rawinput.rs` fills these structs from `HidP_GetValueCaps` /
//! `HidP_GetButtonCaps` and does the per-report calls.

use mp_core::{AxisInfo, MAX_CONTACTS};

/// HID usage page: Generic Desktop (X and Y axes).
pub const PAGE_GENERIC_DESKTOP: u16 = 0x01;
/// HID usage page: Digitizer (contacts, tip switch, scan time).
pub const PAGE_DIGITIZER: u16 = 0x0D;
/// HID usage page: Button (the physical click).
pub const PAGE_BUTTON: u16 = 0x09;
/// Generic Desktop usage: contact X position.
pub const USAGE_X: u16 = 0x30;
/// Generic Desktop usage: contact Y position.
pub const USAGE_Y: u16 = 0x31;
/// Digitizer usage: how hard the contact presses.
pub const USAGE_TIP_PRESSURE: u16 = 0x30;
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
pub const USAGE_BUTTON_1: u16 = 0x01;

/// Pad size assumed when the device reports no usable physical range (`DeviceInfo::size_is_guess`).
pub const GUESS_WIDTH_MM: f32 = 100.0;
/// See [`GUESS_WIDTH_MM`].
pub const GUESS_HEIGHT_MM: f32 = 65.0;
/// Physical extents outside this range are treated as wrong and replaced by the guess.
const PLAUSIBLE_MM: std::ops::RangeInclusive<f32> = 10.0..=400.0;

/// One input value capability (`HIDP_VALUE_CAPS`), reduced to what the layout needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ValueCap {
    /// Usage page.
    pub page: u16,
    /// First usage covered (the only one when the cap is not a range).
    pub usage_min: u16,
    /// Last usage covered.
    pub usage_max: u16,
    /// Link collection the value belongs to (one per finger on a touchpad).
    pub link: u16,
    /// HID logical minimum.
    pub logical_min: i32,
    /// HID logical maximum.
    pub logical_max: i32,
    /// HID physical minimum.
    pub physical_min: i32,
    /// HID physical maximum.
    pub physical_max: i32,
    /// HID unit code (system in the low nibble, length exponent in the next).
    pub units: u32,
    /// HID unit exponent, as the 4-bit descriptor code or already sign-extended.
    pub units_exp: u32,
}

impl ValueCap {
    fn covers(&self, page: u16, usage: u16) -> bool {
        self.page == page && (self.usage_min..=self.usage_max).contains(&usage)
    }
}

/// One input button capability (`HIDP_BUTTON_CAPS`), reduced to what the layout needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ButtonCap {
    /// Usage page.
    pub page: u16,
    /// First usage covered.
    pub usage_min: u16,
    /// Last usage covered.
    pub usage_max: u16,
    /// Link collection the button belongs to.
    pub link: u16,
}

impl ButtonCap {
    fn covers(&self, page: u16, usage: u16) -> bool {
        self.page == page && (self.usage_min..=self.usage_max).contains(&usage)
    }
}

/// One finger's link collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FingerSlot {
    /// Link collection to pass to `HidP_GetUsageValue` / `HidP_GetUsages`.
    pub link: u16,
    /// The slot reports Width and Height.
    pub has_size: bool,
    /// Lowest and highest Tip Pressure, when the slot reports it.
    pub pressure: Option<(i32, i32)>,
}

impl FingerSlot {
    /// A reported Tip Pressure in thousandths of the slot's range. `None` without one.
    pub fn pressure_permille(&self, raw: i32) -> Option<u16> {
        let (lo, hi) = self.pressure?;
        let (raw, lo, hi) = (i64::from(raw), i64::from(lo), i64::from(hi));
        Some(((raw.clamp(lo, hi) - lo) * 1000 / (hi - lo)) as u16)
    }
}

/// How to read a touchpad's reports, built once per device.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// Finger collections in link-collection order, at most `MAX_CONTACTS`.
    pub fingers: Vec<FingerSlot>,
    /// Finger collections beyond `MAX_CONTACTS` that are ignored.
    pub dropped_fingers: usize,
    /// Horizontal axis.
    pub x: AxisInfo,
    /// Vertical axis.
    pub y: AxisInfo,
    /// No usable physical range: the extents are [`GUESS_WIDTH_MM`] × [`GUESS_HEIGHT_MM`].
    pub size_is_guess: bool,
    /// Link collection of Scan Time, when reported.
    pub scan_time_link: Option<u16>,
    /// Link collection of Contact Count, when reported.
    pub contact_count_link: Option<u16>,
    /// Link collection of Button 1, when the pad has a button.
    pub button_link: Option<u16>,
    /// Most contacts per frame.
    pub max_contacts: u8,
    /// Every finger slot has Tip Switch.
    pub reports_tip_switch: bool,
    /// Every finger slot has Confidence.
    pub reports_confidence: bool,
    /// Every finger slot has Width and Height.
    pub reports_contact_size: bool,
    /// Every finger slot has Tip Pressure.
    pub reports_pressure: bool,
}

/// A HID unit exponent as a signed power of ten. Descriptors store it as a 4-bit two's
/// complement code (`0xE` = -2); some stacks hand it over already sign-extended.
pub fn units_exponent(code: u32) -> i32 {
    match code {
        0..=7 => code as i32,
        8..=15 => code as i32 - 16,
        _ => code as i32,
    }
}

/// Physical length of an axis in millimetres, or `None` when the device gives no usable unit
/// or range. Units: system nibble 1 = SI linear (centimetre), 3 = English linear (inch); the
/// length nibble must be 1.
pub fn extent_mm(cap: &ValueCap) -> Option<f32> {
    let system = cap.units & 0xF;
    let length = (cap.units >> 4) & 0xF;
    let base_mm = match (system, length) {
        (1, 1) => 10.0,
        (3, 1) => 25.4,
        _ => return None,
    };
    let range = i64::from(cap.physical_max) - i64::from(cap.physical_min);
    if range <= 0 {
        return None;
    }
    let mm = range as f64 * 10f64.powi(units_exponent(cap.units_exp)) * base_mm;
    let mm = mm as f32;
    PLAUSIBLE_MM.contains(&mm).then_some(mm)
}

fn find_value(values: &[ValueCap], page: u16, usage: u16, link: u16) -> Option<&ValueCap> {
    values
        .iter()
        .find(|v| v.link == link && v.covers(page, usage))
}

fn has_button(buttons: &[ButtonCap], page: u16, usage: u16, link: u16) -> bool {
    buttons
        .iter()
        .any(|b| b.link == link && b.covers(page, usage))
}

/// The layout of a touchpad, or `None` when no collection carries Contact ID, X and Y (not a
/// precision touchpad in PTP mode).
pub fn layout(values: &[ValueCap], buttons: &[ButtonCap]) -> Option<Layout> {
    let mut links: Vec<u16> = values
        .iter()
        .filter(|v| v.covers(PAGE_DIGITIZER, USAGE_CONTACT_ID))
        .map(|v| v.link)
        .filter(|&l| {
            find_value(values, PAGE_GENERIC_DESKTOP, USAGE_X, l).is_some()
                && find_value(values, PAGE_GENERIC_DESKTOP, USAGE_Y, l).is_some()
        })
        .collect();
    links.sort_unstable();
    links.dedup();
    let first = *links.first()?;
    let dropped_fingers = links.len().saturating_sub(MAX_CONTACTS);
    links.truncate(MAX_CONTACTS);

    let fingers: Vec<FingerSlot> = links
        .iter()
        .map(|&link| FingerSlot {
            link,
            has_size: find_value(values, PAGE_DIGITIZER, USAGE_WIDTH, link).is_some()
                && find_value(values, PAGE_DIGITIZER, USAGE_HEIGHT, link).is_some(),
            pressure: find_value(values, PAGE_DIGITIZER, USAGE_TIP_PRESSURE, link)
                .map(|v| (v.logical_min, v.logical_max))
                .filter(|(lo, hi)| hi > lo),
        })
        .collect();
    let all = |page, usage| links.iter().all(|&l| has_button(buttons, page, usage, l));

    let x_cap = find_value(values, PAGE_GENERIC_DESKTOP, USAGE_X, first)?;
    let y_cap = find_value(values, PAGE_GENERIC_DESKTOP, USAGE_Y, first)?;
    let (x_mm, y_mm) = (extent_mm(x_cap), extent_mm(y_cap));
    let size_is_guess = x_mm.is_none() || y_mm.is_none();
    let (x_mm, y_mm) = match (x_mm, y_mm) {
        (Some(x), Some(y)) => (x, y),
        _ => (GUESS_WIDTH_MM, GUESS_HEIGHT_MM),
    };
    let axis = |cap: &ValueCap, extent_mm| AxisInfo {
        logical_min: cap.logical_min,
        logical_max: cap.logical_max,
        extent_mm,
    };

    let frame_value = |usage| {
        values
            .iter()
            .find(|v| v.covers(PAGE_DIGITIZER, usage))
            .map(|v| v.link)
    };
    let contact_count = values
        .iter()
        .find(|v| v.covers(PAGE_DIGITIZER, USAGE_CONTACT_COUNT));
    // Contact Count's logical maximum is the best input-side hint of the frame size; a hybrid
    // pad has fewer slots per report than contacts per frame.
    let max_contacts = contact_count
        .map(|c| c.logical_max.clamp(1, MAX_CONTACTS as i32) as usize)
        .unwrap_or(0)
        .max(fingers.len()) as u8;

    Some(Layout {
        reports_contact_size: fingers.iter().all(|f| f.has_size),
        reports_pressure: fingers.iter().all(|f| f.pressure.is_some()),
        fingers,
        dropped_fingers,
        x: axis(x_cap, x_mm),
        y: axis(y_cap, y_mm),
        size_is_guess,
        scan_time_link: frame_value(USAGE_SCAN_TIME),
        contact_count_link: contact_count.map(|c| c.link),
        button_link: buttons
            .iter()
            .find(|b| b.covers(PAGE_BUTTON, USAGE_BUTTON_1))
            .map(|b| b.link),
        max_contacts,
        reports_tip_switch: all(PAGE_DIGITIZER, USAGE_TIP_SWITCH),
        reports_confidence: all(PAGE_DIGITIZER, USAGE_CONFIDENCE),
    })
}

/// How many finger slots of each report hold real contacts. A report carries a fixed number
/// of slots; Contact Count says how many are valid. In hybrid mode the first report of a frame
/// carries the frame's count and later ones carry 0 and continue the frame, so the count left
/// is tracked per device.
#[derive(Debug, Default, Clone, Copy)]
pub struct SlotCounter {
    remaining: u32,
}

impl SlotCounter {
    /// Slots to read from a report with `contact_count` and `slots` finger collections.
    pub fn take(&mut self, contact_count: Option<u32>, slots: usize) -> usize {
        let slots = slots as u32;
        match contact_count {
            // No Contact Count usage: every slot is taken; the assembler sorts it out.
            None => slots as usize,
            Some(0) => {
                let n = self.remaining.min(slots);
                self.remaining -= n;
                n as usize
            }
            Some(count) => {
                let n = count.min(slots);
                self.remaining = count - n;
                n as usize
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(page: u16, usage: u16, link: u16) -> ValueCap {
        ValueCap {
            page,
            usage_min: usage,
            usage_max: usage,
            link,
            ..Default::default()
        }
    }

    fn axis_cap(usage: u16, link: u16, logical_max: i32, physical_max: i32) -> ValueCap {
        ValueCap {
            logical_max,
            physical_max,
            units: 0x11,     // SI linear, length: centimetres
            units_exp: 0x0E, // 10^-2
            ..value(PAGE_GENERIC_DESKTOP, usage, link)
        }
    }

    fn button(page: u16, usage: u16, link: u16) -> ButtonCap {
        ButtonCap {
            page,
            usage_min: usage,
            usage_max: usage,
            link,
        }
    }

    /// A Microsoft sample-descriptor-like pad: `fingers` collections (links 1..), 1228 × 928
    /// logical over 12.28 × 9.28 cm, frame values in link 0.
    fn pad(fingers: u16) -> (Vec<ValueCap>, Vec<ButtonCap>) {
        let mut v = vec![
            value(PAGE_DIGITIZER, USAGE_SCAN_TIME, 0),
            ValueCap {
                logical_max: 5,
                ..value(PAGE_DIGITIZER, USAGE_CONTACT_COUNT, 0)
            },
        ];
        let mut b = vec![button(PAGE_BUTTON, USAGE_BUTTON_1, 0)];
        for link in 1..=fingers {
            v.push(value(PAGE_DIGITIZER, USAGE_CONTACT_ID, link));
            v.push(axis_cap(USAGE_X, link, 1228, 1228));
            v.push(axis_cap(USAGE_Y, link, 928, 928));
            b.push(ButtonCap {
                usage_max: USAGE_CONFIDENCE,
                ..button(PAGE_DIGITIZER, USAGE_TIP_SWITCH, link)
            });
        }
        (v, b)
    }

    #[test]
    fn unit_exponents_decode_four_bit_and_sign_extended_codes() {
        assert_eq!(units_exponent(0x0E), -2);
        assert_eq!(units_exponent(0x0D), -3);
        assert_eq!(units_exponent(0x02), 2);
        assert_eq!(units_exponent(-2i32 as u32), -2);
    }

    #[test]
    fn centimetre_and_inch_axes_convert_to_millimetres() {
        let cm = axis_cap(USAGE_X, 1, 1228, 1228);
        assert!((extent_mm(&cm).unwrap() - 122.8).abs() < 1e-3);
        let inch = ValueCap {
            units: 0x13,
            physical_max: 400,
            ..cm
        };
        assert!((extent_mm(&inch).unwrap() - 101.6).abs() < 1e-3);
    }

    #[test]
    fn missing_or_implausible_units_give_no_extent() {
        let cm = axis_cap(USAGE_X, 1, 1228, 1228);
        for bad in [
            ValueCap { units: 0, ..cm },
            ValueCap {
                physical_max: 0,
                ..cm
            },
            ValueCap { units: 0x12, ..cm },  // SI rotation, not length
            ValueCap { units_exp: 0, ..cm }, // 1228 cm
        ] {
            assert_eq!(extent_mm(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_five_finger_pad_has_five_slots_and_every_capability() {
        let (v, b) = pad(5);
        let l = layout(&v, &b).unwrap();
        assert_eq!(
            l.fingers.iter().map(|f| f.link).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
        assert!(!l.size_is_guess);
        assert_eq!(l.x.logical_max, 1228);
        assert!((l.y.extent_mm - 92.8).abs() < 1e-3);
        assert_eq!(l.max_contacts, 5);
        assert_eq!(
            (l.scan_time_link, l.contact_count_link, l.button_link),
            (Some(0), Some(0), Some(0))
        );
        assert!(l.reports_tip_switch && l.reports_confidence);
        assert!(!l.reports_contact_size);
    }

    /// Force click goes by the pressure in per mille of the pad's own range.
    #[test]
    fn finger_pressure_is_read_when_the_pad_has_it() {
        let (mut v, b) = pad(2);
        assert!(!layout(&v, &b).unwrap().reports_pressure);
        for link in 1..=2 {
            v.push(ValueCap {
                logical_min: 100,
                logical_max: 1100,
                ..value(PAGE_DIGITIZER, USAGE_TIP_PRESSURE, link)
            });
        }
        let l = layout(&v, &b).unwrap();
        assert!(l.reports_pressure);
        for f in &l.fingers {
            for (raw, want) in [(100, 0), (600, 500), (1100, 1000), (0, 0), (5000, 1000)] {
                assert_eq!(f.pressure_permille(raw), Some(want), "{raw}");
            }
        }
    }

    #[test]
    fn a_hybrid_pad_reports_the_frame_size_from_contact_count() {
        let (v, b) = pad(2);
        let l = layout(&v, &b).unwrap();
        assert_eq!(l.fingers.len(), 2);
        assert_eq!(l.max_contacts, 5);
    }

    #[test]
    fn a_pad_without_units_uses_the_guess() {
        let (mut v, b) = pad(3);
        for cap in &mut v {
            cap.units = 0;
        }
        let l = layout(&v, &b).unwrap();
        assert!(l.size_is_guess);
        assert_eq!(
            (l.x.extent_mm, l.y.extent_mm),
            (GUESS_WIDTH_MM, GUESS_HEIGHT_MM)
        );
    }

    #[test]
    fn a_device_without_finger_collections_is_not_a_touchpad() {
        let v = vec![
            axis_cap(USAGE_X, 0, 100, 100),
            axis_cap(USAGE_Y, 0, 100, 100),
        ];
        assert_eq!(layout(&v, &[]), None);
    }

    #[test]
    fn more_finger_collections_than_max_contacts_are_dropped() {
        let (v, b) = pad(12);
        let l = layout(&v, &b).unwrap();
        assert_eq!(l.fingers.len(), MAX_CONTACTS);
        assert_eq!(l.dropped_fingers, 2);
    }

    #[test]
    fn size_and_button_capabilities_are_detected_per_slot() {
        let (mut v, mut b) = pad(2);
        for link in 1..=2 {
            v.push(value(PAGE_DIGITIZER, USAGE_WIDTH, link));
            v.push(value(PAGE_DIGITIZER, USAGE_HEIGHT, link));
        }
        b.retain(|c| c.page != PAGE_BUTTON);
        let l = layout(&v, &b).unwrap();
        assert!(l.reports_contact_size && l.fingers.iter().all(|f| f.has_size));
        assert_eq!(l.button_link, None);
    }

    #[test]
    fn the_slot_counter_follows_hybrid_frames() {
        let mut c = SlotCounter::default();
        // Parallel mode: 3 contacts in one 5-slot report.
        assert_eq!(c.take(Some(3), 5), 3);
        // Hybrid: 5 contacts over 2-slot reports: 2, then 2, then 1, then nothing extra.
        assert_eq!(c.take(Some(5), 2), 2);
        assert_eq!(c.take(Some(0), 2), 2);
        assert_eq!(c.take(Some(0), 2), 1);
        assert_eq!(c.take(Some(0), 2), 0);
        // A new frame resets the count; no Contact Count usage reads every slot.
        assert_eq!(c.take(Some(1), 2), 1);
        assert_eq!(c.take(None, 4), 4);
    }
}
