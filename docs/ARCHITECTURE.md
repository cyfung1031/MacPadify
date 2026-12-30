# MacPadify — Architecture

MacPadify brings macOS trackpad behaviour (three-finger drag, macOS gesture set, macOS-style
settings) to Windows Precision Touchpads. It is a ground-up Rust redesign of
[ThreeFingerDragOnWindows](https://github.com/ClementGre/ThreeFingerDragOnWindows) (MIT, C#/WinUI 3).
How that project and the Windows/macOS systems behave is documented in `../references/`.

This document is the contract. Every module, thread, message and setting is defined here and
in the sibling docs so that implementation is "filling in the puzzle", not designing.

| Doc | Owns |
|---|---|
| `ARCHITECTURE.md` (this) | Processes, threads, crates, data flow, platform boundary |
| `SETTINGS_SPEC.md` | Every user option: default, range, macOS source, Windows strategy |
| `GESTURE_ENGINE.md` | Contact pipeline, recognizers, arbitration, thresholds |
| `UI_DESIGN.md` | Screens, rows, controls, visual language, test sandbox |
| `WINDOWS_INTEGRATION.md` | Win32 APIs per platform trait, privileges, OS-gesture conflicts |
| `TESTING.md` | Developing on macOS, recording/replay, acceptance per crate |
| `ROADMAP.md` | Fill order and done-criteria for each puzzle piece |
| `../references/` | How external systems and prior projects behave (read before implementing) |
| `ui-design.html` | Interactive mockup of the settings window (visual companion to `UI_DESIGN.md`) |

---

## 1. Goals and non-goals

Goals
1. macOS gesture parity where Windows allows it (see the matrix in `SETTINGS_SPEC.md`).
2. Gestures work everywhere, **including on MacPadify's own settings window** (the reference's
   most visible bug).
3. Rust first. `unsafe` is confined to `mp-platform::windows`. Everything above the platform
   boundary is pure, deterministic and testable on macOS/Linux.
4. Device-independent tuning: all thresholds are in millimetres and milliseconds, never raw
   HID units (the reference used raw units, so thresholds behaved differently per laptop).
5. Minimal, macOS-like UI that still exposes every knob (advanced knobs hidden behind
   disclosure, never removed).
6. Production quality: one small portable executable, no installer and no runtime to install,
   bounded memory, zero CPU when idle, never a stuck button or lost Windows setting (§8, §11).

Non-goals (v1)
- A kernel/driver filter. We run in user mode on top of Windows' own PTP stack.
- Haptic waveform authoring. Force/haptic settings are pass-through to the OS when the
  device reports support, hidden otherwise.
- Non-PTP (legacy Synaptics/ELAN mouse-mode) touchpads: they do not expose raw contacts.

---

## 2. Process model

One executable, `macpadify.exe`, running as two processes:

```
┌──────────────────────────── user session ─────────────────────────────┐
│                                                                        │
│  macpadify.exe [--background]  agent (always running, tray, no window) │
│   ├─ Input thread    : message-only HWND, WM_INPUT → RawReport         │
│   ├─ Engine thread   : FrameAssembler → Engine → ActionMapper          │
│   ├─ Output thread   : OutputCommand → SendInput / key chords          │
│   ├─ Hook thread     : WH_MOUSE_LL suppressor (only when needed)       │
│   ├─ IPC thread      : named-pipe server for the settings UI           │
│   ├─ Shell thread    : tray icon, session/power notifications          │
│   └─ Main thread     : lifecycle + settings persistence                │
│                  ▲                                                     │
│                  │ named pipe \\.\pipe\MacPadify-<SID>-<session> (JSON) │
│                  ▼                                                     │
│  macpadify.exe --settings  (started on demand, exits when closed)      │
│   ├─ Settings panes (bound to a local copy of Settings)                │
│   ├─ Live touchpad visualizer (subscribes to contact frames)           │
│   └─ Gesture sandbox (subscribes to recognized gesture events)         │
└────────────────────────────────────────────────────────────────────────┘
```

Why two processes (decision record):
- In the reference, raw input, the drag state machine, `SendInput` and the WinUI settings
  window all share one UI thread/dispatcher. When a synthesized mouse-down lands on the app's
  own window, the window's pointer capture / modal move loop and the gesture pipeline compete
  for the same thread, so dragging inside the app's own UI misbehaves. Separating the engine
  into its own process (and its own threads) removes that class of bug entirely.
