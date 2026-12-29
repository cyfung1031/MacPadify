# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Until 1.0, minor versions may
include breaking changes.

## [Unreleased]

Windows input, output, the settings window and system integration are not implemented yet. See
`docs/ROADMAP.md` for the phases.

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

- Three-finger drag: a key press, or pointing with one or two fingers, ends the release delay.

### Changed

- `dragging.continue_with_one_finger` is on by default, and includes two fingers.
- A long touch on a touchpad that reports lifts survives report gaps of up to 120 ms.
- Performance: command batches and event buffers are inline, and a test checks that the
  three-finger drag path does not allocate (#10).
- Settings load cannot fail. Unreadable or invalid content falls back to defaults (#11).
- Protocol: the IPC wire shape is kept stable, and unknown app-rule fields are preserved.

- A three-finger tap stays with Windows until Look up or `tap_three` has an action that does something.
- Pause and resume do nothing while MacPadify is off in the settings.
- `macpadify-replay run` applies per-touchpad settings and prints its assumptions; unknown, repeated or
  incomplete options are errors.
- Smaller and lighter: about 15 % less private memory in the idle agent, no allocation on timer ticks, no
  rewrite of unchanged settings, a smaller settings window and tighter zips.

### Fixed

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
