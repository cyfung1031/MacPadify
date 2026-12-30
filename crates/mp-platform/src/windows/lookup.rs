//! Look up: finds the word under the pointer through UI Automation and shows its definition
//! in a small window (`lookup_popup.rs`). docs/WINDOWS_INTEGRATION.md §2.
//!
//! The selection, the clipboard and the keyboard are left alone, so a look-up cannot change
//! anything in the app. The app answers UI Automation in its own time and may hang, so this runs
//! on a thread of its own, one look-up at a time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::core::Result as WinResult;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern, TextUnit_Word,
    UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use super::lookup_popup;
use super::token::os_error;
use crate::{Error, Result};

/// How far up the element tree a text container is looked for.
const MAX_PARENTS: usize = 6;
/// Text read at most, in UTF-16 units. A word is far shorter.
const MAX_TEXT: i32 = 100;

/// How a look-up waits for the window of the one before to close.
const TRIES: u32 = 20;
const TRY_AGAIN: Duration = Duration::from_millis(10);

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Lets the next look-up start, also when this one panicked.
struct Done;

impl Drop for Done {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

/// Starts looking up the word under the pointer. Returns at once.
pub fn look_up() -> Result<()> {
    let mut at = POINT::default();
    // SAFETY: a valid out pointer.
    unsafe { GetCursorPos(&mut at) }.map_err(|e| os_error("GetCursorPos", &e))?;
    // A word looked up before is still shown: this one takes its place.
    lookup_popup::close();
    std::thread::Builder::new()
        .name("look-up".into())
        .spawn(move || {
            let mut tries = 0;
            while RUNNING.swap(true, Ordering::AcqRel) {
                if tries == TRIES {
                    log::info!("look up: the previous one is still waiting for its app");
                    return;
                }
                tries += 1;
                std::thread::sleep(TRY_AGAIN);
            }
            let _done = Done;
            // The text itself is the user's; it is never logged.
            let Some(term) = text_at(at).and_then(|t| crate::lookup::term(&t)) else {
                log::info!("look up: no word under the pointer");
                return;
            };
            if let Err(e) = lookup_popup::show(at, term, lookup_popup::ask) {
                log::warn!("look up: {e}");
            }
        })
        .map(drop)
        .map_err(|e| Error::Os {
            api: "look-up thread",
            detail: e.to_string(),
        })
}

/// The API that failed. The full message would contain the address, and with it the word.
pub(super) fn error_kind(e: &Error) -> &'static str {
    match e {
        Error::Os { api, .. } => api,
        _ => "unsupported",
    }
}

/// The word at `at` (screen pixels), or the short label of the element there.
fn text_at(at: POINT) -> Option<String> {
    // SAFETY: COM is initialized on this thread and uninitialized once every interface is gone:
    // `find` drops its own before it returns.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .inspect_err(|e| log::warn!("look up: COM: {e}"))
        .ok()?;
    let found = find(at)
        .inspect_err(|e| log::info!("look up: UI Automation: {e}"))
        .ok()
        .flatten();
    // SAFETY: balances the successful call above, on the same thread.
    unsafe { CoUninitialize() };
    found
}

fn find(at: POINT) -> WinResult<Option<String>> {
    // SAFETY: COM is initialized on this thread (`text_at`). Every interface is a local, and the
    // calls take only values and references to live interfaces.
    unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let element = automation.ElementFromPoint(at)?;
        let walker = automation.ControlViewWalker()?;
        let mut next = Some(element.clone());
        for _ in 0..=MAX_PARENTS {
            let Some(e) = next else { break };
            if let Some(word) = word_in(&e, at) {
                return Ok(Some(word));
            }
            next = walker.GetParentElement(&e).ok();
        }
        // Buttons, icons and plain labels have a name but no text to point into.
        Ok(element.CurrentName().ok().and_then(|n| n.try_into().ok()))
    }
}

/// The word of `element`'s text at `at`, if it has text there.
///
/// # Safety
/// COM is initialized on this thread.
unsafe fn word_in(element: &IUIAutomationElement, at: POINT) -> Option<String> {
    // SAFETY: a live interface; an element without the pattern gives an error.
    unsafe {
        let text: IUIAutomationTextPattern = element.GetCurrentPatternAs(UIA_TextPatternId).ok()?;
        let range = text.RangeFromPoint(at).ok()?;
        range.ExpandToEnclosingUnit(TextUnit_Word).ok()?;
        let word = String::try_from(range.GetText(MAX_TEXT).ok()?).ok()?;
        (!word.trim().is_empty()).then_some(word)
    }
}