- The agent can run elevated (to inject into elevated windows, see UIPI in
  `WINDOWS_INTEGRATION.md`) while the UI runs as a normal user.
- A UI crash never stops gestures. After an agent restart the UI reconnects and shows the agent's
  `Welcome` state; it does not re-send edits from the earlier connection, so a stale queue can't
  overwrite newer settings (UI_DESIGN.md §7).
- The UI's memory (renderer, fonts, models) is only paid while the window is open: the
  settings process exits when its window closes.

Why one executable (decision record):
- Portable: there is one file to copy, sign and run. It can't be left half-copied (an agent
  without its UI), and the agent never has to search for a sibling exe.
- Smaller: std, serde, settings and protocol code are linked once, not twice. Agent-mode
  processes never run UI code, and unused code pages are never loaded into memory.
- Modes are chosen by the command line (`crates/macpadify/src/main.rs`): no arguments starts
  the agent and opens settings, or focuses the window of an agent that is already running;
  `--background` (autostart), `--settings`, and the maintenance commands `--restore-windows`
  and `--uninstall`, the portable app's uninstaller. `--help` and `--version` print and exit.
  The command line is parsed by `crates/macpadify/src/cli.rs` (a pure function, so every rule is
  unit-tested): an invalid line is rejected before logging starts. The error is appended to
  `logs/cli-errors.log` when a logs folder can be resolved, so a second process never rotates the
  agent's `agent.log`; not for the elevated helper, which may run as another user. It is then shown to the user: on the console, or in a message box in the
  Windows release build (which has no console), except for a `--background` run, which only logs,
  since no one is watching an autostart. The process then exits with code 2. The same rule decides
  the dialog for a missing data folder.

Single writer rule: **only the agent reads/writes the settings file.** The UI sends
`SetSettings` and receives the validated result. There is no file watching.

### IPC decode errors

- Messages are length-prefixed frames of JSON (`mp-ipc::framing`), internally tagged by `type`
  (`mp-ipc::protocol`). Unknown fields on a known message are ignored, so additive changes do
  not break older peers.
- An unknown `type` (a message from a newer peer) is a decode error, `FrameError::Json`. It is
  never skipped silently. The frame was read in full, so the stream is still at a frame
  boundary: `FrameError::is_recoverable()` is true for it, and not for truncation or I/O errors.
- Both readers, `mp-agent` (`ipc_server`) and `mp-settings` (`ipc_client`), run
  `mp-ipc::read_loop`, which applies `mp-ipc::ConnectionPolicy` (review IPC-04). Codec state and
  session state are separate:
  - Codec: `DecodeErrorPolicy::on_error`. A recoverable error (`FrameError::is_recoverable()`:
    `Json` or `Empty`) leaves the stream at a frame boundary. Fatal errors (I/O, truncation,
    `TooLarge`) end the connection. The UI then reconnects and gets a fresh `Welcome`.
  - Before the handshake (a `Hello` with the exact version; on the UI side, the matching
    `Welcome`): invalid frames, commands that need a session and mismatched handshake messages
    share a budget of `HANDSHAKE_INVALID_BUDGET` (3). The next one ends the connection.
    Commands are still delivered within the budget, so the agent can answer them with
    `err-protocol-mismatch`. The documented exceptions use no budget: the launcher's
    `OpenSettings`, and the agent's `Error` reply on the UI side.
  - Each end also gives the peer `HANDSHAKE_DEADLINE` (5 s) to complete the handshake. Reads
    block, so a `Watchdog` thread calls `Stream::shutdown`, which unblocks the read, and is
    disarmed when the handshake completes. A silent connection holds one of the agent's four
    client slots for at most that long.
  - On the agent side, a client that starts a frame must finish it within `FRAME_DEADLINE`
    (5 s), before or after the handshake. `FrameDeadline` wraps the reader and follows the
    length prefixes going through it: the first byte of a frame starts a timer and the last
    stops it, and if the timer runs out its thread shuts the stream down the same way. Idle
    time between frames is not limited. A client that stops halfway through a frame therefore
    cannot hold a slot either.
  - After the handshake, recoverable errors are skipped, so one bad message does not drop the
    connection, but at most `MAX_CONSECUTIVE_ERRORS` (16) in a row; a valid message resets the
    count. A mismatched `Hello` closes the session again.
  - When either the reader or the writer of a connection ends, it shuts the stream down, so the
    other ends too.
