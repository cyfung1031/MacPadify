//! Windows' own touchpad settings. WINDOWS_INTEGRATION.md §4.
//! `SystemParametersInfoW(SPI_GETTOUCHPADPARAMETERS 0x00AE / SPI_SETTOUCHPADPARAMETERS 0x00AF)`
//! with `TOUCHPAD_PARAMETERS`, plus HKCU\Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad
//! DWORDs for 3/4-finger slide/tap. Originals saved by the agent before first change.
//!
//! - SPI (Windows 11 24H2+) covers the plain settings; the struct is defined here from
//!   `winuser.h` (the `windows` crate has no binding yet). **VERIFY** on 24H2 hardware.
//! - Keys SPI does not cover, and every key on older Windows (SPI fails there), are registry
//!   DWORDs. Registry writes are followed by a `WM_SETTINGCHANGE` broadcast and reported by
//!   `apply` as possibly needing sign-out (**VERIFY** which apply live).

use std::ffi::c_void;

use mp_config::{SystemPlan, SystemTouchpadKey};
use windows::core::w;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, SystemParametersInfoW, HWND_BROADCAST, SMTO_ABORTIFHUNG, SPIF_SENDCHANGE,
    SPIF_UPDATEINIFILE, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WM_SETTINGCHANGE,
};

use super::registry;
use super::token::os_error;
use crate::{Result, SystemCapabilities, SystemTouchpad};

/// `SystemParametersInfoW` action that reads `TOUCHPAD_PARAMETERS`.
pub const SPI_GETTOUCHPADPARAMETERS: u32 = 0x00AE;
/// `SystemParametersInfoW` action that writes `TOUCHPAD_PARAMETERS`.
pub const SPI_SETTOUCHPADPARAMETERS: u32 = 0x00AF;
/// HKCU key holding the precision-touchpad gesture DWORDs.
pub const PRECISION_TOUCHPAD_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad";
/// `TOUCHPAD_PARAMETERS_LATEST_VERSION`.
const TOUCHPAD_PARAMETERS_VERSION: u32 = 1;

/// `TOUCHPAD_PARAMETERS` (V1) from `winuser.h`. The two runs of `BOOL : 1` bit fields each
/// fill one 32-bit word, least significant bit first (MSVC layout).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TouchpadParameters {
    /// `versionNumber`: set by the caller.
    pub version: u32,
    /// `maxSupportedContacts`.
    pub max_supported_contacts: u32,
    /// `legacyTouchpadFeatures` (enum).
    pub legacy_touchpad_features: i32,
    /// Capability bits: touchpadPresent (0), legacyTouchpadPresent (1), externalMousePresent
    /// (2), touchpadEnabled (3), touchpadActive (4), feedbackSupported (5),
    /// clickForceSupported (6).
    pub capabilities: u32,
    /// Setting bits: allowActiveWhenMousePresent (0), feedbackEnabled (1), tapEnabled (2),
    /// tapAndDragEnabled (3), twoFingerTapEnabled (4), rightClickZoneEnabled (5),
    /// mouseAccelSettingHonored (6), panEnabled (7), zoomEnabled (8),
    /// scrollDirectionReversed (9).
    pub settings: u32,
    /// `sensitivityLevel` (enum).
    pub sensitivity_level: i32,
    /// `cursorSpeed`, 0‥20.
    pub cursor_speed: u32,
    /// `feedbackIntensity`, 0‥100.
    pub feedback_intensity: u32,
    /// `clickForceSensitivity`, 0‥100.
    pub click_force_sensitivity: u32,
    /// `rightClickZoneWidth`.
    pub right_click_zone_width: u32,
    /// `rightClickZoneHeight`.
    pub right_click_zone_height: u32,
}

/// Where a key lives in `TOUCHPAD_PARAMETERS`.
enum Field {
    Bit(u32),
    CursorSpeed,
    FeedbackIntensity,
    ClickForceSensitivity,
}

fn spi_field(key: SystemTouchpadKey) -> Option<Field> {
    use SystemTouchpadKey::*;
    Some(match key {
        AllowActiveWhenMousePresent => Field::Bit(0),
        FeedbackEnabled => Field::Bit(1),
        TapEnabled => Field::Bit(2),
        TapAndDragEnabled => Field::Bit(3),
        TwoFingerTapEnabled => Field::Bit(4),
        RightClickZoneEnabled => Field::Bit(5),
        PanEnabled => Field::Bit(7),
        ZoomEnabled => Field::Bit(8),
        ScrollDirectionReversed => Field::Bit(9),
        CursorSpeed => Field::CursorSpeed,
        FeedbackIntensity => Field::FeedbackIntensity,
        ClickForceSensitivity => Field::ClickForceSensitivity,
        ThreeFingerSlideEnabled
        | ThreeFingerTapEnabled
        | FourFingerSlideEnabled
        | FourFingerTapEnabled => return None,
    })
}

