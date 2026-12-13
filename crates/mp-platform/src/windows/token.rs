//! The current user's identity: SID string, session id and token elevation, plus the
//! conversion from `windows::core::Error` to [`crate::Error`] shared by the other modules.
//! `OpenProcessToken` + `GetTokenInformation(TokenUser | TokenElevation)`,
//! `ConvertSidToStringSidW`, `ProcessIdToSessionId`.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TokenUser, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};

use crate::{Error, Result};

/// Wraps a failed Win32 call as [`Error::Os`].
pub(crate) fn os_error(api: &'static str, e: &windows::core::Error) -> Error {
    Error::Os {
        api,
        detail: e.to_string(),
    }
}

/// This process's access token, closed on drop.
struct Token(HANDLE);

impl Token {
    fn current() -> Result<Token> {
        let mut handle = HANDLE::default();
        // SAFETY: the pseudo-handle from GetCurrentProcess needs no closing, and `handle` is a
        // valid out pointer for the duration of the call.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) }
            .map_err(|e| os_error("OpenProcessToken", &e))?;
        Ok(Token(handle))
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from OpenProcessToken and is closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The user's SID as a string (`S-1-5-21-…`), looked up once per process.
pub fn user_sid() -> Result<&'static str> {
    static SID: OnceLock<String> = OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid);
    }
    let sid = query_user_sid()?;
    Ok(SID.get_or_init(|| sid))
}

fn query_user_sid() -> Result<String> {
    let token = Token::current()?;
    let mut len = 0u32;
    // SAFETY: a size query: no buffer, `len` receives the size. It fails with
    // ERROR_INSUFFICIENT_BUFFER by design, so the result is ignored.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut len) };
    // u64 elements keep the buffer aligned for TOKEN_USER and the SID that follows it.
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    // SAFETY: `buf` holds at least `len` bytes, as the size query asked for.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            len,
            &mut len,
        )
    }
    .map_err(|e| os_error("GetTokenInformation", &e))?;
    // SAFETY: on success the buffer starts with a TOKEN_USER whose SID points into `buf`,
    // which lives until the end of this function.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    let mut text = PWSTR::null();
    // SAFETY: the SID is valid (see above); `text` receives a LocalAlloc'd string that is
    // freed below after it is copied.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) }
        .map_err(|e| os_error("ConvertSidToStringSidW", &e))?;
    // SAFETY: `text` is a NUL-terminated UTF-16 string from ConvertSidToStringSidW.
    let sid = unsafe { text.to_string() };
    // SAFETY: frees the string allocated by ConvertSidToStringSidW, once.
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    sid.map_err(|e| Error::Os {
        api: "ConvertSidToStringSidW",
        detail: e.to_string(),
    })
}

/// The Remote Desktop session this process runs in.
pub fn session_id() -> Result<u32> {
    let mut id = 0u32;
    // SAFETY: `id` is a valid out pointer for the duration of the call.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) }
        .map_err(|e| os_error("ProcessIdToSessionId", &e))?;
    Ok(id)
}

/// This process runs elevated (an administrator token with UAC elevation). `false` when the
/// token cannot be read.
pub fn is_elevated() -> bool {
    let Ok(token) = Token::current() else {
        return false;
    };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    // SAFETY: `elevation` is a TOKEN_ELEVATION and the size passed matches it.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    ok.is_ok() && elevation.TokenIsElevated != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_sid_is_a_sid_string_and_is_cached() {
        let sid = user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert!(std::ptr::eq(sid, user_sid().unwrap()));
    }

    #[test]
    fn the_session_id_and_elevation_can_be_read() {
        session_id().unwrap();
        let _ = is_elevated();
    }
}
