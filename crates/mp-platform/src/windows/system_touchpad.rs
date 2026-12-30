//! Windows' own touchpad settings. WINDOWS_INTEGRATION.md §4.
//! `SystemParametersInfoW(SPI_GETTOUCHPADPARAMETERS 0x00AE / SPI_SETTOUCHPADPARAMETERS 0x00AF)`
//! with `TOUCHPAD_PARAMETERS`, plus HKCU\Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad
//! DWORDs for 3/4-finger slide/tap. Originals saved by the agent before first change.
//!
//! - SPI (Windows 11 24H2+) covers the plain settings; the struct is defined here from
//!   `winuser.h` (the `windows` crate has no binding yet). **VERIFY** on 24H2 hardware.
//! - Keys SPI does not cover, and every key on older Windows (SPI fails there), are registry
//!   DWORDs. A value that differs is written, followed by a `WM_SETTINGCHANGE` broadcast, and
//!   the shell is told (`shell_settings.rs`). What it does not confirm is reported by `apply` as
//!   possibly needing sign-out.
//! - The caller names the backend of every write. A key read from one is never written to the
//!   other because SPI came or went in between: that would leave a value nobody restores.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::time::Duration;

use mp_config::{SystemPlan, SystemTouchpadKey};
use windows::core::w;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, SystemParametersInfoW, HWND_BROADCAST, SMTO_ABORTIFHUNG,
    SPIF_UPDATEINIFILE, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WM_SETTINGCHANGE,
};

use super::token::os_error;
use super::{desktop_swipe, registry, shell_settings};
use crate::{
    Changes, Error, Reading, Readings, Result, SystemCapabilities, SystemTouchpad, TouchpadBackend,
};

/// `SystemParametersInfoW` action that reads `TOUCHPAD_PARAMETERS`.
pub const SPI_GETTOUCHPADPARAMETERS: u32 = 0x00AE;
/// `SystemParametersInfoW` action that writes `TOUCHPAD_PARAMETERS`.
pub const SPI_SETTOUCHPADPARAMETERS: u32 = 0x00AF;
/// HKCU key holding the precision-touchpad gesture DWORDs.
pub const PRECISION_TOUCHPAD_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad";
/// Longest a change waits until running programs were told about it.
const BROADCAST_WAIT: Duration = Duration::from_millis(500);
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
    /// `cursorSpeed`, 1‥20.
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
    // SAFETY: as in `spi_read`. Persisted here; `broadcast_change` then tells running programs,
    // which `SPIF_SENDCHANGE` would do without a time limit.
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(SPI_SETTOUCHPADPARAMETERS),
            std::mem::size_of::<TouchpadParameters>() as u32,
            Some((&mut p as *mut TouchpadParameters).cast::<c_void>()),
            SPIF_UPDATEINIFILE,
        )
    }
    .map_err(|e| os_error("SystemParametersInfoW", &e))?;
    broadcast_change(SPI_SETTOUCHPADPARAMETERS);
    Ok(())
}

/// Tells running programs that touchpad settings changed. `action` is what changed them: the
/// `SystemParametersInfoW` action, or 0 for the registry.
///
/// A broadcast waits up to its timeout for *each* window that does not answer, and at sign-out our
/// own tray window is one of them. So it runs on a thread of its own and is waited for only for
/// [`BROADCAST_WAIT`]; it carries on by itself after that. The values are already written.
fn broadcast_change(action: u32) {
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let started = std::thread::Builder::new()
        .name("setting-change".into())
        .spawn(move || {
            let mut result = 0usize;
            // SAFETY: a broadcast with a static string; abandoned after 200 ms per hung window.
            unsafe {
                SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    WPARAM(action as usize),
                    LPARAM(w!("PrecisionTouchPad").as_ptr() as isize),
                    SMTO_ABORTIFHUNG,
                    200,
                    Some(&mut result),
                )
            };
            let _ = done.send(());
        });
    match started {
        Ok(_) => {
            let _ = finished.recv_timeout(BROADCAST_WAIT);
        }
        Err(e) => log::warn!("programs were not told about the touchpad settings: {e}"),
    }
}

