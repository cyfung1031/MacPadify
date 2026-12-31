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
- A query that fails is not "not a touchpad" (`crate::probe`): it is repeated after 250 ms, doubling up
  to 30 s, driven by the device's own reports, and at once when Windows announces the device again.
  The settings window says that a touchpad cannot be read yet, and Windows keeps its gestures.
- When the source ends by itself, the agent releases what is held, gives Windows its gestures back while no
  touchpad can be heard, and starts it again after 1 s, doubling up to 60 s (`crate::backoff`).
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
- `release_all()`: emit up for every button we hold down; release held modifiers. It is owed until
  `SendInput` has taken it.
- The rules for held buttons and keys are portable (`crate::inject`) and tested everywhere;
  `windows/sendinput.rs` only builds `INPUT`s.

### Look up (`windows/lookup.rs`, `crate::lookup`)

Windows has no system dictionary. `SystemAction::LookUp` finds the word under the pointer through UI
Automation (`IUIAutomationTextPattern::RangeFromPoint`, expanded to a word; otherwise the element's own
short name) and shows its meanings in a small window beside it (`windows/lookup_popup.rs`), with a link
to a web search.
- The meanings come from `en.wiktionary.org/api/rest_v1/page/definition/<word>` (WinHTTP). If the word is not
  there, it is tried in lower case. They are in English, also for words of other languages.
- **The word leaves the computer**: it goes to Wiktionary, and only when the user makes the gesture. The link
  sends it to Bing. It is never logged. `bindings.look_up = none` or `look_up = off` turns this off.
- The window never takes the focus (`WS_EX_NOACTIVATE`), so it learns of clicks elsewhere and Esc from
  `GetAsyncKeyState`, every 30 ms while it is open. Another window in front closes it too.
- An app that does not offer its text to UI Automation has no word to look up.

### App Exposé (`windows/app_windows.rs`, `crate::tiles`)

`SystemAction::ShowAppWindows` shows the windows of the app in front, side by side, on its monitor.
- Same app: the same AppUserModelID, which tells Store apps and web apps apart, or else the same program.
- Windows: what Alt+Tab shows too, on this desktop, minimized ones included. `DwmRegisterThumbnail` keeps the
  pictures live. A minimized window may show only its frame or icon.
- A click, or the arrow keys and Enter, picks one. Esc, a click beside them, another window or the same
  gesture closes it. With Task View open, the gesture closes that.
- An app without windows gets Task View (`Win+Tab`).
- **VERIFY**: Windows lets a process take the foreground only after input of its own. An injected move of 0
  pixels is sent first. If Windows refuses, a click still works, but the keys go to the app.

### Desktops that follow the fingers (`windows/desktop_swipe.rs`, `crate::desktop_swipe`)

Windows 11 has the animation, but only for its own swipes. Its settings cannot tell a four-finger swipe from a
three-finger drag with a resting thumb, or from a thumb pinch, and know no app rules or other actions. So MacPadify
recognizes the swipe (GESTURE_ENGINE.md §4.2) and passes the movement on as the four-finger swipe on a touch screen
that Windows also has.
- `CreateSyntheticPointerDevice(PT_TOUCH)` for one swipe, removed after it, and `InjectSyntheticPointerInput` every
  8 ms. A thread of its own does this. No program sees the touches, and the pointer stays where it is.
- MacPadify decides at the end. To go, the touches move on by 0.15 of the screen's width in 4 frames; to stay, they
  go back to the start and rest there for 18 frames: Windows goes by the speed of the last tenth of a second or so.
- MacPadify does not end before a swipe in progress has gone back.
- `VirtualDesktops\CurrentVirtualDesktop` says whether it worked. If not after 0.4 s, and there is a desktop to go
  to, the shortcut is sent. If Windows does not say, it is not: a swipe must never count twice. If the desktop changed
  although the fingers went back, the shortcut returns to it.
- The shortcut alone is used on Windows 10, with Task View open, and when the touches cannot be made. It is sent
  once, as soon as the fingers have gone `advanced.swipe_min_distance_mm`.
- Task View has no such animation for anyone: Windows opens it in one go. MacPadify sends `Win+Tab` at that
  distance, and once more when the same fingers go back 6 mm.