- Skipped errors are logged at warn level, rate-limited per kind per connection: occurrences 1,
  2, 4, 8, ... are logged and the rest are counted silently. A peer that keeps sending bad frames
  cannot flood the log, and the policy allocates nothing.

---

## 3. Crate map

```
macpadify/
├─ crates/
│  ├─ mp-core       pure types: geometry(mm), time(µs), Contact, Frame, DeviceInfo,
│  │                RawReport, FrameAssembler (hybrid/partial report stitching)
│  ├─ mp-config     Settings schema (serde/TOML), defaults, ranges, validation, action→chord table,
│  │                conflict resolution, migration, presets, load/save
│  ├─ mp-engine     ContactTracker → recognizers → Arbiter → GestureEvent stream
│  ├─ mp-actions    GestureEvent × Settings → OutputCommand (key chords, mouse,
│  │                wheel), pointer transfer curves, app rules
│  ├─ mp-ipc        Agent⇄UI protocol (serde enums) + length-prefixed framing
│  ├─ mp-platform   OS traits (InputSource, OutputSink, Suppressor, SystemTouchpad,
│  │                Autostart, Elevation, ForegroundApp, Tray, SingleInstance), IPC byte
│  │                transport, perf knobs; `windows` and `mock` implementations
│  ├─ mp-agent      lib: wires platform + engine + actions + ipc; lifecycle
│  ├─ mp-i18n       lib: translations (.po files) and the language in use
│  ├─ mp-settings   lib: Slint UI; talks to the agent over mp-ipc
│  ├─ macpadify     bin `macpadify.exe`: CLI modes, file logger, panic hook, manifest
│  └─ mp-replay     bin (dev tool, not shipped): record/replay/inspect frame logs
└─ fixtures/        recorded *.mprec frame logs + expected *.events golden files (from P2)
```

Dependency direction (no cycles, arrows point to dependencies):

```
macpadify ──► mp-agent, mp-settings, mp-platform, mp-config
mp-agent ──► mp-platform ──► mp-core
   │  └────► mp-actions ───► mp-engine ──► mp-core
   │  └────► mp-ipc ───────► mp-config ──► mp-core
   └──────► mp-config
mp-settings ─► mp-ipc, mp-config, mp-core, mp-i18n, mp-platform (IPC transport, language, animations)
mp-replay ──► mp-engine, mp-actions, mp-config, mp-core
```

Rules
- `mp-core`, `mp-config`, `mp-engine`, `mp-actions`, `mp-ipc` must compile and test on every
  OS with no `cfg(windows)`.
- Only `mp-platform/src/windows/**` may contain `unsafe` or the `windows` crate.
- `mp-engine` has no clock and no threads: time arrives inside frames and via `on_tick(now)`.
  This makes every gesture bug reproducible from a recording.

---

## 4. Data flow (one frame)

```
WM_INPUT (HID report, device units)
  │ mp-platform::windows::rawinput::parse()               [input thread]
  ▼
RawReport { device, t, scan_time, contact_count?, contacts[raw units], button }
  │ crossbeam channel (bounded 256; drop-oldest with a counter on overflow)
  │ contacts are inline ArrayVec<_, 10>: a report is a plain value, no heap per report
  ▼
FrameAssembler (mp-core)  — stitches hybrid/partial reports, converts units → mm
  ▼
Frame { device, t, contacts[mm, phase: ContactPhase, confidence, size], button }
  │                                                       [engine thread]
  ▼
Engine (mp-engine)
  ContactTracker → per-finger state, velocity, thumb/palm classification
  Recognizers    → candidate gestures (Possible/Began/Changed/Ended/Cancelled)
  Arbiter        → exclusive ownership, conflict rules, cooldowns
  ▼
GestureEvent { gesture: GestureId, phase, fingers, payload }
  │ also tee'd to IPC when the UI subscribed (sandbox/visualizer)
  ▼
ActionMapper (mp-actions) — bindings, app rules, pointer/scroll transfer curves
  ▼
OutputCommand { MouseButton, MoveRelative, Wheel, KeyChord, Launch, ... }
  │ crossbeam channel                                    [output thread]
  ▼
OutputSink (mp-platform::windows::sendinput)
```

