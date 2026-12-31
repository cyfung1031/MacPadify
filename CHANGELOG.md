# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Until 1.0, minor versions may
include breaking changes.

## [Unreleased]

All features of the settings window are implemented. Nothing in this release has been verified on touchpad
hardware yet. See `docs/ROADMAP.md` for the phases.

### Added

- Cargo workspace with all crates, the core types and traits, the settings schema with defaults
  and validation, the agent-UI protocol, the Slint settings shell, the mock platform and the
  design docs (P0).
- GitHub Actions CI: format, clippy and tests on Linux, Windows cross-checks for x64 and ARM64, a
  native Windows clippy, test and release build, and a Rust 1.95 minimum-version check (#2).
- Pure core (P1):
  - `FrameAssembler` for hybrid and partial HID reports, and `.mprec` recording read and write;
  - `ContactTracker`, `Arbiter`, the three-finger drag state machine, and the tap, swipe and
    edge-swipe recognizers;
  - the action mapper, transfer curves and key-chord parsing;
  - versioned settings migrations and a settings store;
  - length-prefixed framing and the agent-UI protocol (#1).
- Synthetic end-to-end tests from raw reports to output commands, boundary tests, and
  deterministic fuzzing of the whole pipeline (#11).

- Every gesture and option of the settings window (P5):
  - MacPadify's own pointer (macOS-like acceleration, also per touchpad), scrolling with momentum, pinch
    zoom and two-finger page swipe; Windows' engines stay the default;
  - rotate, Launchpad and Show Desktop with thumb and three fingers, the three-finger click, force click,
    the bottom-left right-click corner, drag lock and strict palm rejection;
  - Look up: a three-finger tap shows what the word under the pointer means in a small window beside it, from
    Wiktionary. The word is sent only on that gesture and never logged;
  - an editor for actions of your own (a shortcut that can be recorded, a mouse click, or a program, file or
    link), rules per app, and a Try it sheet with a card to drag, text to select and scroll, and a
    picture to zoom.
- A switch for each group of features (Point & Click, Scroll & Zoom, More Gestures, Dragging), at the top of its
  tab and together under General. A group that is off is left to Windows with the user's own settings. With only
  Dragging on, the three-finger swipe is the one Windows setting MacPadify changes.
- Presets for these switches under General: Three-finger drag only, Essentials and Full Mac-style trackpad.
- The first start asks for the three-finger drag only or the full set. Until then nothing is saved and nothing
  in Windows changes. Closing the window without choosing starts with the three-finger drag only. "Start over"
  asks again, and a damaged settings file is replaced by the three-finger drag only.
- Polish (P6):
  - the settings window, the tray menu and messages in English, French, Japanese, and Simplified and
    Traditional Chinese; the language follows Windows or is picked under General;
  - illustrated cards for the dragging style; previews stand still when Windows' animations are off;
  - an icon and version information in the exe, and Slint's attribution under General, About;
  - release workflows sign the exe when the repository has a certificate;
  - CI checks the size of the exe and runs it on Windows; a manual soak test workflow.
- Three-finger drag: a key press, or pointing with one or two fingers, ends the release delay.

### Changed

- Desktops move with the fingers, like on a MacBook: four fingers left or right pull the next desktop in, going
  back lets it return, and a short flick is enough. Where Windows cannot do that, the desktop changes as before.
- Going back down with the same fingers closes the Task View they opened.
- A swipe that is broken off, also by quitting or pausing, leaves the desktop as it was.
- While Windows' touchpad settings cannot all be changed or restored, each gesture is done by the one side that
  has it: nothing is done twice, and MacPadify keeps up scrolling, pinch zoom and the secondary click until
  Windows has them back. Before, scrolling could stop when the saved original settings were damaged.
- Smart zoom zooms in at the pointer and then out again. It only reset the zoom before.
- App Exposé shows the windows of the app in front, side by side, to pick one. It was Task View before.
- The first start offers the Mac-style pointer and gliding scroll with the full set, on unless you turn it off.
- If MacPadify is killed, Windows gets its scrolling, clicks and gestures back within seconds.
- Pointer, scrolling and pinch zoom are three separate choices at the top of their panes, each Windows' or
  MacPadify's. Mac-style scrolling no longer takes the pinch zoom along.
- Switching MacPadify off no longer stops scrolling, pinch zoom or right-clicks on Windows versions that take
  them back only after a sign-out: MacPadify goes on with these until then, and says so.
- One Windows setting that cannot be read no longer keeps the others from being changed.
- With several touchpads, a gesture on one no longer swallows a click on another.
- A mouse hook that hangs does not hold up quitting or restoring Windows' settings.
- The Try it log names each gesture once, in words. It listed every step in developer terms.
- The size budget of the exe is 20 MB. The target of 8 MB was never met (17.4 MB before translations).
- `dragging.continue_with_one_finger` is on by default, and includes two fingers.
- A long touch on a touchpad that reports lifts survives report gaps of up to 120 ms.
- Performance: command batches and event buffers are inline, and a test checks that the
  three-finger drag path does not allocate (#10).
- Settings load cannot fail. Unreadable or invalid content falls back to defaults (#11).
- Protocol: the IPC wire shape is kept stable, and unknown app-rule fields are preserved.

- A three-finger tap is Look up by default. It stays with Windows when neither Look up nor `tap_three` has
  an action.
- With smart zoom on, a two-finger tap right-clicks a moment later: MacPadify first waits for a second tap.
- While paused, and in an app whose gestures are turned off, MacPadify's own pointer, scrolling, pinch and
  secondary click go on, because Windows' are off.
- Pause and resume do nothing while MacPadify is off in the settings.
- `macpadify-replay run` applies per-touchpad settings and prints its assumptions; unknown, repeated or
  incomplete options are errors.
- Smaller and lighter: about 15 % less private memory in the idle agent, no allocation on timer ticks, no
  rewrite of unchanged settings, a smaller settings window and tighter zips.

### Fixed

- Each swipe to another desktop left a Windows handle open until MacPadify was closed.
- On Windows 11 a four-finger swipe or a three-finger tap did two things, Windows' and MacPadify's, until the
  first sign-out. Windows now follows the changed settings at once. Where it does not say so, these gestures
  stay with Windows until the sign-out.
- Smart zoom no longer opens a right-click menu on its first tap.
- The touchpad is heard again after its input channel broke off; Windows has its gestures back meanwhile.
- Quitting at sign-out has one deadline of 4 s, so Windows' touchpad settings are restored in time.
- Haptic settings are written only for a touchpad that has the hardware.
- The tray icon comes back after a slow restart of Explorer, and lock/unlock is registered again when
  Windows refused it at first.
- Notification Center opens the Action Center (Win+A) on Windows 10.
- Windows has its three- and four-finger gestures back while every connected touchpad is switched off.
- A setting that MacPadify cannot take over because its mouse hook is missing stays with Windows, and says so.
- The first click on "Fine tuning" opens it.
- Cursor jumps caused by wrong finger positions, swapped contacts and touchpads that multiply
  horizontal motion by 8.
- Three-finger drags started by a palm during a two-finger scroll, or by a thumb resting on the
  side of the pad.
- Touchpads that send one contact per report and repeat the contact count.
- Fingers were lifted when the engine thread woke late, although their reports were queued.
- Touchpads that send a position more than once keep all of their motion.
- Engineering audit of 27 Dec 2026 (MP-01 to MP-30):
  - recovery: mock runs cannot touch the saved Windows originals, empty or unknown files count as damaged,
    each original is restored where it was read, and a half-failed change is always reconciled;
  - input: the master switch outranks resume, a failed release of buttons stays owed, a second touchpad
    cannot release a drag, and late processing no longer splits a touch;
  - Windows: administrator mode really restarts the agent and is verified, autostart changes are read
    back, a failed touchpad query is retried, a taken hotkey keeps the old one, and the slowest tracking
    speed is valid;
  - settings files that cannot be used change nothing until the user decides;
  - IPC: Try it ends with its window, no busy accept loop, final errors are readable, evicted clients
    are cut off, and stale edits never cross a reconnect;
  - recording: the picked touchpad, a real time limit, no hang on write errors, honest results;
  - the 32-bit package links the C runtime statically, and every package is checked for it.
- Review of those fixes (PR #66):
  - swapping the mouse buttons during a drag, then clicking on a second touchpad, no longer leaves the
    dragged button held;
  - a failed change of the administrator mode returns to the actual previous state, tries to start MacPadify
    again, and says what went wrong and what is left to do. Nothing is changed while an edit is unsaved or
    when Windows does not say how MacPadify starts now;
  - an entry at sign-in is replaced or removed only when it is this installation's own, or the user approves
    that change of that entry; a second entry is asked about separately. A logon task whose user cannot be
    told is left alone. After moving a copy registered by an earlier build, choose "Replace it" once;
  - a settings window that stops reading is cut off within 2 s of its removal, also in the middle of a
    message;
  - a damaged settings file that cannot be backed up or replaced keeps MacPadify off, instead of running on
    defaults;
  - unplugging the recorded touchpad always ends the recording, also when MacPadify is busy or the touchpad
    is back at once, and an empty recording says why;
  - the touchpad picked in the window stays picked when another one is plugged in or out;
  - administrator mode works when the path of MacPadify has characters outside the console code page.
- "Work with administrator apps" approved with another account's credentials is refused with a message,
  instead of starting a second agent for that account on the same touchpad. The switch goes back when that
  message is closed, and the log says why. A saved "on" that is not in effect can be turned off without a
  prompt.
- `--restore-windows` and `--uninstall` started with another account's credentials are refused, instead of
  working on that account's settings. The saved Windows originals name the account they belong to, and no
  other account uses or deletes them, also in a shared portable data folder where both run at once.
  `--uninstall` then still removes this account's entry at sign-in.
- Engine semantics (#12):
  - a thumb is latched when three fingers land above it, and promoted only on joint motion;
  - resting thumbs are not counted as fingers;
  - a backward clock cannot stretch the drag arming window.
- Engine drag arming and release timing (#4):
  - drag arming ignores jumps;
  - releases are stamped at their deadline.
- IPC (#12): recoverable frame errors are skipped instead of closing the connection, and both the
  pre-handshake and post-handshake error handling are bounded.
- Assembler: an idle device drops its scan base after a silence gap.
- Lints: workspace clippy and rustfmt are clean.