- Side effects: windows get `WM_DEVICECHANGE`, and the pointer is hidden until it next moves.
- Windows leaves a `RawInputManager` handle in the process for each touch device. `touch_device.rs` closes that one
  after the device is gone.
- Measured on Windows 11 25H2 with a simulated touchpad (`e2e/touchpad.cpp`, TESTING.md §6). **VERIFY** on hardware,
  with several monitors, and with full-screen programs.

### Key presses during the release delay (`windows/keys.rs`) — `KeyWatch`

Apps ignore Ctrl+C while a mouse button is held, so a key press ends a drag's release delay.
`GetAsyncKeyState` is read every 10 ms, only during that delay, and compared with a snapshot taken
when it began. No keyboard hook or keyboard Raw Input is installed, and which key it was is never
logged: only one up/down bit per key stays in memory. A Ctrl that was down before the delay does not
end it, so Ctrl+drag still copies; the button is then released with the C, which the app may miss. Tab, Shift, Alt, Escape and the Windows keys do not count: they are used to reach a
drop target.

## 3. Suppressor (`windows/hook.rs`) — `WH_MOUSE_LL`

Only installed when a policy needs it (pointer_engine=macpadify, scroll_engine=macpadify,
secondary_click=bottom_left, dragging.style=double_tap_lock, or an action for the three-finger click).
Dedicated thread with its own message loop. Callback must return in < 1 ms. Decision = lookup in an
atomic `SuppressPolicy` snapshot + "is this from the touchpad?" (not `LLMHF_INJECTED`, correlated with
the last raw-input timestamp ±30 ms). **VERIFY** correlation accuracy on hardware.

- Clicks (`crate::click_gate`): after every report the engine thread publishes on which touchpads the next
  press belongs to a gesture (`claim`); the hook swallows a press only there, and always its release with it.
  Button events name no device, so a click is put down to the touchpad whose report just showed its button
  going down. When that report is still on the way and several touchpads report, the click is swallowed only
  if a gesture claims it on each of them: a stray extra click does less harm than one that is lost.
- What it holds back follows the settings in effect, not the saved ones: what is left to Windows (§5) passes.
- When the hook cannot be installed, the engine leaves those jobs to Windows and the rows say so
  (`warn-hook-missing`, SETTINGS_SPEC §9 rule 5). It is retried like every side effect.

Limits:
- A click of a *mouse* within 30 ms of a touchpad report, while three fingers rest on the pad or one in the
  click corner, is taken for the touchpad's and swallowed.
- Windows removes a hook that was too slow (`LowLevelHooksTimeout`) without telling anyone. Until the next
  change of the policy Windows then moves or scrolls as well.
- Input for the window of an administrator's program does not reach a hook of a normal process, and output
  does not reach the window: both need "Work with administrator apps" (§6).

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
   Every change broadcasts `WM_SETTINGCHANGE`. Windows 11 25H2 ignores that for the three- and four-finger
   ones: the shell goes by its own copy until the next sign-in. `windows/shell_settings.rs` tells it, as the
   Settings app does, through `IImmersiveSettingsCache`. That interface is not documented, so the shell is
   asked for the value afterwards. What it confirms is in effect. For the rest the rows say that a change may
   need a sign-out (`warn-windows-signout`), and the values are kept when the user signs out. **VERIFY** other
   Windows versions, and the settings before 24H2.
   Haptic values are written only for a touchpad that has the hardware; the capabilities are read again
   when touchpads change.
   `cursorSpeed` is 1 to 20: `tracking_speed × 20`, rounded, at least 1. The live adapter refuses a
   plan with any other value before it writes anything.
   **VERIFY** exact value semantics of `*FingerSlideEnabled` (0 = nothing, other values map
   to Windows' own swipe presets).

`SystemPlan` (computed in `mp-config::system_plan`) = desired value per key. Agent stores
originals in `%APPDATA%\MacPadify\windows-originals.toml` the first time it changes a key,
and restores from there. An original is either the key's value or "absent" (the key had no
value, so restore deletes it), together with where it was read. The file is version 4:
`version = 4`, `owner` (the SID of the account), `absent = [...]` (registry), `[registry]`, `[live]` (SPI)
and `[unknown]`. Every field but `owner` is always written. Version 3 (no `owner`), version 2 (`absent`, `[values]`) and files without `version` (values only) still load;
their values go to `[unknown]` and are restored to wherever the key lives then.