/// Reads and changes Windows' own touchpad gesture settings.
pub struct WindowsSystemTouchpad {
    /// Registry key of the DWORD values (a scratch key in tests).
    key: &'static str,
    /// Volatile key with the value of each registry setting before its first change since sign-in.
    before: &'static str,
    /// See [`SystemTouchpad::change_unrecorded`].
    unrecorded: bool,
    /// Tells the shell ([`shell_settings::tell`]; tests have their own).
    tell: Tell,
}

type Tell = fn(&[(SystemTouchpadKey, Option<u32>)]) -> Vec<SystemTouchpadKey>;

/// See [`WindowsSystemTouchpad::before`]. Right under `Software`, so that no parent has to be made.
const BEFORE_KEY: &str = r"Software\MacPadify-until-sign-out";
/// The record of a setting that had no value.
const NO_VALUE: &str = "none";

/// Every setting that can be in the registry.
const ALL_KEYS: [SystemTouchpadKey; 16] = {
    use SystemTouchpadKey::*;
    [
        TapEnabled,
        TapAndDragEnabled,
        TwoFingerTapEnabled,
        RightClickZoneEnabled,
        PanEnabled,
        ZoomEnabled,
        ScrollDirectionReversed,
        CursorSpeed,
        AllowActiveWhenMousePresent,
        FeedbackEnabled,
        FeedbackIntensity,
        ClickForceSensitivity,
        ThreeFingerSlideEnabled,
        ThreeFingerTapEnabled,
        FourFingerSlideEnabled,
        FourFingerTapEnabled,
    ]
};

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
            before: BEFORE_KEY,
            unrecorded: false,
            tell: shell_settings::tell,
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

    fn read(&self, keys: &[SystemTouchpadKey]) -> Readings {
        let spi = spi_read();
        keys.iter()
            .map(|&key| {
                let reading = match spi.as_ref().and_then(|p| p.get(key)) {
                    Some(v) => Ok(Reading {
                        backend: TouchpadBackend::Live,
                        value: Some(v),
                    }),
                    None => {
                        registry::read_dword(self.key, Self::registry_value(key)).map(|value| {
                            Reading {
                                backend: TouchpadBackend::Registry,
                                value,
                            }
                        })
                    }
                };
                (key, reading)
            })
            .collect()
    }

    fn apply(
        &mut self,
        backend: TouchpadBackend,
        plan: &SystemPlan,
        changed: &mut Changes,
    ) -> Result<()> {
        if plan.0.is_empty() {
            return Ok(());
        }
        match backend {
            TouchpadBackend::Live => {
                let current = spi_read().ok_or(Error::Os {
                    api: "SystemParametersInfoW",
                    detail: "the live touchpad settings are not available right now".into(),
                })?;
                let next = live_values(current, plan)?;
                if next != current {
                    desktop_swipe::finish();
                    spi_write(&next)?;
                }
                Ok(())
            }
            TouchpadBackend::Registry => {
                let wanted = plan.0.iter().map(|(k, v)| (*k, Some(*v)));
                self.set_registry(wanted, changed)
            }
        }
    }

    fn remove(&mut self, keys: &[SystemTouchpadKey], changed: &mut Changes) -> Result<()> {
        self.set_registry(keys.iter().map(|k| (*k, None)), changed)
    }

    fn at_sign_in(&self) -> Result<BTreeMap<SystemTouchpadKey, Option<u32>>> {
        let mut found = BTreeMap::new();
        for key in ALL_KEYS {
            let name = Self::registry_value(key);
            let Some(text) = registry::read_string(self.before, name)? else {
                continue;
            };
            let value = match text.as_str() {
                NO_VALUE => None,
                _ => Some(text.parse().map_err(|_| Error::Os {
                    api: "values at sign-in",
                    detail: format!("{name} is {text:?}"),
                })?),
            };
            found.insert(key, value);
        }
        Ok(found)
    }

    fn change_unrecorded(&mut self) {
        self.unrecorded = true;
    }
}

