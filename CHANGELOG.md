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

### Fixed

- Cursor jumps caused by wrong finger positions, swapped contacts and touchpads that multiply
  horizontal motion by 8.
- Three-finger drags started by a palm during a two-finger scroll, or by a thumb resting on the
  side of the pad.
- Touchpads that send one contact per report and repeat the contact count.
- Fingers were lifted when the engine thread woke late, although their reports were queued.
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
