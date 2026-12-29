# MacPadify — Windows Integration

All code here lives in `crates/mp-platform/src/windows/`. Items marked **VERIFY** must be
confirmed on real hardware before relying on them (written on macOS without a Windows box).

## 1. Raw input (`windows/rawinput.rs`) — `InputSource`

- Message-only window (`CreateWindowExW` with `HWND_MESSAGE`) on a dedicated thread.
- `RegisterRawInputDevices` with `usUsagePage=0x0D, usUsage=0x05` (Precision Touchpad),
  `dwFlags = RIDEV_INPUTSINK | RIDEV_DEVNOTIFY` (0x0100 | 0x2000), so input arrives while
  another window has focus and we get `WM_INPUT_DEVICE_CHANGE`.
- `WM_INPUT`: `GetRawInputData(RID_INPUT)` → `RAWINPUT.hid` (`dwSizeHid`, `dwCount`).
- Per device (cached on first sight / device-change): `GetRawInputDeviceInfoW` for
  `RIDI_DEVICENAME`, `RIDI_DEVICEINFO` (vid/pid), `RIDI_PREPARSEDDATA`; `HidP_GetCaps`,
  `HidP_GetValueCaps`, `HidP_GetButtonCaps`. Cache in `HidLayout`:
  - link collections that contain finger usages,
  - for X (0x01/0x30) and Y (0x01/0x31): `LogicalMin/Max`, `PhysicalMin/Max`, `Units`,
    `UnitsExp` ⇒ mm per logical unit,
  - optional Width (0x0D/0x48), Height (0x0D/0x49).
- Per report, per link collection: `HidP_GetUsageValue` for Contact ID (0x0D/0x51), X, Y,
  Width, Height; `HidP_GetUsages` for buttons Tip Switch (0x0D/0x42) and Confidence
  (0x0D/0x47); collection 0 values Scan Time (0x0D/0x56), Contact Count (0x0D/0x54), and
  Button 1 (0x09/0x01) for the physical click.
  The reference read none of the button usages — we need them for lifts, palms and clicks.
- Reuse buffers (no per-report allocation). Output: `mp_core::RawReport`.
- Split: `crate::hid` (portable, tested everywhere) turns the value and button caps into a
  `Layout` (finger slots, axes in mm, frame-value link collections) and counts valid slots per
  report (`SlotCounter`, hybrid frames included); `windows/rawinput.rs` does the Win32 calls.
  A pad without a usable physical range is assumed to be 100 × 65 mm (`size_is_guess`).
- The thread runs on the shared `windows/window_thread.rs` helper (hidden window + message
  loop, closed and joined when the handle drops), which the tray, hotkeys and hook reuse.

## 2. Output (`windows/sendinput.rs`) — `OutputSink`

- `SendInput` with `INPUT_MOUSE`: `MOUSEEVENTF_MOVE` (relative), buttons, `MOUSEEVENTF_WHEEL`/
  `HWHEEL` (hi-res deltas allowed).
- Keyboard chords: `INPUT_KEYBOARD` sequences, modifiers down → key → reverse up; set
  `KEYEVENTF_EXTENDEDKEY` for arrows/Win; tag every injected event with
  `dwExtraInfo = MACPADIFY_SIGNATURE (0x4D50_6679)` so our own hook ignores it.
- Swapped buttons: `GetSystemMetrics(SM_SWAPBUTTON)` resolves logical → physical.
- Relative moves are affected by "Enhance pointer precision" and the pointer speed setting.
  **VERIFY**: whether to send absolute moves (`MOUSEEVENTF_ABSOLUTE|VIRTUALDESK`) computed
  from `GetCursorPos` to make drag speed independent of the user's mouse settings.
- `release_all()`: emit up for every button we hold down; release held modifiers.

### Key presses during the release delay (`windows/keys.rs`) — `KeyWatch`

Apps ignore Ctrl+C while a mouse button is held, so a key press ends a drag's release delay.
`GetAsyncKeyState` is read every 10 ms, only during that delay, and compared with a snapshot taken
when it began. No keyboard hook or keyboard Raw Input is installed, and which key it was is neither
kept nor logged. Tab, Shift, Alt, Escape and the Windows keys do not count: they are used to reach a
drop target.

## 3. Suppressor (`windows/hook.rs`) — `WH_MOUSE_LL`

Only installed when a policy needs it (pointer_engine=macpadify, scroll_engine=macpadify,
secondary_click=bottom_left). Dedicated thread with its own message loop. Callback must
return in < 1 ms (Windows' `LowLevelHooksTimeout` silently removes slow hooks; re-install on
detect). Decision = lookup in an atomic `SuppressPolicy` snapshot + "is this from the
touchpad?" (not `LLMHF_INJECTED`, correlated with the last raw-input timestamp ±30 ms).
**VERIFY** correlation accuracy on hardware.

## 4. System touchpad settings (`windows/system_touchpad.rs`) — `SystemTouchpad`