impl WindowsSystemTouchpad {
    /// Records what `key` was, unless an earlier change since sign-in did.
    fn remember(&self, key: SystemTouchpadKey, before: Option<u32>) -> Result<()> {
        let name = Self::registry_value(key);
        if registry::read_string(self.before, name)?.is_some() {
            return Ok(());
        }
        registry::create_volatile(self.before)?;
        let text = before.map_or_else(|| NO_VALUE.to_owned(), |v| v.to_string());
        registry::write_string(self.before, name, &text)
    }

    fn set_registry(
        &self,
        wanted: impl Iterator<Item = (SystemTouchpadKey, Option<u32>)>,
        changed: &mut Changes,
    ) -> Result<()> {
        let wanted: Vec<_> = wanted.collect();
        // On hearing of new settings while the desktops still glide, Windows may stop at the wrong one.
        desktop_swipe::finish();
        let already = changed.len();
        let result = set_each(
            wanted.iter().copied(),
            |key| registry::read_dword(self.key, Self::registry_value(key)),
            |key, before, value| {
                // First, and no change without it: after a restart nobody would know that Windows
                // may still go by the old value.
                if let Err(e) = self.remember(key, before) {
                    if !self.unrecorded {
                        return Err(e);
                    }
                    log::warn!("the value of {key:?} at sign-in cannot be recorded: {e}");
                }
                match value {
                    Some(v) => registry::write_dword(self.key, Self::registry_value(key), v),
                    None => registry::delete_value(self.key, Self::registry_value(key)),
                }
            },
            changed,
        );
        // Also after an error: programs have to hear of what was changed before it.
        if changed.len() > already {
            broadcast_change(0);
        }
        self.tell_shell(&wanted, already, changed);
        result
    }

    /// Tells the shell about every setting it may not go by yet: those in `changed` from `already` on,
    /// and earlier ones. What it confirms no longer waits for a sign-out.
    fn tell_shell(
        &self,
        wanted: &[(SystemTouchpadKey, Option<u32>)],
        already: usize,
        changed: &mut Changes,
    ) {
        let waits = |key: SystemTouchpadKey| {
            changed[already..].iter().any(|(k, _)| *k == key)
                || !matches!(
                    registry::read_string(self.before, Self::registry_value(key)),
                    Ok(None)
                )
        };
        // As it is, not as it was wanted: a write may have failed.
        let now: Vec<_> = wanted
            .iter()
            .filter(|(key, _)| waits(*key))
            .filter_map(|(key, _)| {
                let value = registry::read_dword(self.key, Self::registry_value(*key));
                Some((*key, value.ok()?))
            })
            .collect();
        if now.is_empty() {
            return;
        }
        for key in (self.tell)(&now) {
            match registry::delete_value(self.before, Self::registry_value(key)) {
                Ok(()) => changed.retain(|(k, _)| *k != key),
                Err(e) => log::warn!("{key:?} is in effect, but that cannot be recorded: {e}"),
            }
        }
    }
}

/// Gives every key its wanted value (`None`: no value) where it has another one, and adds those to
/// `changed` with the value before. `write` gets the key, that value and the wanted one. A key that fails does not keep the others from it; the first
/// error is returned.
fn set_each(
    wanted: impl Iterator<Item = (SystemTouchpadKey, Option<u32>)>,
    read: impl Fn(SystemTouchpadKey) -> Result<Option<u32>>,
    write: impl Fn(SystemTouchpadKey, Option<u32>, Option<u32>) -> Result<()>,
    changed: &mut Changes,
) -> Result<()> {
    let mut result = Ok(());
    for (key, value) in wanted {
        let one = read(key).and_then(|before| {
            if before != value {
                write(key, before, value)?;
                changed.push((key, before));
            }
            Ok(())
        });
        result = result.and(one);
    }
    result
}