Time base: `t` is host time in microseconds (QueryPerformanceCounter). A frame takes the time of
its first report, read from the device's Scan Time (100 µs units, 16-bit wrap) where the device
reports it, so a burst of buffered reports keeps the device spacing; without Scan Time, host time
is used. Scan time may lead host time by at most 50 ms. A step back of more than 50 ms is a device
clock restart. Either way the clock is rebased on host time, and frame times never decrease. A
contact silent for `LIFT_SILENCE` (40 ms, or 120 ms once the pad has proven that it reports lifts) is lifted at its deadline, not at the time of the next
report.

Timers: the engine exposes `next_deadline() -> Option<Micros>`. The engine thread waits with
`recv_deadline(next_deadline)` and calls `on_tick(now)` on timeout (drag release delay,
tap timeout, momentum scroll frames). No `System.Timers` races as in the reference.
With no deadline the thread sleeps until input arrives. While a deadline is under 20 ms away
it holds 1 ms timer resolution (`mp_platform::perf::precise_timers`), because the default
15.6 ms Windows tick would make momentum scrolling stutter.

---

## 5. Threads and ownership

| Thread | Owns | Blocks on | Must never |
|---|---|---|---|
| main | `AgentState`, `SettingsStore`, originals, client list | `AgentMsg` recv (timeout = pending save) | do gesture math, block on a client |
| shell | tray icon hidden window, session/power notifications | `GetMessageW` | do work in the window proc (forwards `TrayCommand`s) |
| input | message-only HWND, raw input registration | `GetMessageW` | allocate per report in steady state |
| engine | `FrameAssembler`, `Engine`, `ActionMapper`, scratch buffers | channel recv with deadline | call Win32 (only via `mp_platform` free functions) |
| output | `OutputSink` | channel recv | hold engine locks |
| hook | `WH_MOUSE_LL` | `GetMessageW` | take > 1 ms per callback (Windows drops slow hooks) |
| ipc | pipe server, per-client writers | pipe I/O | mutate settings directly (sends to main) |

The engine thread keeps one `FrameAssembler` + `Engine` per device but one `ActionMapper` for the
one OS pointer. Continuous gestures (drag, pointer, scroll, pinch) are owned by one device at a time
(`mp-agent/src/ownership.rs`): the first `Begin` owns until its own `End`/`Cancel`, and other
devices' continuous events are dropped meanwhile. When the owning device is removed, or re-announced
with changed info, its button is released. An identical re-announce is ignored, so it does not
cancel a live gesture. Discrete gestures pass from any device, but a click of the physical button a
drag holds is absorbed by the output sink (`mp-platform/src/inject.rs`), so a second touchpad
cannot let go of the drag. Input is ordered against deadlines by when it was acquired, not by
when the engine thread gets to it (`EngineThread::turn`): after a stall, a report queued before a
deadline is processed before it, and every deadline up to a report's time runs before that report.
Control messages are served between events, so a backlog cannot delay a shutdown. Within a device, assembler and engine deadlines fire earliest
first, each at its own time. The agent, mp-replay and the pipeline tests all drive a device through
`mp_engine::DevicePipeline` (`push_report`, `run_due`), so they share one implementation of that order. A settings change resets each device's
assembler together with its engine; the assembler's lift silence is the fixed
`mp_core::LIFT_SILENCE`, not a setting.

Input, engine and output threads run at `THREAD_PRIORITY_ABOVE_NORMAL`. At start the process
opts out of Windows 11 power throttling (EcoQoS), which otherwise parks windowless
background processes on efficiency cores (`mp_platform::perf`).

Cross-thread communication is only via channels carrying `AgentMsg` (see
`mp-agent/src/msg.rs`). Settings changes are broadcast as `Arc<Settings>` snapshots; the
engine thread rebuilds its compiled `EngineConfig` on receipt.

---

## 6. Platform boundary (traits in `mp-platform`)