- Accounts can share a portable data folder, so a file is used and changed only by the account in `owner`.
  For another one no Windows touchpad setting is changed, and the window says why. A file without `owner`
  keeps none until a restore deletes it, because nobody can tell whose it is.
- Agents of two accounts can run at once. Every change locks `windows-originals.lock` (it stays, empty) until
  Windows and the file are written, and first reads the file again. If the file was deleted, this account's
  values are written again before anything changes. If that fails, no new setting is applied, but a restore
  goes ahead from memory. When the file is not the one this process knows, or a damaged one was moved aside
  since, nothing changes until MacPadify is started again, and an open settings window is told. A lock that
  is held for more than 2 s is a failure that is retried.
- A key is written and restored where its original was read, also when SPI comes or goes in between:
  a registry value MacPadify created is deleted from the registry even if SPI works by then. While
  that place is unavailable the operation fails, the original stays in the file, and it is retried.
- An empty file, a file that lists no value, and unknown or missing fields count as damage:
  MacPadify deletes the file when nothing is left to restore, so it never writes such a file.

- A key that leaves the plan (MacPadify turned off, or `manage_windows_gestures` turned off)
  goes back to its original and leaves the file, when `restore_windows_gestures_on_exit` is
  on. With it off, the key stays as MacPadify set it and the original stays recorded. While a group of
  features is left to Windows (SETTINGS_SPEC §1.1), a key that leaves the plan always goes back.
- Restore returns an error on failure. `--restore-windows` and `--uninstall` then exit 1 with
  a message; a failed read or write keeps the file for a retry (a damaged file is handled
  below). `--uninstall` still removes autostart first.
