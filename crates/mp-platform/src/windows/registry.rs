//! Registry values, per user (`HKEY_CURRENT_USER`) unless noted: `RegGetValueW`, `RegSetKeyValueW`,
//! `RegDeleteKeyValueW`. Used by autostart (the `Run` value) and the touchpad settings
//! (`PrecisionTouchPad` DWORDs), with a volatile key for what lasts until sign-out. A missing key or value reads as `None` and deletes as success.

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, REG_DWORD, REG_OPTION_VOLATILE, REG_SZ,
    RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

use crate::{Error, Result};

fn check(api: &'static str, status: WIN32_ERROR) -> Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(Error::Os {
            api,
            detail: windows::core::Error::from(status.to_hresult()).to_string(),
        })
    }
}

/// A DWORD value, or `None` when the key or value does not exist.
pub fn read_dword(subkey: &str, name: &str) -> Result<Option<u32>> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: owned strings and an out buffer of the size passed.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check("RegGetValueW", status).map(|()| Some(value))
}

/// Writes a DWORD value, creating the key when needed.
pub fn write_dword(subkey: &str, name: &str, value: u32) -> Result<()> {
    // SAFETY: owned strings and a 4-byte value.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            REG_DWORD.0,
            Some((&value as *const u32).cast()),
            std::mem::size_of::<u32>() as u32,
        )
    };
    check("RegSetKeyValueW", status)
}

/// A string value, or `None` when the key or value does not exist.
pub fn read_string(subkey: &str, name: &str) -> Result<Option<String>> {
    read_string_in(HKEY_CURRENT_USER, subkey, name)
}

/// A string value of the machine (`HKEY_LOCAL_MACHINE`), or `None` when it does not exist.
pub fn read_machine_string(subkey: &str, name: &str) -> Result<Option<String>> {
    read_string_in(HKEY_LOCAL_MACHINE, subkey, name)
}

fn read_string_in(root: HKEY, subkey: &str, name: &str) -> Result<Option<String>> {
    let (sub, value) = (HSTRING::from(subkey), HSTRING::from(name));
    let mut size = 0u32;
    // SAFETY: a size query (no buffer).
    let status = unsafe {
        RegGetValueW(
            root,
            &sub,
            &value,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check("RegGetValueW", status)?;
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds `size` bytes.
    let status = unsafe {
        RegGetValueW(
            root,
            &sub,
            &value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check("RegGetValueW", status)?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(Some(String::from_utf16_lossy(&buf[..end])))
}

/// Writes a string value, creating the key when needed.
pub fn write_string(subkey: &str, name: &str, value: &str) -> Result<()> {
    let data: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    // SAFETY: owned strings and a NUL-terminated UTF-16 buffer of the byte size passed.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        )
    };
    check("RegSetKeyValueW", status)
}

/// A binary value, or `None` when the key or value does not exist.
pub fn read_binary(subkey: &str, name: &str) -> Result<Option<Vec<u8>>> {
    let (sub, value) = (HSTRING::from(subkey), HSTRING::from(name));
    // Room for 64 desktops; one that needs more is an error.
    let mut buf = vec![0u8; 1024];
    let mut size = buf.len() as u32;
    // SAFETY: owned strings, and `buf` holds `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &sub,
            &value,
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check("RegGetValueW", status)?;
    buf.truncate(size as usize);
    Ok(Some(buf))
}

/// Creates `subkey` so that it lasts until the user signs out, when Windows unloads the user's
/// registry. A key that is there already stays as it is. Its parent must exist, or that would be
/// volatile too.
pub fn create_volatile(subkey: &str) -> Result<()> {
    let mut key = HKEY::default();
    // SAFETY: an owned string and a valid out pointer; no class and default security.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            None,
            PCWSTR::null(),
            REG_OPTION_VOLATILE,
            KEY_QUERY_VALUE,
            None,
            &mut key,
            None,
        )
    };
    check("RegCreateKeyExW", status)?;
    // SAFETY: the key opened above, closed once.
    let _ = unsafe { RegCloseKey(key) };
    Ok(())
}

/// Deletes a value; a missing key or value is success.
pub fn delete_value(subkey: &str, name: &str) -> Result<()> {
    // SAFETY: owned strings.
    let status = unsafe {
        RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check("RegDeleteKeyValueW", status)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch key of this test process, removed at the end.
    const KEY: &str = r"Software\MacPadify-test";

    #[test]
    fn values_round_trip_and_missing_values_read_as_none() {
        let name = format!("t{}", std::process::id());
        assert_eq!(read_dword(KEY, &name).unwrap(), None);
        write_dword(KEY, &name, 7).unwrap();
        assert_eq!(read_dword(KEY, &name).unwrap(), Some(7));
        delete_value(KEY, &name).unwrap();
        delete_value(KEY, &name).unwrap(); // already gone: still fine
        assert_eq!(read_dword(KEY, &name).unwrap(), None);

        let s = format!("s{}", std::process::id());
        write_string(
            KEY,
            &s,
            r#""C:\Path With Space\macpadify.exe" --background"#,
        )
        .unwrap();
        assert_eq!(
            read_string(KEY, &s).unwrap().as_deref(),
            Some(r#""C:\Path With Space\macpadify.exe" --background"#)
        );
        delete_value(KEY, &s).unwrap();
        assert_eq!(read_string(KEY, &s).unwrap(), None);
        assert_eq!(
            read_dword(r"Software\MacPadify-missing-key", "x").unwrap(),
            None
        );
    }
}