| Trait | Purpose | Windows impl | Mock impl |
|---|---|---|---|
| `InputSource` | deliver `InputEvent` (reports, device add/remove) | Raw Input (HID usage page 0x0D, usage 0x05) | replays a `.mprec` or scripted frames |
| `OutputSink` | execute `OutputCommand`s | `SendInput`, `keybd_event` chords | records commands for assertions |
| `Suppressor` | swallow OS-generated mouse events we replace | `WH_MOUSE_LL` | no-op, records policy |
| `SystemTouchpad` | read/write Windows' own touchpad settings | `SPI_{GET,SET}TOUCHPADPARAMETERS` + HKCU PrecisionTouchPad registry | in-memory |
| `Autostart` | launch at login, normal or elevated | HKCU Run key / Task Scheduler | in-memory |
| `Elevation` | query/relaunch elevated | token query, `ShellExecuteW runas` | flag |
| `ForegroundApp` | process name of foreground window for app rules | `GetForegroundWindow` → process image | fixed value |
| `Tray` | tray icon + menu | `Shell_NotifyIconW` | log only |
| `SingleInstance` | one agent per user (+ upgrade to elevated) | named mutex | always first |
| `Displays` | DPI/scale under cursor for mm→px | `GetDpiForMonitor` | 96 dpi |

`Platform` bundles them; `mp_platform::current()` returns the Windows bundle on Windows and the
mock bundle elsewhere, so `macpadify --mock` runs on macOS for UI/IPC development.

---

## 7. Configuration lifecycle

```
startup: SettingsStore::load()  → migrate(version) → validate::normalize()
         → apply_system(SystemTouchpad)   (only keys MacPadify manages, remembering originals;
           three- and four-finger gestures only once a touchpad could be read)
         → broadcast Arc<Settings>
UI edit: SetSettings(s, seq) → validate::normalize → broadcast → reply SettingsApplied(reply_to = seq)
         → apply only the OS side effects that changed (plan, autostart, hotkey, tray, hook)
         → persist 500 ms after the last edit (a slider drag is one write, not hundreds)
quit:    flush pending save → stop threads → if restore_windows_gestures_on_exit →
         SystemTouchpad::restore(originals)
```

Data folder (`mp_config::Paths::resolve`), first match wins:
1. `MACPADIFY_CONFIG_DIR` (development and tests);
2. **portable mode**: a `MacPadifyData` folder next to `macpadify.exe`. Everything stays inside
   it (USB stick, synced folder);
3. `%APPDATA%\MacPadify`.

If none of these resolves (no override, no portable folder and no `APPDATA`), there is no
logs folder either: an interactive run shows the error, but a `--background` run exits with code 1
and leaves no trace. Writing such failures to the Windows Event Log is a possible follow-up.
Log rotation state is per process, so two processes that write `cli-errors.log` at once may each
rotate it; no line is lost.

| File | Notes |
|---|---|
| `settings.toml` | Human-readable; preserving comments is a non-goal. Atomic write + fsync. |
| `windows-originals.toml` | Windows values before MacPadify changed them (or that the key was absent); written durably *before* the first change, deleted after restore. A damaged file is moved to `windows-originals.corrupt.toml`, and no Windows setting changes until that file is removed. |
| `windows-originals.lock` | Empty. Locked while that file is changed, because agents of two accounts can share a portable folder. |
| `autostart.toml` | The executables this installation registered to start at sign-in, so that it recognizes its own entry after it was moved (WINDOWS_INTEGRATION.md §6). Removed with the entry. |
| `mock/windows-originals.toml` | The same for a `--mock` run, whose touchpad exists in memory only. It never reads or writes the real file. |
| `logs/agent.log`, `logs/settings.log` | Capped at 1 MiB, one rotation (`*.1.log`): at most 4 MiB total. Level from `MACPADIFY_LOG`, later `general.log_level`. |
| `logs/cli-errors.log` | Command-line errors (rejected before logging starts). Same cap and rotation as above, at most 2 MiB. |
| `recordings/*.mprec` | Only when the user records a gesture. |

If the folder is read-only, the settings are used in memory and a warning (`warn-settings-unwritable`) or an
error (`err-settings-save`) is shown. A first run there asks at every start. If a settings file exists but
cannot be read, or a newer version wrote it, the user's intent is unknown (`LoadHealth`): the agent starts
with gestures off, changes no Windows setting and no autostart entry, refuses edits, and the settings window
shows a banner with "Try again" and "Start over" (which keeps the old file as a backup). A missing file is a
first run: the agent holds back in the same way until the user has chosen what MacPadify should do
(`ChooseSetup`, SETTINGS_SPEC.md §1.2). A corrupt file is moved aside and replaced by the three-finger drag
alone. If it cannot be moved, or no new file can be written after that, the settings are held in the same way.

---

## 8. Error handling and resilience