Two mechanisms:
1. `SystemParametersInfoW(SPI_GETTOUCHPADPARAMETERS = 0x00AE / SPI_SETTOUCHPADPARAMETERS =
   0x00AF, TOUCHPAD_PARAMETERS)` — Windows 11 24H2+ (Microsoft's documented minimum;
   `references/windows-touchpad-settings.md`). Covers: touchpad present/enabled,
   `tapEnabled`, `tapAndDragEnabled`, `twoFingerTapEnabled`,
   `rightClickZoneEnabled`, `panEnabled`, `zoomEnabled`, `scrollDirectionReversed`,
   `sensitivityLevel`, `cursorSpeed`, `allowActiveWhenMousePresent`, `feedbackSupported`,
   `clickForceSupported`, `feedbackEnabled`, `feedbackIntensity`, `clickForceSensitivity`.
   Capability flags drive `CAP` rows in the UI.
2. Registry `HKCU\Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad` DWORDs for
   what SPI does not cover: `ThreeFingerSlideEnabled`, `ThreeFingerTapEnabled`,
   `FourFingerSlideEnabled`, `FourFingerTapEnabled` (and fallbacks for pre-24H2:
   `TapsEnabled`, `TwoFingerTapEnabled`, `PanEnabled`, `ZoomEnabled`, `ScrollDirection`,
   `RightClickZoneEnabled`, `TapAndDrag`, `CursorSpeed`, `AAPThreshold`, `LeaveOnWithMouse`).
   **VERIFY**: which registry changes take effect live vs after sign-out; if not live,
   broadcast `WM_SETTINGCHANGE` and, failing that, show "Takes effect after sign-out".
   **VERIFY** exact value semantics of `*FingerSlideEnabled` (0 = nothing, other values map
   to Windows' own swipe presets).

`SystemPlan` (computed in `mp-config::system_plan`) = desired value per key. Agent stores
originals in `%APPDATA%\MacPadify\windows-originals.toml` the first time it changes a key,
and restores from there. An original is either the key's value or "absent" (the key had no
value, so restore deletes it). The file is version 2 (`version = 2`, `absent = [...]`,
`[values]`); a file without `version` is version 1 (values only) and still loads.

- A key that leaves the plan (MacPadify turned off, or `manage_windows_gestures` turned off)
  goes back to its original and leaves the file, when `restore_windows_gestures_on_exit` is
  on. With it off, the key stays as MacPadify set it and the original stays recorded.
- Restore returns an error on failure. `--restore-windows` and `--uninstall` then exit 1 with
  a message; a failed read or write keeps the file for a retry (a damaged file is handled
  below). `--uninstall` still removes autostart first.
- A damaged or unreadable file is never overwritten and no Windows setting changes (fail
  closed). A damaged file is moved to `windows-originals.corrupt.toml`, so it is not kept for a
  retry: `--restore-windows` then fails and its message names that file. The user checks the
  Windows touchpad settings by hand (the moved file lists the values MacPadify had saved),
  then deletes it. Settings windows get an error on connect that names the same file. An
  unreadable file is kept, and `--restore-windows` can run again once the cause is fixed.

## 5. Gesture ownership (who switches what off)