impl TouchpadParameters {
    /// The value of `key`, or `None` when SPI does not cover it.
    pub fn get(&self, key: SystemTouchpadKey) -> Option<u32> {
        Some(match spi_field(key)? {
            Field::Bit(b) => (self.settings >> b) & 1,
            Field::CursorSpeed => self.cursor_speed,
            Field::FeedbackIntensity => self.feedback_intensity,
            Field::ClickForceSensitivity => self.click_force_sensitivity,
        })
    }

    /// Sets `key`; `false` when SPI does not cover it. Booleans take any non-zero as on.
    pub fn set(&mut self, key: SystemTouchpadKey, value: u32) -> bool {
        match spi_field(key) {
            Some(Field::Bit(b)) => {
                if value != 0 {
                    self.settings |= 1 << b;
                } else {
                    self.settings &= !(1 << b);
                }
            }
            Some(Field::CursorSpeed) => self.cursor_speed = value,
            Some(Field::FeedbackIntensity) => self.feedback_intensity = value,
            Some(Field::ClickForceSensitivity) => self.click_force_sensitivity = value,
            None => return false,
        }
        true
    }

    /// What the settings window may offer.
    pub fn capabilities(&self) -> SystemCapabilities {
        SystemCapabilities {
            touchpad_present: self.capabilities & 1 != 0,
            haptics: self.capabilities & (1 << 5) != 0,
            click_force: self.capabilities & (1 << 6) != 0,
            live_apply: true,
        }
    }
}

/// Reads the SPI struct, or `None` before Windows 11 24H2.
fn spi_read() -> Option<TouchpadParameters> {
    let mut p = TouchpadParameters {
        version: TOUCHPAD_PARAMETERS_VERSION,
        ..Default::default()
    };
    // SAFETY: `p` is a TOUCHPAD_PARAMETERS with its version set, and its size is passed.
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(SPI_GETTOUCHPADPARAMETERS),
            std::mem::size_of::<TouchpadParameters>() as u32,
            Some((&mut p as *mut TouchpadParameters).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()?;
    Some(p)
}

fn spi_write(p: &TouchpadParameters) -> Result<()> {
    let mut p = TouchpadParameters {
        version: TOUCHPAD_PARAMETERS_VERSION,
        ..*p
    };
    // SAFETY: as in `spi_read`; persisted and broadcast like the Settings app does.
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(SPI_SETTOUCHPADPARAMETERS),
            std::mem::size_of::<TouchpadParameters>() as u32,
            Some((&mut p as *mut TouchpadParameters).cast::<c_void>()),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    }
    .map_err(|e| os_error("SystemParametersInfoW", &e))
}

/// Tells running programs that touchpad settings changed (registry writes do not).
fn broadcast_change() {
    let mut result = 0usize;
    // SAFETY: a broadcast with a static string; abandoned after 200 ms per hung window.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("PrecisionTouchPad").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            200,
            Some(&mut result),
        )
    };
}

/// Reads and changes Windows' own touchpad gesture settings.
pub struct WindowsSystemTouchpad {
    /// Registry key of the DWORD values (a scratch key in tests).
    key: &'static str,
}

impl Default for WindowsSystemTouchpad {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsSystemTouchpad {
    /// Creates the handle; nothing is read until it is used.
    pub fn new() -> Self {
        WindowsSystemTouchpad {
            key: PRECISION_TOUCHPAD_KEY,
        }
    }

    /// Registry value name for keys not covered by SPI (and pre-24H2 fallbacks).
    pub fn registry_value(key: SystemTouchpadKey) -> &'static str {
        use SystemTouchpadKey::*;
        match key {
            TapEnabled => "TapsEnabled",
            TapAndDragEnabled => "TapAndDrag",
            TwoFingerTapEnabled => "TwoFingerTapEnabled",
            RightClickZoneEnabled => "RightClickZoneEnabled",
            PanEnabled => "PanEnabled",
            ZoomEnabled => "ZoomEnabled",
            ScrollDirectionReversed => "ScrollDirection",
            CursorSpeed => "CursorSpeed",
            AllowActiveWhenMousePresent => "LeaveOnWithMouse",
            FeedbackEnabled => "FeedbackEnabled",
            FeedbackIntensity => "FeedbackIntensity",
            ClickForceSensitivity => "ClickForceSensitivity",
            ThreeFingerSlideEnabled => "ThreeFingerSlideEnabled",
            ThreeFingerTapEnabled => "ThreeFingerTapEnabled",
            FourFingerSlideEnabled => "FourFingerSlideEnabled",
            FourFingerTapEnabled => "FourFingerTapEnabled",
        }
    }
}