- Every platform call returns `mp_platform::Result<T>`; the agent degrades gracefully: no
  touchpad → tray shows "No precision touchpad", engine idles, UI explains.
- Device hot-plug: `WM_INPUT_DEVICE_CHANGE` → `InputEvent::DeviceAdded/Removed` → device table in
  the agent → pushed to UI. An identical re-announce is a no-op; a changed one tears the old
  pipeline down first.
- Stuck-button guard: whenever the agent stops, pauses, loses its device, or the engine is
  reset while a synthetic button is down, the output thread emits the matching button-up.
  (`OutputSink::release_all()` is part of the trait contract.)
- Panic policy: engine thread is wrapped in `catch_unwind`; on panic it logs, calls
  `release_all`, resets the engine, and continues.
  A release that fails stays owed: the output thread repeats it every 250 ms and before the next
  output, and a failed event before a `ReleaseAll` never skips it (`mp-platform/src/inject.rs`).
- Panic hook (`crates/macpadify/src/main.rs`): every panic is logged with a backtrace. A panic on
  any agent thread other than the engine makes the process untrustworthy: it calls
  `mp_platform::emergency_release()`, a lock-free button-up built only from atomics and
  `SendInput`, relaunches itself (`--background --restarts=n`, at most 3, keeping `--mock` and its
  options) and exits. The new instance waits for the old mutex to be released. An engine panic does
  not use it: its release goes through the output thread, in order with everything already queued.
- Input source: when it ends by itself, the agent releases what is held, gives Windows its gestures back
  and starts it again with a growing delay. The engine keeps its thread and gets the new channel
  (`EngineCtl::Input`).
- Run modes of the engine (`RunMode`): `Full`; `Basics` while paused, which goes on with what Windows
  left to MacPadify (pointer, scrolling, pinch, secondary click), and while Windows could not be given
  scrolling or the secondary click back yet; `Off` when Windows has its gestures back.
- Orderly shutdown: flush the pending save, drop the input source, stop the engine and join it
  (it sends a final release-all), join the output thread (its own `release_all`), then restore
  Windows settings, remove the hook and the tray icon. All of it shares one deadline of 4 s, because Windows
  waits 5 s at sign-out: a step that hangs is left behind so that Windows' settings are still restored. The
  hook is removed on a thread of its own, because that waits for the hook's thread.
- Session and power: lock screen, sleep and resume reset the engine (all fingers lifted,
  buttons released). On sign-out or shutdown, `WM_ENDSESSION` waits for the orderly shutdown,
  so Windows settings are restored before the session ends.
- Crash leftovers: `windows-originals.toml` survives a crash, so `macpadify --restore-windows`
  (also part of `--uninstall`) can undo MacPadify's changes to Windows, unless the file is
  damaged. If the restore fails, the command exits 1. A failed write keeps the file for a
  retry; a damaged file is moved to `windows-originals.corrupt.toml` and must be handled by
  hand (WINDOWS_INTEGRATION.md §4).
- Retries: a failed settings save or side effect (touchpad write, autostart, pause hotkey,
  tray, suppressor) is forgotten before it is attempted and recorded only once it succeeded, so
  after a half-finished change even going back to the old value runs. It is retried on a timer with
  exponential backoff (1 s doubling, capped at 60 s), never in a loop, and noted under its setting
  meanwhile. A pause hotkey that another program owns is retried only with the next settings
  change. Due work runs before each message, so a busy inbox cannot hold it back. A failed save is attempted once more at
  shutdown.
- Backpressure everywhere, nothing unbounded on the hot path:
  - input → engine: 256 reports;
  - engine → output: 256 batches;
  - agent thread inbox (engine, IPC readers, tray): 64 messages. The engine thread never
    blocks on it: visualizer frames and gesture-log entries are dropped when it is full. A device
    list or panic notice that does not fit is kept (the latest of each kind) and offered again, at least
    every 50 ms, until it is delivered. IPC readers and the
    tray forwarder wait for room;
  - each IPC client: 64 messages. Frames and gestures are dropped when a client lags, and a
    client that stops reading control messages is disconnected; it reconnects and gets a
    fresh `Welcome`;
  - IPC: at most 4 clients; the next one is accepted once every handle of an earlier one is
    closed. A client the agent lets go of gets 2 s in all, from that moment, to read what is queued
    and hang up; then it is cut, also in the middle of a write. One that
    is evicted is cut at once, also in the middle of a write. Each message is at most 1 MiB. On Unix, each write syscall to a
    peer gets 5 s. A peer that accepts nothing is cut off after 5 s, so a client that stops
    reading releases its slot. A peer that takes a few bytes and then stalls can hold one message
    for up to about 10 s, and a peer that drains slowly can hold it longer, since each syscall
    gets its own 5 s. The UI applies the same deadline to its writes: an agent that stalls its
    reads for more than 5 s ends the UI's session, and the UI reconnects after 2 s. (The Windows
    pipe has no write deadline; there, a full client queue evicts the client, which cancels its
    pending write.)
