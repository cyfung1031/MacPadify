//! A simulated touch screen, for one swipe (`super::desktop_swipe`).
//!
//! Windows 11 leaves one `RawInputManager` handle in the process for every such device, and
//! `DestroySyntheticPointerDevice` does not close it (measured on 25H2: 30 devices, 30 handles). One a
//! swipe adds up, so it is closed here: the one handle of that kind that came with the device, if it is
//! still there after the device is gone.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};

use windows::core::PCWSTR;
use windows::Wdk::Foundation::{NtQueryObject, ObjectTypeInformation};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessHandleInformation};
use windows::Win32::Foundation::{CloseHandle, HANDLE, UNICODE_STRING};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_NONE,
};
use windows::Win32::UI::WindowsAndMessaging::PT_TOUCH;

use super::token::os_error;
use crate::Result;

const LEFT_BEHIND: &str = "RawInputManager";

/// Removed when dropped, and its touches with it.
pub(super) struct TouchDevice {
    device: HSYNTHETICPOINTERDEVICE,
    /// The handle that came with it.
    extra: Option<isize>,
}

impl TouchDevice {
    pub fn new(touches: u32) -> Result<TouchDevice> {
        let before = managers();
        // SAFETY: plain call; the device is destroyed once, in `drop`.
        let device =
            unsafe { CreateSyntheticPointerDevice(PT_TOUCH, touches, POINTER_FEEDBACK_NONE) }
                .map_err(|e| os_error("CreateSyntheticPointerDevice", &e))?;
        let extra = before.zip(managers()).and_then(|(before, after)| {
            let mut new = after.into_iter().filter(|h| !before.contains(h));
            // Two at once, and nobody can tell which is whose.
            new.next().filter(|_| new.next().is_none())
        });
        Ok(TouchDevice { device, extra })
    }

    pub fn handle(&self) -> HSYNTHETICPOINTERDEVICE {
        self.device
    }
}

impl Drop for TouchDevice {
    fn drop(&mut self) {
        // SAFETY: created in `new`, destroyed once.
        unsafe { DestroySyntheticPointerDevice(self.device) };
        let Some(extra) = self.extra else { return };
        // A Windows that closes it by itself needs no help.
        if managers().is_some_and(|now| now.contains(&extra)) {
            // SAFETY: a handle of this process that came with the device, which is gone.
            let _ = unsafe { CloseHandle(HANDLE(extra as *mut c_void)) };
        }
    }
}

/// `PROCESS_HANDLE_TABLE_ENTRY_INFO`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    handle: isize,
    handle_count: usize,
    pointer_count: usize,
    access: u32,
    kind: u32,
    attributes: u32,
    reserved: u32,
}

/// The `RawInputManager` handles of this process; `None` if Windows does not say.
fn managers() -> Option<Vec<isize>> {
    // Two words come first: how many, and a reserved one. usize, for the alignment of `Entry`.
    const HEAD: usize = 2;
    let mut buf = vec![0usize; 8 * 1024];
    loop {
        let bytes = u32::try_from(buf.len() * size_of::<usize>()).ok()?;
        let mut needed = 0u32;
        // SAFETY: `buf` holds `bytes` bytes, and `needed` is an out value.
        let status = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                ProcessHandleInformation,
                buf.as_mut_ptr().cast(),
                bytes,
                &mut needed,
            )
        };
        if status.is_ok() {
            break;
        }
        if needed <= bytes {
            return None;
        }
        // Room for what other threads open meanwhile.
        buf.resize(needed as usize / size_of::<usize>() + 1024, 0);
    }
    let room = (buf.len() - HEAD) * size_of::<usize>() / size_of::<Entry>();
    let count = buf[0].min(room);
    // SAFETY: Windows wrote `count` entries after the head; they lie inside `buf`, are aligned like
    // usize, and every bit pattern is an `Entry`.
    let entries =
        unsafe { std::slice::from_raw_parts(buf.as_ptr().add(HEAD).cast::<Entry>(), count) };
    let mut kind = None;
    let mut found = Vec::new();
    for e in entries {
        // Every kind has a number, so its name is asked for only until it is known.
        if kind.map_or_else(|| is_manager(e.handle), |k| k == e.kind) {
            kind = Some(e.kind);
            found.push(e.handle);
        }
    }
    Some(found)
}

fn is_manager(handle: isize) -> bool {
    // `PUBLIC_OBJECT_TYPE_INFORMATION`: it starts with the name, whose text follows in the same buffer.
    let mut buf = [0usize; 256];
    // SAFETY: `buf` is as large as the size passed. A handle that was closed meanwhile is an error.
    let status = unsafe {
        NtQueryObject(
            Some(HANDLE(handle as *mut c_void)),
            ObjectTypeInformation,
            Some(buf.as_mut_ptr().cast()),
            size_of_val(&buf) as u32,
            None,
        )
    };
    if status.is_err() {
        return false;
    }
    const { assert!(offset_of!(UNICODE_STRING, Length) == 0) };
    // SAFETY: Windows wrote a UNICODE_STRING at the start of the aligned buffer.
    let name = unsafe { &*buf.as_ptr().cast::<UNICODE_STRING>() };
    if name.Buffer.is_null() {
        return false;
    }
    // SAFETY: the text lies in `buf` and is `Length` bytes long.
    let text = unsafe {
        std::slice::from_raw_parts(PCWSTR(name.Buffer.0).as_ptr(), name.Length as usize / 2)
    };
    text.iter().copied().eq(LEFT_BEHIND.encode_utf16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_devices_leave_no_handles_behind() {
        // Windows Server may have no touch devices.
        let Ok(first) = TouchDevice::new(4) else {
            return;
        };
        drop(first);
        let before = managers().expect("Windows lists the handles");
        for _ in 0..10 {
            drop(TouchDevice::new(4).expect("a touch device"));
        }
        assert_eq!(managers().expect("a list").len(), before.len());
    }
}