- Both commands refuse, before they open a log, to run as another account than the one signed in to the
  desktop session (`check_session_user` in `mp-agent/src/elevate.rs`; `WTSQuerySessionInformationW`), as
  "Run as administrator" with another account's password does. They would work on that account's registry
  and entry at sign-in, and with a portable data folder, which both accounts share, delete the user's saved
  originals. They exit 1 and change nothing. When either account cannot be told (SSH, a service, a failed
  query), the originals file decides (`check_owner` in `mp-agent/src/system.rs`): its `owner` must be this
  account, and a file without one in a portable data folder is not used either. `--restore-windows` then
  refuses. `--uninstall` leaves the file and still removes this account's autostart: another account's
  originals are no failure, but originals nobody can place make it exit 1 with a message.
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
| 3-finger tap with an action that does something: `look_up` when Look up is on that tap, or `tap_three` (same scope). The default Look up does (§2) | ThreeFingerTap = off |
| 4-finger tap bound (same scope) | FourFingerTap = off |
| scroll_engine=macpadify | pan = off |
| pinch_engine=macpadify and zoom_in_out | ZoomEnabled = off (the engine's `Pinch` owns pinch) |
| secondary_click=bottom_left | rightClickZone = off, TwoFingerTap = off |
| smart_zoom with an action, and secondary_click=two_finger | TwoFingerTap = off (the engine right-clicks; SETTINGS_SPEC §9 rule 7) |
| dragging.style=double_tap | tapAndDrag = on (OS does it) |
| dragging.style=double_tap_lock, or three_finger with Point & Click on | tapAndDrag = off (reference README asks users to do this manually) |

A group of features that is off (SETTINGS_SPEC §1.1) owns nothing. With only the three-finger drag on,
ThreeFingerSlide is the one Windows setting that changes.

The engine recognizes a tap or custom swipe exactly when the plan takes it
(`mp_config::binding_in_use`). Nothing in this table is taken before a touchpad could be read, while the input
source does not run, or while every connected touchpad is switched off in Settings.

**While Windows is not as planned** (a change failed and waits for its retry, or the originals file is damaged or
another account's, so none is made; or a restored value waits for a sign-out), the settings do not say who does what. MacPadify then reads what Windows
does and goes by that, key by key (`mp-agent/src/handover.rs`):

- What Windows still does although MacPadify was to is left to Windows, so nothing is done twice. A key that
  has no value counts as on.
- Scrolling, pinch zoom and the secondary click of a two-finger tap that Windows was to get back but does not
  do yet are kept up by MacPadify, also when it is switched off, so that somebody does them. Other gestures stop
  at once. Pinch zoom is separate from scrolling, and the click from smart zoom: neither turns on something the
  user has off (`Fallback`).
- A registry value that waits for a sign-out may or may not count already. The gesture is then left to whoever
  did it before the change. Scrolling is MacPadify's in that case, because the hook can hold back Windows'.
- What Windows confirms (§4) does not wait. Otherwise, once everything is written, the row asks for the sign-out.
  Until then three- and four-finger swipes and taps stay with Windows, because one would do two things. The
  three-finger drag starts at once. The other way round it waits too: scrolling, pinch zoom and the secondary click go on until the user signs out, also while
  MacPadify is switched off (`warn-windows-signout-basics`). If Windows does pinch zoom or the click already,
  they come twice until then. After quitting MacPadify nobody can keep them up.
- What a registry value was before its first change since sign-in is kept in the volatile key
  `HKCU\Software\MacPadify-until-sign-out`. It survives a restart or crash of MacPadify, and Windows discards it
  with the user's registry at sign-out, which is when the new values count. A value is not changed until this is
  recorded; the change is retried, and until then the gesture stays where it is. Only the restore on quitting,
  `--restore-windows` and `--uninstall` goes ahead without it, or the user's settings would stay changed. While
  the key cannot be read, no value is changed and any in the registry may be waiting: swipes, taps with three or
  four fingers and the tap-and-drag stay with Windows. Scrolling is MacPadify's, with the hook; pinch zoom and
  the secondary click go by the value, so that they do not go missing.
- Each value is read on its own. For one that cannot be read, what was known last holds. If nothing is known,
  a key MacPadify recorded before is taken to be as planned, and any other to be on; scrolling is MacPadify's
  again, with the hook. A key without a recorded original is never written.

A key that cannot be written does not keep the others from it, and what was written before an error counts for
the sign-out note and the broadcast.

## 6. Privileges (`windows/elevation.rs`, `windows/autostart.rs`)

- UIPI: a non-elevated process cannot `SendInput` into elevated windows. Option "Work with
  administrator apps" → create Task Scheduler task `\MacPadify\Logon` (`RunLevel=Highest`,
  `LogonTrigger`, `InteractiveToken`, no time limit, run on battery) via `ITaskService` COM;
  relaunch through it (`schtasks /run` equivalent `IRegisteredTask::Run`) to avoid UAC each
  login. Non-elevated autostart = `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
  value `MacPadify` = `"<current exe path>" --background`; the task runs the same command.
- Both names are fixed, so an entry found there may be someone else's. MacPadify changes or removes an
  entry only when it knows that it is its own (`crate::startup`):

  | The entry starts | What happens |
  |---|---|
  | this executable | it is MacPadify's own: kept, or removed when it is not wanted |
  | an executable that this installation registered before (`autostart.toml` in the data folder) | a portable app that was moved: repaired at startup, or removed |
  | anything else, whatever the file name | left alone and reported (`Error::AutostartConflict`). General shows its command, and "Replace it" or "Remove it" approves that change (below) |
  | something for another Windows user (the task names another SID; the task name is machine-wide) | left alone, and no conflict unless this user wants the task too. It cannot be approved |
  | unknown: the query failed, its answer makes no sense, or this user or the task's user cannot be told | never changed; reported and queried again |

  A task is this user's when its principal is (a SID, or a name that resolves to it). MacPadify's own also
  starts at this user's sign-in; one with another trigger counts as "anything else".

  An approval (`ClaimAutostart { id }`) covers one change of one entry: the place, the whole definition as it
  was read, and the wanted mode (`startup::Conflict`). Each entry is read again right before it is changed;
  if anything differs, nothing is changed and the new state is shown under a new id. Of two entries the
  second is shown once the first is resolved, and a click counts only when the entry has been shown for
  0.7 s, so a double click cannot approve it.

  A copy that was registered by a build without `autostart.toml` and then moved needs "Replace it" once.
  `macpadify --uninstall` removes MacPadify's own entries; when it leaves another one it says so and exits 1.
  The task is started (`schtasks /Run`) only while it starts this executable.
- Exactly one entry may exist, and every change is read back (`crate::startup`). The task is queried
  through `ITaskService` (`schtasks` prints XML in the console code page, which breaks other paths): only the "not found" codes mean that there is none. An error or
  an unreadable definition is reported as incomplete, retried, and makes `--uninstall` exit 1.
- Toggling elevation requires one UAC prompt: `ShellExecuteExW(lpVerb="runas")` of
  `macpadify.exe --apply-elevation=on|off --for-user=<SID>` (replaces the reference's separate
  Elevator exe and StartupAction-in-settings-file handoff). The settings window sends
  `SetWorkWithAdminApps`; the value in an ordinary edit is ignored. A cancelled prompt changes nothing.
  The helper (`mp-agent/src/elevate.rs`) goes on from the settings file, so the prompt opens only once
  the last edit is saved, and an agent that cannot save a later one does not quit for the helper. The helper
  notes the setting, the autostart entry and the rights of the running agent, stops it, switches autostart,
  saves the setting, starts the new agent and asks it whether it has the wanted rights. If Windows does not say how
  MacPadify starts now, nothing is changed: an agent is started again and the message says why. The setting is
  not taken for the answer, because the two can differ. After a later failure:
  - turning **on**: setting, entry and rights go back to what was noted. Rights that could not be read are
    not guessed: the agent comes back without administrator rights and the message says so;
  - turning **off**: a saved change stays, and a normal start is tried a second time. The helper never
    starts an elevated agent after the user asked to drop the rights. If the change could not be saved, the
    setting stays on, a normal agent runs, and the row says that the mode is not in effect;
  - at most one agent runs, and there is no second prompt. The helper shows a message with the reason; when
    no agent could be started, or it is still elevated, also with what to do. An agent that is elevated while
    the setting is off says so in its row (`warn-admin-still-running`).
- The prompt can be answered with another account: a standard user enters an administrator's credentials.
  The helper then runs as that administrator, for whom the mutex, the pipe, `%APPDATA%`, `HKCU` and the
  task's user are all different ones. It would never stop the user's agent, and would start a second one for
  the same touchpad. So the agent passes the SID of its user in `--for-user`, and the helper compares it with
  its own before anything else, even before it opens its log (`check_user` in `elevate.rs`). For another
  account, or when its own SID cannot be read, it shows a message, exits 3 and changes nothing; the agent
  keeps running. `--for-user` is required and must be a SID in the form Windows writes
  (`mp_platform::sid`). An agent that cannot read its SID opens no prompt. A helper command line that does
  not parse exits 2 and is not logged either.
  The mode therefore needs a user whose own account Windows elevates: an administrator, with
  "Administrator protection" off. **VERIFY**: that Windows 11 feature elevates into a separate,
  system-managed account, so the helper should refuse there too.
- The agent waits for the helper to end (`SEE_MASK_NOCLOSEPROCESS`, on a thread) and reads its exit code.
  After a failure it logs the reason, sends `err-elevation` and puts the switch back. The helper ends only
  when its message is closed, and Windows may not allow the wait, so the switch goes back after 20 s in any
  case (`ADMIN_SWITCH_WAIT`). **VERIFY** on hardware that the wait works across the elevation.
- Turning the mode **off** needs no helper when it is not in effect: the agent is not elevated and this
  installation has no logon task, also none from before it was moved (`startup::owns_task`). The agent then only saves the setting, so a user whose prompts are always refused can still
  turn it off. A task that exists, or cannot be read, still needs the helper.
- With **Launch at login** off there is no task: the mode holds for the agent started by the switch. An
  agent that is started later without the rights says so under the setting.
- Status: the task is created from task XML with `schtasks.exe /Create /XML` (and started with
  `schtasks /Run`) and read through `ITaskService`; `--apply-elevation` asks the running agent to
  quit, switches the mode and starts the agent again (through the task when on, through
  `explorer.exe` when off, so it runs unelevated). **VERIFY** on hardware, including that a
  standard user who elevates with an administrator's credentials gets the message and keeps one agent.
- Future: `uiAccess=true` manifest + Authenticode + install under Program Files. That is an
  optional *installed* edition; the portable exe never needs it.

## 7. Single instance & activation (`windows/instance.rs`)

Named mutex `Local\MacPadify.Agent.<SID>`, held for the agent's lifetime (the handle lives in
`App`). `ERROR_ALREADY_EXISTS`, or `ERROR_ACCESS_DENIED` (the mutex belongs to an
elevated agent), means another agent runs. A second launch sends `OpenSettings` over the pipe and exits; the agent focuses the open
settings window (`AgentToUi::Activate`) or starts `macpadify.exe --settings`. A take-over asks
the running agent to `Quit` (IPC) and waits up to 15 s for the mutex; `--apply-elevation`,
`--uninstall` and `--restore-windows` use it. A crash restart (`--restarts=n`) waits up to 5 s.

**The guard.** The agent starts `macpadify --guard=<its process id>`, which only waits for it to end. After exit
code 0 it ends too. Otherwise (killed in Task Manager, or crashed) it gives a crash restart 2 s to claim the agent
role; if nobody has it, it restores Windows' touchpad settings as `--restore-windows` does. So scrolling and the
two-finger click never stay away because MacPadify is gone. If both processes are killed at once, the next start
or `--restore-windows` does it.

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
- Pause hotkey: `RegisterHotKey` on the tray's window. A new hotkey is registered under a second id
  before the old one is removed (`crate::hotkey_slot`), so one that is taken leaves the old one working.
- Tray: `Shell_NotifyIconW` + `TrackPopupMenu`, re-add on `TaskbarCreated` message, and again with a
  growing delay when Explorer is not ready for it. The same
  hidden window reports lock/unlock (`WTSRegisterSessionNotification`, retried in the same way), suspend/resume
  (`WM_POWERBROADCAST`) and sign-out (`WM_ENDSESSION`, answered only after the agent's
  shutdown has restored Windows settings), all as `TrayCommand`s (`windows/tray.rs`).
- Build:
  - `windows` crate (version pinned in the workspace);
  - the manifest (asInvoker, PerMonitorV2, long paths, UTF-8) is embedded by `embed-manifest`
    in `crates/macpadify/build.rs`. It needs no `rc.exe`, so cross-checks from macOS cover it;
  - static CRT via `.cargo/config.toml` for every target, so no VC++ redistributable is needed. The
    workflows check the imports of each executable they build (`.github/scripts/check-imports.ps1`);
  - targets `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc` and `i686-pc-windows-msvc`. Many
    touchpad laptops are ARM64, and the software renderer avoids their weak OpenGL drivers;
  - the icon (`assets/macpadify.ico`) and version info: `build.rs` writes them into a `.res` file itself
    (`crates/macpadify/resources.rs`) and hands it to the linker.
- Language: `GetUserDefaultUILanguage` → `LCIDToLocaleName`. Animations:
  `SPI_GETCLIENTAREAANIMATION`, read when the settings window opens (`windows/shell.rs`).
- SmartScreen: an unsigned download warns on first run. The release workflows sign the exe
  (`.github/scripts/sign.ps1`, `signtool`, SHA-256 with a timestamp) when the repository has the secrets
  `WINDOWS_CERTIFICATE` (a `.pfx` file, base64) and `WINDOWS_CERTIFICATE_PASSWORD`; without them the exe
  stays unsigned. Public authorities now keep keys in hardware or a cloud service, which has a signing command of
  its own: put it in `sign.ps1`.

## 9. IPC pipe (`windows/pipe.rs`)

- Name `\\.\pipe\MacPadify-<user SID>-<session id>`: pipe names are machine-wide, so the session
  id keeps two sign-ins of one user apart (RDP, fast user switching).
- `PIPE_REJECT_REMOTE_CLIENTS`; at most 4 instances; byte mode. The agent accepts only while an
  instance is free. `DisconnectNamedPipe` discards what the client has not read, so a client that is let
  go gets 2 s, from that moment, to read what is queued and hang up. A thread of its own then cuts the
  connection, also under a write that the client does not read.
- A `--mock` run uses the name with `-mock` appended, so it never meets the real agent.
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
