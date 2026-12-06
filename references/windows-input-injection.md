# Windows input injection and suppression

How MacPadify produces mouse/keyboard events, and how it can stop Windows' own touchpad
events from reaching applications.

Sources (checked 2026-12-06):
- `SendInput`: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput
- `MOUSEINPUT`: https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-mouseinput
- `LowLevelMouseProc`: https://learn.microsoft.com/en-us/windows/win32/winmsg/lowlevelmouseproc
- `MSLLHOOKSTRUCT`: https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-msllhookstruct
- `SystemParametersInfoW` (mouse speed, swap buttons): https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-systemparametersinfow

## 1. `SendInput`

- Mouse movement is either **relative** (`MOUSEEVENTF_MOVE`) or **absolute**
  (`MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE`, coordinates normalised to 0‥65535, add
  `MOUSEEVENTF_VIRTUALDESK` to map onto the whole multi-monitor desktop).
- Relative motion is **subject to the user's mouse speed and "Enhance pointer precision"
  acceleration** (documented in the `MOUSEINPUT` remarks). So the same injected delta moves the
  cursor a different distance on different machines. ThreeFingerDragOnWindows injects relative
  moves and therefore stacks its own acceleration on top of Windows'. Options for MacPadify:
  absolute moves computed from the current cursor position, or relative moves with Windows'
  curve accounted for. **VERIFY** which gives the smoother drag on hardware
  (`docs/WINDOWS_INTEGRATION.md` §2).
- Deltas are integers. Carry the fractional remainder between frames or slow motion is lost.
- Buttons: `LEFTDOWN/UP` (0x0002/0x0004), `RIGHTDOWN/UP` (0x0008/0x0010),
  `MIDDLEDOWN/UP` (0x0020/0x0040). Injected buttons are *physical*: when the user swapped
  buttons (`GetSystemMetrics(SM_SWAPBUTTON)` ≠ 0) a logical primary click must be sent as
  `RIGHTDOWN/UP`. Remember which physical button went down and release that one, even if the
  swap setting changes mid-drag.
- Wheel: `MOUSEEVENTF_WHEEL` / `MOUSEEVENTF_HWHEEL` with `mouseData` in multiples of
  `WHEEL_DELTA` = 120 per notch; smaller values are allowed and give smooth scrolling in
  apps that support high-resolution wheels.
- Keyboard: `INPUT_KEYBOARD`; arrow keys, Insert/Delete/Home/End/PageUp/PageDown and the Win
  keys need `KEYEVENTF_EXTENDEDKEY`. Send modifier downs, key, then ups in reverse order, in one
  `SendInput` call so other input cannot interleave.
- `dwExtraInfo` is passed through to hooks; MacPadify tags its own events with
  `MACPADIFY_SIGNATURE` so its hook can recognise them.
- **UIPI:** injection into a window of a higher integrity level (an elevated app) is blocked,
  and *neither the return value nor `GetLastError` indicates it*. A non-elevated MacPadify
  silently does nothing over Task Manager, elevated terminals, installers, etc. See
  [windows-startup-and-elevation.md](windows-startup-and-elevation.md).
- Stuck-button risk: if the process dies between a button-down and its button-up, the button
  stays logically pressed until the next real click. Always release on shutdown, engine reset,
  device removal, session lock and suspend.

## 2. Low-level mouse hook (`WH_MOUSE_LL`)

Used only when MacPadify replaces a Windows behaviour (its own pointer or scroll engine,
bottom-left secondary click) and must swallow the event Windows generated.

- The callback runs on the installing thread, which must pump messages. Returning non-zero
  without calling the next hook swallows the event.
- `MSLLHOOKSTRUCT.flags`: `LLMHF_INJECTED` (0x01) marks injected events;
  `LLMHF_LOWER_IL_INJECTED` (0x02) marks events injected by a lower-integrity process.
  `dwExtraInfo` carries the injector's tag.
- Timeout: if the callback takes longer than `LowLevelHooksTimeout`, Windows skips it; on
  Windows 7 and later a hook that times out is **silently removed** (no notification). Since
  Windows 10 1709 the timeout is capped at 1000 ms. Keep the callback to a lookup, detect
  removal (no callbacks while raw input says the touchpad moves) and re-install.
- A hook sees the touchpad's mouse events but not which device produced them. MacPadify
  correlates by time with the last raw-input report. **VERIFY** the correlation window
  (`docs/WINDOWS_INTEGRATION.md` §3).
- A non-elevated hook does not see input destined for elevated windows (same UIPI rule).