- Single instance per session: the named mutex is held for the agent's lifetime. A second
  launch forwards `OpenSettings`, which focuses the existing window (`AgentToUi::Activate`)
  or starts one.
- Moved portable exe: an autostart entry or logon task that starts the executable this installation
  registered before is replaced by one with the current path. Entries of anything else under the same name
  are left alone until the user decides (WINDOWS_INTEGRATION.md §6).

---

## 9. Security and privilege

- Default: run as the normal user (`asInvoker`). Gestures then cannot drive elevated windows
  (UIPI). The UI offers "Work with administrator apps", which installs an elevated logon
  Scheduled Task (`WINDOWS_INTEGRATION.md` §6).
- `uiAccess=true` (signed binary in Program Files) is the long-term option; documented in
  `WINDOWS_INTEGRATION.md`, not required for v1.
- IPC pipe `\\.\pipe\MacPadify-<SID>-<session>`: current user + SYSTEM only, remote clients
  rejected, medium integrity label so the normal-user UI can reach an elevated agent
  (`WINDOWS_INTEGRATION.md` §9). Messages are schema-validated and size-capped; the agent never
  executes paths received over IPC except `Action::Launch` entries that already exist in saved
  settings.
- Unix socket (macOS dev loop, `--mock`): `<temp dir>/macpadify-<user>/macpadify.sock` (`mp-platform::ipc`).
  - `<user>` is `$USER`. Unset or empty means `default`. Each character outside `[A-Za-z0-9_-]`
    becomes `_`, and only the first 32 characters are kept. If that changed the name, `-` and an
    8-hex-digit FNV-1a hash of the raw name are appended, so two raw names never share a directory.
  - The temp dir must be sticky (mode `1000`), or owned by the current user and not writable by
    group or others. Otherwise nothing is placed there. A world-writable temp dir that we own is
    refused, because another user could rename the endpoint directory inside it. The temp dir is
    not probed. Its owner is compared with the uid from the endpoint directory's probe.
  - The endpoint directory must be a real directory, not a symlink, with mode exactly 0700
    (setuid, setgid and sticky bits are refused too) and owned by the current user. Both ends
    refuse anything else, so a socket another local user plants in a shared directory is never
    used. Ownership is measured with a probe file, since std has no `geteuid`.
  - `bind` replaces a socket only when two connects, 50 ms apart, are both refused. A live socket
    makes it fail with `AddrInUse`. Any other file at the path is an error and is not removed.
    Connects retry when a signal interrupts them.
  - Residuals of the stale check. On BSD-derived systems, macOS included, a listener whose accept
    backlog is full refuses connects, so a busy live agent can look stale and its socket can be
    orphaned. The 50 ms recheck narrows that window but does not close it. A bind that races
    another agent's startup, in the gap between the probe and the bind, can still orphan a
    listener. On Linux a blocking connect to a full backlog waits rather than failing. The agent
    accepts continuously, so none of this is expected in practice.
  - The socket file is 0600.
  - The directory permissions are the peer check. std has no stable peer-credential API, and
    `unsafe` stays in `windows/`.
  - The socket path must fit `sun_path` (104 bytes on macOS). A long `TMPDIR` makes `bind` fail
    with an error.

---

## 10. Versioning

- `Settings.version` (u32) with forward migrations in `mp-config::migrate`.
- `mp-ipc::PROTOCOL_VERSION` is 2. Protocol 2 added the edit reply correlation (`SetSettings.seq`,
  `SettingsApplied.reply_to`) and `Hello.window` (one settings window at a time). A protocol 1
  UI is refused with the same "Restart MacPadify to finish updating" path, because its replies
  cannot be told apart from another window's.
