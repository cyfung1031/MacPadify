//! Tells the shell that a three- or four-finger setting changed. WINDOWS_INTEGRATION.md §4.
//!
//! The shell does these gestures, and goes by its own copy of their settings. Neither the registry
//! value nor a `WM_SETTINGCHANGE` reaches that copy before the next sign-in (measured on Windows 11
//! 25H2). The Settings app tells the shell through `IImmersiveSettingsCache`, which is not documented,
//! so nothing is taken for granted: the shell is asked what it goes by afterwards, and only the new
//! value counts as told.

use std::ffi::c_void;
use std::sync::mpsc::channel;
use std::time::Duration;

use mp_config::SystemTouchpadKey;
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IServiceProvider, CLSCTX_LOCAL_SERVER,
    COINIT_MULTITHREADED,
};

const IMMERSIVE_SHELL: GUID = GUID::from_u128(0xc2f03a33_21f5_47fa_b4bb_156362a2f239);
const SETTINGS_CACHE: GUID = GUID::from_u128(0x53660488_8855_460b_a9ab_5cfc6b5012ca);
const IID_SETTINGS_CACHE: GUID = GUID::from_u128(0x4214f6fa_eb36_4e2f_9ca2_23fdc1832df7);

/// Longest the shell is waited for. It takes a few milliseconds.
const WAIT: Duration = Duration::from_millis(1500);

/// `IImmersiveSettingsCache`, up to the last method used here.
#[repr(C)]
struct CacheVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    on_setting_changed: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    get_bool: usize,
    get_dword: unsafe extern "system" fn(*mut c_void, i32, *mut u32) -> HRESULT,
}

struct Cache(*mut c_void);

impl Cache {
    fn open() -> windows::core::Result<Cache> {
        // SAFETY: COM is initialized by `tell`; the interface is a local, and the pointer is owned by
        // the result.
        unsafe {
            let shell: IServiceProvider =
                CoCreateInstance(&IMMERSIVE_SHELL, None, CLSCTX_LOCAL_SERVER)?;
            let mut cache = std::ptr::null_mut();
            (Interface::vtable(&shell).QueryService)(
                Interface::as_raw(&shell),
                &SETTINGS_CACHE,
                &IID_SETTINGS_CACHE,
                &mut cache,
            )
            .ok()?;
            Ok(Cache(cache))
        }
    }

    fn vtbl(&self) -> &CacheVtbl {
        // SAFETY: a COM object begins with the pointer to its functions, and this one answered to the
        // interface whose first functions `CacheVtbl` lists.
        unsafe { &**(self.0.cast::<*const CacheVtbl>()) }
    }

    fn value(&self, id: i32) -> Option<u32> {
        let mut value = 0;
        // SAFETY: a valid out pointer; the function belongs to this object.
        unsafe { (self.vtbl().get_dword)(self.0, id, &mut value) }
            .is_ok()
            .then_some(value)
    }

    fn changed(&self, id: i32) -> bool {
        // SAFETY: the function belongs to this object.
        unsafe { (self.vtbl().on_setting_changed)(self.0, id) }.is_ok()
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        // SAFETY: the one reference `open` got.
        unsafe { (self.vtbl().release)(self.0) };
    }
}

/// The shell's number for a setting.
fn id(key: SystemTouchpadKey) -> Option<i32> {
    use SystemTouchpadKey::*;
    Some(match key {
        ThreeFingerTapEnabled => 0x0F,
        FourFingerTapEnabled => 0x10,
        ThreeFingerSlideEnabled => 0x11,
        FourFingerSlideEnabled => 0x12,
        _ => return None,
    })
}

/// Tells the shell about each key and the value it has in the registry now (`None`: none). Returns
/// those the shell goes by from now on.
pub fn tell(settings: &[(SystemTouchpadKey, Option<u32>)]) -> Vec<SystemTouchpadKey> {
    let mine: Vec<_> = settings
        .iter()
        .filter_map(|(key, value)| Some((*key, id(*key)?, *value)))
        .collect();
    if mine.is_empty() {
        return Vec::new();
    }
    // On hearing of new settings the shell completes the swipe it is in, wherever that was to end.
    super::desktop_swipe::finish();
    // A thread of its own: this waits for another process, which may hang.
    let (done, told) = channel();
    let started = std::thread::Builder::new()
        .name("shell-settings".into())
        .spawn(move || {
            // SAFETY: balanced below, on the same thread.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let result = Cache::open().map(|cache| {
                let told = |(_, id, value): &(SystemTouchpadKey, i32, Option<u32>)| {
                    let before = cache.value(*id);
                    let heard = cache.changed(*id);
                    let now = cache.value(*id);
                    // Without a value the shell has a default, which is known only by not being
                    // what MacPadify had set.
                    heard
                        && now.is_some()
                        && value.map_or(before != now || now != Some(0), |v| now == Some(v))
                };
                mine.iter().filter(|s| told(s)).map(|s| s.0).collect()
            });
            if com {
                // SAFETY: balances the call above; the cache is gone.
                unsafe { CoUninitialize() };
            }
            let _ = done.send(result);
        });
    if let Err(e) = started {
        log::warn!("the shell was not told about the touchpad settings: {e}");
        return Vec::new();
    }
    match told.recv_timeout(WAIT) {
        Ok(Ok(told)) => told,
        Ok(Err(e)) => {
            log::info!("the shell cannot be told about the touchpad settings: {e}");
            Vec::new()
        }
        Err(_) => {
            log::warn!("the shell did not answer about the touchpad settings");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the shell answers, it goes by what the registry says for a setting nobody has changed.
    #[test]
    fn the_shell_confirms_what_is_in_the_registry() {
        let key = SystemTouchpadKey::FourFingerSlideEnabled;
        let name = super::super::system_touchpad::WindowsSystemTouchpad::registry_value(key);
        let path = super::super::system_touchpad::PRECISION_TOUCHPAD_KEY;
        let value = super::super::registry::read_dword(path, name).unwrap();
        let told = tell(&[(key, value), (SystemTouchpadKey::PanEnabled, Some(1))]);
        eprintln!("{name} is {value:?}; told: {told:?}");
        assert!(told.is_empty() || told == [key]);
        if let Some(v) = value.filter(|_| !told.is_empty()) {
            assert!(tell(&[(key, Some(v + 40))]).is_empty(), "a wrong value");
        }
    }
}
