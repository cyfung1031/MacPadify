//! Windows' own touchpad settings. WINDOWS_INTEGRATION.md §4.
//! `SystemParametersInfoW(SPI_GETTOUCHPADPARAMETERS 0x00AE / SPI_SETTOUCHPADPARAMETERS 0x00AF)`
//! with `TOUCHPAD_PARAMETERS`, plus HKCU\Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad
//! DWORDs for 3/4-finger slide/tap. Originals saved by the agent before first change.

use mp_config::{SystemPlan, SystemTouchpadKey};

use crate::{Result, SystemCapabilities, SystemTouchpad};

/// `SystemParametersInfoW` action that reads `TOUCHPAD_PARAMETERS`.
pub const SPI_GETTOUCHPADPARAMETERS: u32 = 0x00AE;
/// `SystemParametersInfoW` action that writes `TOUCHPAD_PARAMETERS`.
pub const SPI_SETTOUCHPADPARAMETERS: u32 = 0x00AF;
/// HKCU key holding the precision-touchpad gesture DWORDs.
pub const PRECISION_TOUCHPAD_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad";

/// Reads and changes Windows' own touchpad gesture settings.
pub struct WindowsSystemTouchpad;

impl Default for WindowsSystemTouchpad {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsSystemTouchpad {
    /// Creates the handle; nothing is read until it is used.
    pub fn new() -> Self {
        WindowsSystemTouchpad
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
        todo!("[P4] SPI_GETTOUCHPADPARAMETERS → touchpadPresent, feedbackSupported, clickForceSupported")
    }

    fn read(&self, key: SystemTouchpadKey) -> Result<Option<u32>> {
        let _ = key;
        todo!("[P4] read via SPI when covered, else RegGetValueW")
    }

    fn apply(&mut self, plan: &SystemPlan) -> Result<Vec<SystemTouchpadKey>> {
        let _ = plan;
        todo!("[P4] write SPI struct once + registry values; return keys needing sign-out (VERIFY)")
    }

    fn remove(&mut self, keys: &[SystemTouchpadKey]) -> Result<()> {
        let _ = keys;
        todo!("[P4] RegDeleteValueW for each registry-backed key")
    }
}