- `Hello` handshake rejects mismatches with a user-visible
  "Restart MacPadify to finish updating" message. The agent enforces it per connection
  (`mp-agent/src/session.rs`): until a `Hello` with the exact version arrives, every command
  except the one-shot launcher's `OpenSettings` is refused with `err-protocol-mismatch`, and no
  broadcast (status, devices, errors) is sent to the connection. The reader also bounds how long
  and how often a peer may fail the handshake (§2, IPC decode errors).
  One-shot clients that need a command (`Quit` on take-over) send `Hello` first.
- **Take-over across the upgrade.** `--uninstall` and `--restore-windows` stop a running agent by
  sending `Hello` (protocol 2, `window: false`) and then `Quit`. A protocol 1 agent refuses the
  `Hello` with `err-protocol-mismatch` and never sees the `Quit`, so the command cannot stop it
  and reports "the running MacPadify agent did not quit" after 5 s. Quit the old agent first
  (tray menu, or end the task), then run the maintenance command.
- **Window liveness messages** (protocol 2, unreleased, so no bump). `AgentToUi::Activate` carries
  `token: u64`; the settings window answers `UiToAgent::Activated { token }` from its UI thread.
  The agent drops a window that does not answer within 3 s, sending it
  `AgentToUi::Error { message_id: "err-settings-unresponsive" }` first; that window exits the
  process (UI_DESIGN.md §7 "Frozen window"). The check runs only on a user's Open Settings request.
- `.mprec` header carries its own format version.

---

## 11. Size, memory and performance budgets

These are targets, checked in CI where possible. Marked **VERIFY** until the first real
Windows build measures them.

| Budget | Target | How it is met |
|---|---|---|
| Download | one `macpadify.exe`, ≤ 20 MB (about 8 MB zipped), x64 and ARM64; CI enforces it for every build. The first target was 8 MB; measured: 17.4 MB. Most of it is Slint's text layout, with the word-break data that Japanese and Chinese need, and its SVG and image code | single binary; `opt-level="s"`, fat LTO, `codegen-units=1`, `strip`; Slint with the software renderer only (no OpenGL, Skia or femtovg); one TOML stack; no regex or env_logger |
| Install | none: no installer, no VC++ redistributable, no .NET/WinUI/WebView runtime | static CRT (`.cargo/config.toml`), manifest, icon and version info embedded by `build.rs` (no `rc.exe`) |
| Agent memory | ≤ 10 MB private working set, flat over days | inline contact arrays; reused scratch buffers; bounded channels; size-capped logs; UI-only data lives in the settings process |
| Settings window | ≤ 40 MB while open, 0 when closed | software renderer (no GPU driver in-process); models updated in place; process exits on close |
| Idle CPU | 0 wakeups while no finger touches | engine blocks without a deadline; no polling (the keyboard is looked at every 10 ms only during a drag's release delay); 1 ms timers only while a deadline is near or a release delay runs |
| Latency | report in → `SendInput` out ≤ 1 ms at p99 (engine work is µs) | no allocation, no locks and no disk I/O on the hot path; trace logging compiled out of release builds; above-normal thread priority; EcoQoS opt-out |
| Startup | agent ready ≤ 150 ms, window shown ≤ 300 ms | no runtime to load; settings read once |

"No allocation on the hot path" is measured for the pure core only (`mp-actions/tests/no_alloc.rs`):
assembler, engine and mapper in steady continuous gestures of the covered kinds, with a bounded
one-shot budget for building a key chord. The agent reuses its frame, event and device-id buffers,
also on timer ticks, and asks for the monitor's DPI only for motion. Its dispatch looks up the foreground app only
when an app rule exists, and then only at a gesture's `Begin`, for a one-shot gesture, and at
most every 250 ms during one; `MapContext` borrows the name. The gesture tee (only while the
Try-it log is open), the output channel, the logger and `SendInput` are not measured; neither are
latency or channel depth (review PERF-02).

Hot crates (`mp-core`, `mp-engine`, `mp-actions`, Slint's software renderer) are built at
`opt-level=3` inside the size-optimised profile; the settings window (`mp-settings`, mostly generated
glue that runs once or per click), the settings file code (`mp-config`, `toml`) and the window's input,
clipboard and screen reader glue (`winit`, `arboard`, `accesskit_*`) at `opt-level="z"`. `panic = "unwind"` stays, because recovering
from an engine panic is worth the small size cost.
