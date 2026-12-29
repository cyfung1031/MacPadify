# ThreeFingerDragOnWindows (prior art)

- Repository: https://github.com/ClementGre/ThreeFingerDragOnWindows
- Licence: MIT, © 2022 Clément Grennerat
- Stack: C#, WinUI 3 (Windows App SDK), MSIX or unpackaged; tray icon via
  [H.NotifyIcon](https://github.com/HavenDV/H.NotifyIcon); scheduled tasks via
  [TaskScheduler](https://github.com/dahall/TaskScheduler); touchpad parsing derived from
  [RawInput.Touchpad](https://github.com/emoacht/RawInput.Touchpad).
- Reviewed: the `main` branch as downloaded on 2026-12-06 (settings format version 6).

It brings macOS-style three-finger drag to Windows Precision Touchpads and nothing else.
MacPadify's three-finger drag started from understanding how this project works. This file
describes that behaviour in our own words so nobody needs the source; **do not copy its code**.

## 1. Architecture

One process. A hidden WinUI window has its window procedure subclassed to receive `WM_INPUT`
and `WM_INPUT_DEVICE_CHANGE`; the drag logic runs on that UI thread. The settings window and the
tray icon live in the same process. A `System.Timers.Timer` (thread-pool callback) ends drags,
so drag state is touched from two threads.

## 2. Input path

- Registers for usage page `0x0D` / usage `0x05` with flags `0x2100`
  (`RIDEV_INPUTSINK | RIDEV_DEVNOTIFY`).
- Each report: reads the raw HID bytes, then fetches the device's preparsed data and value caps
  **again**, and walks value caps ordered by link collection. From link collection 0 it reads
  Scan Time and Contact Count; from the finger collections it reads Contact ID, X and Y.
  Tip Switch, Confidence, Width/Height and the physical button are **not** read.
- Coordinates stay in device logical units; all thresholds are in those units, so behaviour
  differs between touchpads of different resolution.
- A device is identified by the MD5 of its Raw Input device name; per-device drag settings are
  keyed by that hash.
- Frame time is the wall-clock gap between delivered frames (milliseconds), not Scan Time.

## 3. Frame stitching (hybrid reports)

Cases handled when a report arrives (see
[windows-precision-touchpad.md](windows-precision-touchpad.md) §3 for the device side):

| Report | Action |
|---|---|
| Contact Count equals contacts received | Complete frame, deliver. |
| Contact Count 0 (continuation) | Append to the pending frame, dropping duplicate IDs; deliver when the announced count is reached; if more than announced, truncate and deliver. Ignored if no count was announced yet. |
| New partial first report while a frame is pending | Deliver the pending frame anyway, **padding missing contacts with invented IDs at the last contact's position**, or truncating if too many. |
| More contacts than announced | Truncate and deliver. |
| Fewer than announced, nothing pending | Store as pending, remember the announced count. |

The padding step creates phantom fingers. MacPadify's `FrameAssembler` drops/flushes instead.

## 4. Three-finger drag algorithm

Constants: `release_gap` = 40 ms ("Windows Precision Touchpad sends contacts about every
10 ms"). A gap longer than that between frames is treated as "all fingers lifted".

**Motion measure.** For each frame, among contact IDs present in both the previous and the
current frame, take the one with the longest displacement; its (dx, dy) and length are the
frame's motion. A new contact ID is quarantined for 40 ms before it may contribute, which
hides the jump when a finger lands. After a lift gap the quarantine and trust lists reset.

**Finger counting.** Two accumulators sum the motion length (scaled by
`cursor_speed / 60`; per-frame lengths below 1 unit are ignored):
- short accumulator: when it passes `StopThreshold` (default 10), record the current finger
  count as the *short moving count* and reset;
- long accumulator: when it passes `StartThreshold` (default 100), record the *long moving
  count*, reset, and if the *original count* is ≤ 1 set it to the current finger count.
- When the set of IDs changes or after a lift gap both accumulators reset and the frame does
  not count; the original count resets when the ID set changes with ≤ 1 finger, or after a gap.

**State changes** (evaluated in this order every frame):
1. *Start*: not dragging, ≥ 3 fingers, same IDs as last frame, long moving count = 3 and
   original count = 3 → press the drag button.
2. *Stop*: dragging and (short moving count < 2, or original count is 2 or ≥ 4) → release.
3. *Move*: dragging, ≥ 2 fingers, original count = 3, same IDs, and cursor movement enabled for
   this device → move the cursor (below), then restart the release timer.

**Release timer.** Interval = max(`ReleaseDelay`, 40 ms) when "allow release and restart" is on
(default 500 ms), else 40 ms. When it fires while dragging, the button is released. So lifting
all fingers and putting three back within the delay continues the drag without a new press.

**Cursor movement.**
- Optional jump filter: frames whose motion exceeds `MaxFingerMoveDistance` (0 = off) are
  dropped.
- Speed: delta × `cursor_speed / 120` (default speed 30).
- Acceleration, with `v` = |delta| / elapsed ms clamped to 4 (NaN/∞ → 1) and
  `a` = `acceleration / 10` (default acceleration 10):
  gain = 0.7 + 0.8 · σ(2.6a · (v − 1 + (3 − log₂(0.8/0.3 − 1)) / (2.6a)) − 3), σ the logistic
  function; a = 0 means gain 1. The gain lies between 0.7 and 1.5. (The source comment shows
  a natural log and a link to a Desmos plot; the code uses log₂ — the code is what runs.)
  Acceleration is only applied when the device has a saved per-device config.
- Optional averaging: sum `CursorAveraging` frames' deltas and send them as one move.
- Output: relative `SendInput` move; fractional remainder carried to the next move.

**Button.** Setting = none / primary / secondary / middle (logical). Swapped buttons are
resolved at press time; the matching release is remembered so the same physical button goes up.

## 5. Settings (preferences.json, version 6)

| Setting | Default | Meaning |
|---|---|---|
| `ThreeFingerDrag` | true | Feature on/off |
| `ThreeFingerDragButton` | primary | none / primary / secondary / middle (logical since v6) |
| `ThreeFingerDragAllowReleaseAndRestart` | true | Use `ReleaseDelay` |
| `ThreeFingerDragReleaseDelay` | 500 ms | Grace period after lift |
| per device: `CursorMove` / `CursorSpeed` / `CursorAcceleration` | true / 30 / 10 | Keyed by device-name hash |
| `ThreeFingerDragCursorAveraging` | 1 | Frames averaged per move |
| `ThreeFingerDragMaxFingerMoveDistance` | 0 | Jump filter, 0 = off |
| `ThreeFingerDragStartThreshold` | 100 | Travel before button down (device units × speed) |
| `ThreeFingerDragStopThreshold` | 10 | Travel window for counting moving fingers |
| `RunElevated`, `ShowSystemTrayIcon`, `RecordLogs`, `Language` | false, true, false, "" | |
| `StartupAction` | none | Pending elevated action handed to the next (elevated) start |

Stored as JSON in the app's local data folder, migrated step by step from older versions.

## 6. Startup and elevation

- Elevated autostart: Task Scheduler folder named after the app, one logon task, highest run
  level, no time limit, runs on battery, high priority (details in
  [windows-startup-and-elevation.md](windows-startup-and-elevation.md) §2).
- Non-elevated autostart: MSIX `StartupTask`.
- Switching elevation: writes the wanted `StartupAction` into the settings file, then starts a
  small separate "Elevator" exe that relaunches the main exe with a marker argument.

## 7. Known limitations and how MacPadify differs

1. Gestures misbehave inside the app's own window because input handling and UI share one
   thread → MacPadify runs input/engine and settings UI in separate processes.
2. Thresholds in raw device units → MacPadify converts to mm per device.
3. Lifts inferred only from 40 ms of silence → Tip Switch first, silence as fallback.
4. Timer thread and UI thread both change drag state → single-threaded, deadline-driven engine.
5. Users must disable Windows' 3-finger gestures and tap-and-drag by hand →
   `general.manage_windows_gestures`.
6. Preparsed data and value caps fetched for every report → cached per device.
7. Phantom contacts when padding incomplete frames → incomplete frames are dropped or flushed.
8. Relative `SendInput` moves get Windows' pointer acceleration on top of the app's own →
   see [windows-input-injection.md](windows-input-injection.md) §1.
9. Wall-clock frame timing → Scan Time deltas.

## 8. Where each concern lives in MacPadify

| Upstream file | Concern | MacPadify location |
|---|---|---|
| `touchpad/TouchpadHelper.cs` | Raw Input registration and HID parsing | `crates/mp-platform/src/windows/rawinput.rs` |
| `touchpad/ContactsManager.cs` | Hybrid frame stitching | `crates/mp-core/src/assembler.rs` |
| `touchpad/HandlerWindow.xaml.cs` | Message window, dispatch to drag | `windows/rawinput.rs` + `crates/mp-agent` engine thread |
| `threefingerdrag/ThreeFingerDrag.cs` | Drag state machine, release timer | `crates/mp-engine/src/recognizers/drag.rs` |
| `threefingerdrag/FingerCounter.cs` | Moving-finger counts, original count | `recognizers/drag.rs` + `crates/mp-engine/src/tracker.rs` |
| `threefingerdrag/DistanceManager.cs` | Longest displacement, quarantine, acceleration | `tracker.rs` (settle), `crates/mp-actions/src/transfer.rs` (gain) |
| `utils/MouseOperations.cs` | `SendInput`, remainder carry, swapped buttons | `windows/sendinput.rs`, `mp-actions/src/transfer.rs` |
| `utils/StartupManager.cs` | Scheduled task, StartupTask | `windows/autostart.rs` (Run key + Task Scheduler) |
| `ThreeFingerDragElevator/` + `StartupAction` | UAC relaunch handoff | `macpadify.exe --apply-elevation=on|off` |
| `settings/SettingsData.cs` | JSON settings and migration | `crates/mp-config` (TOML, typed schema, validation) |
| `settings/*.xaml` | WinUI settings pages | `crates/mp-settings` (Slint, macOS-style panes) |

## 9. Reported issues and where MacPadify stands

Tracker read on 2026-12-29 (103 issues, 13 open). Paraphrased; commits c20a107, d2a1306, 219e7fc and
fbbfff7 were read for behaviour only. "Tested" means synthetic tests: **nothing here has run on a
real touchpad yet**.

| Issues | Problem | MacPadify |
|---|---|---|
| #101, #103 | One finger should hold or finish the drag | `continue_with_one_finger`, on by default, no speed gate. Tested |
| #1, #33, #68, #77, #85, #108 | Cursor jumps, mostly horizontal, at the start or after a lift; some pads multiply X by 8 | Sudden-step hold and × 8 correction in the tracker. Tested |
| #102 | Cursor thrown to (0, 0) | New contact at the corner ignored; an existing one is a sudden step. Tested |
| #39 | Shaking when close fingers merge or swap ids | Sudden-step hold, per finger. Tested |
| #86 | Ctrl+C right after a selection ignored | A key press ends the release delay. Tested with a mock keyboard |
| #19, #73, #106 | Palm or thumb plus two fingers starts a drag | Confidence and size, resting thumb, scroll-first and side-grip rules. Tested |
| #59 | Item dropped when fingers lift unevenly | Leftover fingers get 100 ms, or hold the drag. Tested |
| #61, #112 | Batched reports parsed with the wrong length | Each report is parsed at its own `dwSizeHid`; no invented contacts. Needs Windows |
| #63, #66, #47, #52, #53, #55, #57 | One contact per report; mode detection flips | No mode: Contact Count and Scan Time per frame. Tested |
| #13, #113 | Swapped mouse buttons give a right-click | Logical buttons, resolved at press, same button released |
| #46, #83 | Two touchpads need different speeds | Millimetre units and per-device speed |
| #22, #79, #93 | Nothing happens over elevated windows | "Work with administrator apps"; a Windows limit otherwise |
| #84, #87, #94 | Crashes in the settings window | Settings run in a separate process; the drag survives |
| #3, #48, #88, #119 | .NET or package missing, does not start | One static exe for x64, arm64 and x86 |
| #43 | Exits after sleep | Session and power events reset the engine. Needs Windows |
| #28, #40, #56, #81 | Pad is not a Precision Touchpad | Same limit: a precision driver is needed |
| #76 | Old Synaptics pad delivers no reports | Same limit if Windows sends no Raw Input. **Open** |
| #62, #78, #105 | Middle-button or four-finger drag | Drag button can be middle; four-finger drag is **not implemented** |
| #69 | Second finger taps while the first points | Windows' own tap; not affected by either app |