impl SystemTouchpad for WindowsSystemTouchpad {
    fn capabilities(&self) -> Result<SystemCapabilities> {
        Ok(match spi_read() {
            Some(p) => p.capabilities(),
            // Before 24H2 Windows does not say; the agent sees the pads through Raw Input.
            None => SystemCapabilities {
                touchpad_present: true,
                haptics: false,
                click_force: false,
                live_apply: false,
            },
        })
    }

    fn read(&self, key: SystemTouchpadKey) -> Result<Option<u32>> {
        if let Some(v) = spi_read().and_then(|p| p.get(key)) {
            return Ok(Some(v));
        }
        registry::read_dword(self.key, Self::registry_value(key))
    }

    fn apply(&mut self, plan: &SystemPlan) -> Result<Vec<SystemTouchpadKey>> {
        let mut spi = spi_read();
        let mut spi_changed = false;
        let mut written = Vec::new();
        for (&key, &value) in &plan.0 {
            if let Some(p) = spi.as_mut() {
                if p.set(key, value) {
                    spi_changed = true;
                    continue;
                }
            }
            registry::write_dword(self.key, Self::registry_value(key), value)?;
            written.push(key);
        }
        if let (true, Some(p)) = (spi_changed, spi.as_ref()) {
            spi_write(p)?;
        }
        if !written.is_empty() {
            broadcast_change();
        }
        Ok(written)
    }

    fn remove(&mut self, keys: &[SystemTouchpadKey]) -> Result<()> {
        let spi = spi_read().is_some();
        for &key in keys {
            if spi && spi_field(key).is_some() {
                // SPI settings always have a value; an original read through SPI is never
                // "absent", so there is nothing to delete.
                continue;
            }
            registry::delete_value(self.key, Self::registry_value(key))?;
        }
        if !keys.is_empty() {
            broadcast_change();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SystemTouchpadKey as K;

    #[test]
    fn the_struct_has_the_documented_size() {
        assert_eq!(std::mem::size_of::<TouchpadParameters>(), 44);
    }

    #[test]
    fn spi_fields_round_trip_and_registry_only_keys_are_refused() {
        let mut p = TouchpadParameters::default();
        for key in [
            K::TapEnabled,
            K::PanEnabled,
            K::ScrollDirectionReversed,
            K::FeedbackEnabled,
        ] {
            assert!(p.set(key, 1));
            assert_eq!(p.get(key), Some(1));
            assert!(p.set(key, 0));
            assert_eq!(p.get(key), Some(0));
        }
        assert!(p.set(K::TapAndDragEnabled, 1));
        assert_eq!(p.settings, 1 << 3);
        assert!(p.set(K::CursorSpeed, 13));
        assert_eq!(p.get(K::CursorSpeed), Some(13));
        assert!(!p.set(K::ThreeFingerSlideEnabled, 0));
        assert_eq!(p.get(K::FourFingerTapEnabled), None);
    }

    #[test]
    fn capability_bits_map_to_capabilities() {
        let p = TouchpadParameters {
            capabilities: 1 | (1 << 5),
            ..Default::default()
        };
        let c = p.capabilities();
        assert!(c.touchpad_present && c.haptics && !c.click_force && c.live_apply);
    }

    #[test]
    fn registry_keys_apply_read_and_remove_on_a_scratch_key() {
        let mut t = WindowsSystemTouchpad {
            key: r"Software\MacPadify-test-touchpad",
        };
        let mut plan = SystemPlan::default();
        plan.0.insert(K::ThreeFingerSlideEnabled, 0);
        plan.0.insert(K::FourFingerTapEnabled, 1);
        let written = t.apply(&plan).unwrap();
        assert!(written.contains(&K::ThreeFingerSlideEnabled));
        assert_eq!(t.read(K::ThreeFingerSlideEnabled).unwrap(), Some(0));
        assert_eq!(t.read(K::FourFingerTapEnabled).unwrap(), Some(1));
        t.remove(&[K::ThreeFingerSlideEnabled, K::FourFingerTapEnabled])
            .unwrap();
        assert_eq!(t.read(K::ThreeFingerSlideEnabled).unwrap(), None);
        // Reading never fails on this machine, SPI or not.
        t.capabilities().unwrap();
    }
}