| MacPadify owns | Windows setting forced |
|---|---|
| 3-finger drag or any 3-finger swipe bound (global, or in an app rule that can match and is not `disable_all`; SETTINGS_SPEC §9 rule 3) | ThreeFingerSlide = off |
| any 4-finger swipe bound (same scope) | FourFingerSlide = off |
| 3-finger tap (look up) | ThreeFingerTap = off |
| 4-finger tap bound (same scope) | FourFingerTap = off |
| scroll_engine=macpadify | pan = off |
| scroll_engine=macpadify and zoom_in_out, once `ENGINE_PINCH_READY` is set (until ROADMAP P5, Windows keeps pinch) | ZoomEnabled = off (the engine's `Pinch` owns pinch) |
| secondary_click=bottom_left | rightClickZone = off |
| dragging.style=double_tap* | tapAndDrag = on (OS does it) |
| dragging.style=three_finger | tapAndDrag = off (reference README asks users to do this manually) |

## 6. Privileges (`windows/elevation.rs`, `windows/autostart.rs`)

- UIPI: a non-elevated process cannot `SendInput` into elevated windows. Option "Work with
  administrator apps" → create Task Scheduler task `\MacPadify\Logon` (`RunLevel=Highest`,
  `LogonTrigger`, `InteractiveToken`, no time limit, run on battery) via `ITaskService` COM;
  relaunch through it (`schtasks /run` equivalent `IRegisteredTask::Run`) to avoid UAC each
  login. Non-elevated autostart = `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
  value `MacPadify` = `"<current exe path>" --background`; the task runs the same command.
- Portable exe: `Autostart::mode()` reports `Off` when the Run value or task action points at
  a different path, so the agent re-registers with the current one at startup.
  `macpadify --uninstall` removes both mechanisms.
- Toggling elevation requires one UAC prompt: `ShellExecuteExW(lpVerb="runas")` of
  `macpadify.exe --apply-elevation=on|off` (replaces the reference's separate
  Elevator exe and StartupAction-in-settings-file handoff).
- Status: the task is created from task XML with `schtasks.exe /Create /XML` (and started with
  `schtasks /Run`) rather than `ITaskService`; `--apply-elevation` asks the running agent to
  quit, switches the mode and starts the agent again (through the task when on, through
  `explorer.exe` when off, so it runs unelevated). **VERIFY** on hardware, including a standard
  user who elevates with an administrator's credentials (the task would then name the
  administrator's SID).
- Future: `uiAccess=true` manifest + Authenticode + install under Program Files. That is an
  optional *installed* edition; the portable exe never needs it.

## 7. Single instance & activation (`windows/instance.rs`)

Named mutex `Local\MacPadify.Agent.<SID>`, held for the agent's lifetime (the handle lives in
`App`). `ERROR_ALREADY_EXISTS`, or `ERROR_ACCESS_DENIED` (the mutex belongs to an
elevated agent), means another agent runs. A second launch sends `OpenSettings` over the pipe and exits; the agent focuses the open
settings window (`AgentToUi::Activate`) or starts `macpadify.exe --settings`. If the new instance
is elevated and the old one is not, it asks the old one to `Quit` (IPC) and takes over
(reference behaviour, minus process killing). The same take-over is used by `--uninstall`,
`--restore-windows` and crash restarts (`--restarts=n` waits up to 5 s for the mutex).

Focus: Windows lets the settings window, a background process, come to the front only when the
process the user is working with hands its right over. The agent (after a tray click) and a
second launch (just started by the user) call `AllowSetForegroundWindow(ASFW_ANY)` before
asking the window to show itself or starting one (`mp_platform::allow_foreground_handoff`).
The window then un-minimises itself and shows. **VERIFY**: Open Settings from the tray with the
window minimised, and behind another app, brings it to the front.

## 8. Misc

- Foreground app: `GetForegroundWindow` → `GetWindowThreadProcessId` →
  `QueryFullProcessImageNameW`; cached per HWND for 250 ms.
- DPI: per-monitor v2 manifest; `MonitorFromPoint(GetCursorPos)` + `GetDpiForMonitor`.
- Tray: `Shell_NotifyIconW` + `TrackPopupMenu`, re-add on `TaskbarCreated` message. The same
  hidden window reports lock/unlock (`WTSRegisterSessionNotification`), suspend/resume
  (`WM_POWERBROADCAST`) and sign-out (`WM_ENDSESSION`, answered only after the agent's
  shutdown has restored Windows settings), all as `TrayCommand`s (`windows/tray.rs`).
- Build:
  - `windows` crate (version pinned in the workspace);
  - the manifest (asInvoker, PerMonitorV2, long paths, UTF-8) is embedded by `embed-manifest`
    in `crates/macpadify/build.rs`. It needs no `rc.exe`, so cross-checks from macOS cover it;
  - static CRT via `.cargo/config.toml`, so no VC++ redistributable is needed;
  - targets `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc`. Many touchpad laptops
    are ARM64, and the software renderer avoids their weak OpenGL drivers;
  - icon and version info need `rc.exe` and are added on Windows CI [P6].
- SmartScreen: an unsigned download warns on first run; Authenticode signing is P6.

## 9. IPC pipe (`windows/pipe.rs`)

- Name `\\.\pipe\MacPadify-<user SID>-<session id>`: pipe names are machine-wide, so the session
  id keeps two sign-ins of one user apart (RDP, fast user switching).
- `PIPE_REJECT_REMOTE_CLIENTS`; at most 4 instances; byte mode.
- Security descriptor `D:P(A;;GA;;;<SID>)(A;;GA;;;SY)S:(ML;;NW;;;ME)`. Without the explicit
  medium label, a pipe created by an elevated agent gets a high label, and the normal-user
  settings window can't write to it. **VERIFY** on hardware with "Work with administrator apps".
- Client side is plain `std::fs::OpenOptions` on the pipe path (+ `WaitNamedPipeW` when busy).

## 10. Performance (`windows/perf.rs`)

- `SetProcessInformation(ProcessPowerThrottling)` with `EXECUTION_SPEED |
  IGNORE_TIMER_RESOLUTION` cleared: Windows 11 otherwise treats a windowless background process
  as EcoQoS (efficiency cores, coalesced timers) and gestures lag. **VERIFY** the latency
  difference on a hybrid-core laptop.
- `THREAD_PRIORITY_ABOVE_NORMAL` on input, engine and output threads (not time-critical: the
  work per report is microseconds).
- `timeBeginPeriod(1)` only while the engine has a deadline closer than 20 ms; balanced
  `timeEndPeriod(1)` when idle, so the system's timer resolution is not kept high.
- `SendInput` gets one call per command batch; the input thread reuses its buffers.