/// `current` with every value of `plan` set, or an error when the plan holds a key SPI does not
/// cover or a cursor speed outside the documented 1‥20. Nothing is written in that case.
fn live_values(mut current: TouchpadParameters, plan: &SystemPlan) -> Result<TouchpadParameters> {
    for (&key, &value) in &plan.0 {
        let in_range = key != SystemTouchpadKey::CursorSpeed || (1..=20).contains(&value);
        if !in_range || !current.set(key, value) {
            return Err(Error::Os {
                api: "SystemParametersInfoW",
                detail: format!("{key:?} = {value} is not a live touchpad setting"),
            });
        }
    }
    Ok(current)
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

    /// MP-13: one bad value refuses the whole write.
    #[test]
    fn live_values_refuse_what_the_struct_does_not_document() {
        let plan = |pairs: &[(K, u32)]| SystemPlan(pairs.iter().copied().collect());
        let now = TouchpadParameters::default();
        let ok = live_values(now, &plan(&[(K::CursorSpeed, 1), (K::TapEnabled, 1)])).unwrap();
        assert_eq!((ok.cursor_speed, ok.get(K::TapEnabled)), (1, Some(1)));
        for bad in [
            (K::CursorSpeed, 0),
            (K::CursorSpeed, 21),
            (K::FourFingerTapEnabled, 0),
        ] {
            assert!(live_values(now, &plan(&[(K::TapEnabled, 1), bad])).is_err());
        }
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
            before: r"Software\MacPadify-test-until-sign-out",
            unrecorded: false,
            tell: |_| Vec::new(),
        };
        for key in ALL_KEYS {
            registry::delete_value(t.before, WindowsSystemTouchpad::registry_value(key)).unwrap();
        }
        let mut plan = SystemPlan::default();
        plan.0.insert(K::ThreeFingerSlideEnabled, 0);
        plan.0.insert(K::FourFingerTapEnabled, 1);
        let mut written = Changes::new();
        t.apply(TouchpadBackend::Registry, &plan, &mut written)
            .unwrap();
        assert!(written.contains(&(K::ThreeFingerSlideEnabled, None)));
        let mut again = Changes::new();
        t.apply(TouchpadBackend::Registry, &plan, &mut again)
            .unwrap();
        assert!(again.is_empty(), "nothing differs any more: {again:?}");
        let keys = [K::ThreeFingerSlideEnabled, K::FourFingerTapEnabled];
        let registry = |value| Reading {
            backend: TouchpadBackend::Registry,
            value,
        };
        let read = |t: &WindowsSystemTouchpad, key| t.read(&keys).remove(&key).unwrap();
        assert_eq!(read(&t, keys[0]).unwrap(), registry(Some(0)));
        assert_eq!(read(&t, keys[1]).unwrap(), registry(Some(1)));
        let mut removed = Changes::new();
        t.remove(&keys, &mut removed).unwrap();
        assert_eq!(removed, [(keys[0], Some(0)), (keys[1], Some(1))]);
        assert_eq!(read(&t, keys[0]).unwrap(), registry(None));
        // The first value since sign-in counts, for a later process too.
        plan.0.insert(K::FourFingerTapEnabled, 0);
        t.apply(TouchpadBackend::Registry, &plan, &mut Changes::new())
            .unwrap();
        t.remove(&keys, &mut Changes::new()).unwrap();
        let later = WindowsSystemTouchpad {
            key: t.key,
            before: t.before,
            unrecorded: false,
            tell: |_| Vec::new(),
        };
        assert_eq!(later.at_sign_in().unwrap(), keys.map(|k| (k, None)).into());
        registry::delete_value(t.before, WindowsSystemTouchpad::registry_value(keys[1])).unwrap();
        registry::write_dword(t.key, WindowsSystemTouchpad::registry_value(keys[1]), 7).unwrap();
        t.apply(TouchpadBackend::Registry, &plan, &mut Changes::new())
            .unwrap();
        assert_eq!(later.at_sign_in().unwrap()[&keys[1]], Some(7));
        t.remove(&keys, &mut Changes::new()).unwrap();
        // A value of another type cannot be read as a number. It does not hide the other one.
        let name = WindowsSystemTouchpad::registry_value(keys[0]);
        registry::write_string(t.key, name, "text").unwrap();
        assert!(read(&t, keys[0]).is_err());
        assert_eq!(read(&t, keys[1]).unwrap(), registry(None));
        registry::delete_value(t.key, name).unwrap();
        // Reading never fails on this machine, SPI or not.
        t.capabilities().unwrap();
    }

    /// What the shell confirms does not wait for a sign-out, also when it was changed before the shell
    /// could be told. What it does not confirm waits.
    #[test]
    fn what_the_shell_confirms_does_not_wait_for_a_sign_out() {
        let mut t = WindowsSystemTouchpad {
            key: r"Software\MacPadify-test-told",
            before: r"Software\MacPadify-test-told-until-sign-out",
            unrecorded: false,
            tell: |_| Vec::new(),
        };
        let keys = [K::ThreeFingerSlideEnabled, K::FourFingerSlideEnabled];
        for key in keys {
            let name = WindowsSystemTouchpad::registry_value(key);
            registry::delete_value(t.before, name).unwrap();
            registry::write_dword(t.key, name, 1).unwrap();
        }
        let plan = SystemPlan(keys.map(|k| (k, 0)).into());
        let apply = |t: &mut WindowsSystemTouchpad| {
            let mut changed = Changes::new();
            t.apply(TouchpadBackend::Registry, &plan, &mut changed)
                .unwrap();
            changed
        };
        assert_eq!(apply(&mut t), keys.map(|k| (k, Some(1))));
        assert_eq!(t.at_sign_in().unwrap(), keys.map(|k| (k, Some(1))).into());
        // Nothing is written now, but the shell hears of both and takes one.
        t.tell = |now| {
            assert_eq!(now.len(), 2);
            assert!(now.iter().all(|(_, value)| *value == Some(0)));
            vec![K::FourFingerSlideEnabled]
        };
        assert_eq!(apply(&mut t), []);
        assert_eq!(t.at_sign_in().unwrap(), [(keys[0], Some(1))].into());
        t.tell = |now| now.iter().map(|(key, _)| *key).collect();
        let mut changed = Changes::new();
        t.remove(&keys, &mut changed).unwrap();
        assert_eq!(changed, []);
        assert_eq!(t.at_sign_in().unwrap(), BTreeMap::new());
        t.tell = |_| panic!("nothing waits, so there is nothing to tell");
        t.remove(&keys, &mut changed).unwrap();
    }

    /// Without a record of what it was, a value stays, unless this is the last restore.
    #[test]
    fn nothing_is_changed_without_a_record_of_the_value_at_sign_in() {
        let mut t = WindowsSystemTouchpad {
            key: r"Software\MacPadify-test-unrecorded",
            // Longer than the name of a key can be, so it cannot be created.
            before: Box::leak(format!(r"Software\{}", "x".repeat(300)).into_boxed_str()),
            unrecorded: false,
            tell: |_| Vec::new(),
        };
        let name = WindowsSystemTouchpad::registry_value(K::PanEnabled);
        registry::write_dword(t.key, name, 1).unwrap();
        let mut plan = SystemPlan::default();
        plan.0.insert(K::PanEnabled, 0);
        let mut changed = Changes::new();
        assert!(t
            .apply(TouchpadBackend::Registry, &plan, &mut changed)
            .is_err());
        assert!(t.remove(&[K::PanEnabled], &mut changed).is_err());
        assert_eq!(registry::read_dword(t.key, name).unwrap(), Some(1));
        assert!(changed.is_empty());

        t.change_unrecorded();
        t.apply(TouchpadBackend::Registry, &plan, &mut changed)
            .unwrap();
        assert_eq!(registry::read_dword(t.key, name).unwrap(), Some(0));
        assert_eq!(changed, [(K::PanEnabled, Some(1))]);
        registry::delete_value(t.key, name).unwrap();
    }

    /// One value that cannot be written hides neither the ones before it nor the ones after.
    #[test]
    fn a_failed_registry_write_still_reports_the_others() {
        let mut changed = Changes::new();
        let keys = [K::PanEnabled, K::ZoomEnabled, K::ThreeFingerSlideEnabled];
        let refused = |key| Error::Os {
            api: "RegSetKeyValueW",
            detail: format!("{key:?}"),
        };
        let result = set_each(
            keys.into_iter().map(|k| (k, Some(0))),
            |_| Ok(Some(1)),
            |key, _, _| match key {
                K::ZoomEnabled => Err(refused(key)),
                _ => Ok(()),
            },
            &mut changed,
        );
        assert!(result.unwrap_err().to_string().contains("ZoomEnabled"));
        assert_eq!(changed, [(keys[0], Some(1)), (keys[2], Some(1))]);
    }
}
