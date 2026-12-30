# MacPadify — Testing (including developing without Windows)

## 1. What runs where

| Crate | macOS/Linux | Windows |
|---|---|---|
| mp-core, mp-config, mp-engine, mp-actions, mp-ipc | build + test | build + test |
| mp-platform (mock) | build + test | build + test |
| mp-platform (windows) | `cargo check --target x86_64-pc-windows-msvc` only | build + test |
| mp-agent | runs with mock platform (scripted input, logged output) | real |
| mp-settings | runs, connects to mock agent over local socket | real |
| macpadify (bin) | `macpadify --mock` = agent + settings window; lifecycle commands | real |
| mp-replay | full | full (+ `record`) |

Commands:

```bash
cargo test --workspace
cargo check --workspace --target x86_64-pc-windows-msvc
MACPADIFY_CONFIG_DIR=/tmp/tf cargo run -p macpadify -- --mock                # agent + settings window
MACPADIFY_CONFIG_DIR=/tmp/tf cargo run -p macpadify -- --mock --background   # agent only
cargo run -p macpadify -- --settings                           # a second window against it
cargo run -p macpadify -- --mock --script my.mprec --loop      # replay a recording as input
cargo run -p mp-replay -- run my.mprec [--settings s.toml]     # what the agent would do
cargo run -p mp-replay -- run my.mprec --mode raw --dpi 144 --app code.exe   # other assumptions
cargo run -p mp-replay -- record my.mprec --note "3-finger drag" --seconds 20   # Windows only
```

A mock run keeps its saved Windows originals in `mock/` inside the data folder, so it cannot touch the
real ones. It still shares `settings.toml`; use `MACPADIFY_CONFIG_DIR` to keep that apart too.

`run` reads the settings like the agent (migrated and normalized, never rewritten; a file the agent
would refuse is an error) and applies the settings of the recorded touchpad. `--mode agent` (default)
prints nothing for a touchpad or a MacPadify that is switched off; `--mode raw` ignores that. DPI
(96) and the foreground app (unknown) are not in a recording: the first line of the output lists what
was assumed. Wrong options exit with 2 before any file is opened or created.

Recordings come from two places, both writing raw reports of one Precision Touchpad: the settings
window (General → Diagnostics → **Record a gesture**, the touchpad picked at the top, at most 5
minutes, saved to `recordings/recording-<UTC time>.mprec` in the data folder) and
`macpadify-replay record` (the first touchpad). Both say so when a recording is incomplete.
Reports are recorded before pause and per-device filtering, so a replay sees what the pad sent.
No recordings are committed yet: `fixtures/` gets them once they are recorded on hardware (§3).
Until then `--mock` without `--script` runs a pad that never touches.

Lifecycle checks that run on macOS with the mock (no Windows needed):
- a second `macpadify --mock --background` exits 0 while the first keeps running;
- `macpadify --uninstall` makes the running agent quit cleanly (log shows `ReleaseAll`, then
  restore and tray removal) and exits 0 (exits 1 with a message when the restore fails);
- with a `MacPadifyData` folder next to the binary, `settings.toml` and `logs/` land there.

## 2. Recording format `.mprec` (JSON Lines, `mp-core/src/record.rs`)

```
{"mprec":1,"device":{...DeviceInfo...},"created":"2026-12-06T10:00:00Z","note":"..."}
{"device":1,"t":1203,"scan_time":12,"contact_count":2,"contacts":[{"id":0,"x":412,"y":233,"tip":true,"confidence":true,"width":null,"height":null},…],"button":false}
...
```
Raw (pre-assembler) reports are stored so the assembler is covered by replay too. A line is at most
64 KiB, line ending included. The writer refuses a header (its note) that would be longer, before it
creates the file.

## 2a. Windows code without Windows

The decisions behind the Win32 calls are in portable modules of `mp-platform` that every platform
tests: `inject` (held buttons, owed releases), `probe` (device queries), `startup` (whose autostart entries),
`hotkey_slot` (replacing the hotkey) and `hid`. `windows/` turns them into system calls.

## 3. Golden tests

A golden runner (to create in P2, once fixtures exist, next to the replay tests in
`mp-replay/tests/`) iterates `fixtures/*.mprec`; for each, runs
assembler → engine → mapper with `fixtures/<name>.settings.toml` (or defaults) and compares
the event+command stream to `fixtures/<name>.events` (one `Debug` line per event).
`MP_BLESS=1 cargo test` rewrites goldens; review diffs in PRs.

Fixtures to record on hardware first (ROADMAP phase 2):
`tap1`, `tap2`, `tap3`, `twofinger_doubletap`, `scroll_v_fling`, `pinch_in_out`,
`three_finger_drag_basic`, `three_finger_drag_lift_replace`, `three_finger_drag_to_two`,
`swipe4_up/down/left/right`, `edge_right`, `thumb_pinch_in/out`, `palm_while_typing`,
`hybrid_mode_device` (a pad that sends partial reports).

## 4. Synthetic fixtures

Until real recordings exist, `mp-engine/src/testkit.rs` generates frames at the 8 ms report
period (positions in mm):

```rust
let frames: Vec<Frame> = Script::new()
    .down(&[Vec2::new(30.0, 30.0), Vec2::new(45.0, 30.0), Vec2::new(60.0, 30.0)])
    .hold_ms(60)                           // settle
    .move_all(Vec2::new(20.0, 0.0), 200)   // every finger, linearly
    .press(true)                           // physical button
    .up(1)                                 // lift the most recent finger
    .up_all()
    .frames();
```

`mp-replay/tests/replay.rs` checks deadline order on synthetic raw recordings
(`mp-replay/tests/common/mod.rs`): `mp_replay::replay` and the agent drive the same
`mp_engine::DevicePipeline`, so every lift, tap window and release delay fires at its own time.

`mp-actions/tests/pipeline.rs` is the end-to-end check that needs no recordings. It synthesizes raw
HID reports on the mock pad, runs them through assembler → engine (default settings) → mapper, and
asserts the exact event and `OutputCommand` stream for each gesture: drag press, move and
release, lift-and-replace, silence, swipes, taps, edge swipe, and the no-output cases. It lives in
mp-actions because that crate already depends on mp-core, mp-engine and mp-config.

`mp-actions/tests/no_alloc.rs` runs the same pipeline under a per-thread counting allocator. A
three-finger drag must allocate nothing on any step. A four-finger swipe may allocate only on the
one step that emits its discrete event, where the key chord is built (ARCHITECTURE.md §11).

## 5. Manual acceptance on Windows (checklist in ROADMAP per phase)
Each phase lists observable checks (e.g. "drag a window by its title bar with 3 fingers,
including MacPadify's own settings window").

## 6. Release checks (Windows CI, P6)

On every push and pull request (x64), and in the release workflows where noted:
- `check-exe.ps1` (all release builds): size within the budget of ARCHITECTURE.md §11; icon, version
  information and manifest are there.
- `check-imports.ps1` (all release builds): only system DLLs, no C runtime.
- `sign.ps1 -Test`: signing works, with a throwaway certificate.
- `smoke.ps1`: the release executable runs from a folder with `MacPadifyData`. The mock agent replays
  `smoke.mprec` for three minutes, and its memory and handles must stay flat. The settings window opens in each
  language and closes; its pictures are the artifact `smoke-pictures`. The real agent starts and registers
  itself, a second start gives way, and `--uninstall` stops it and leaves nothing behind.

The manual `Soak test` workflow runs `smoke.ps1` for up to 5 hours; hosted runners stop after 6. Beside it,
`e2e/touchpad.cpp` does random gestures for as long, with fingers that join, leave and fall silent, and a touchpad
that is unplugged: no button or key may stay down, drag and swipe must still work, and memory stays flat. A 24 h run
needs a machine of your own: `smoke.ps1 macpadify.exe -Minutes 1440`.

- `e2e/touchpad.cpp` (`windows-11-arm`, ARM64): the release executable runs with a simulated precision touchpad.
  Four fingers left, right, up and down, half-way and back, flicks, a thumb that joins a drag, and the closing and
  opening hand each do one thing, once. Windows' swipes are off at once and back at once. The pictures are the
  artifact `gesture-pictures`. Only client Windows has simulated touchpads, so this cannot run on `windows-latest`.

The simulated contacts are clean, and hosted runners have developer tools installed: how gestures feel, real
touchpads and a truly clean Windows are not covered. Scripts are in `.github/scripts/`.

**CI.** `.github/workflows/ci.yml` runs on pushes to `main` and on every pull request. Every job uses `--locked`,
checks out the exact commit under test (the repository uses the SHA-256 object format, so
`actions/checkout` is not used), and has a timeout (30 minutes; 45 on Windows).
- Linux: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
  `cargo test --workspace --locked`, and `cargo doc --workspace --no-deps --locked` with `RUSTDOCFLAGS=-D warnings`.
- Cross-check (Linux): `cargo check --workspace --locked` for `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc`,
  and `cargo doc --workspace --no-deps --locked --target x86_64-pc-windows-msvc` with `RUSTDOCFLAGS=-D warnings`,
  so intra-doc links in `cfg(windows)` code are checked.
- Windows (`windows-latest`): `cargo clippy --workspace --all-targets --locked -- -D warnings` (covers `cfg(windows)` code),
  `cargo test --workspace --locked`, then `cargo build --release --locked -p macpadify`;
  the checks of §6 follow, and `macpadify.exe` is uploaded as the `macpadify-windows-x64` artifact.
- Gestures (`windows-11-arm`): `e2e/touchpad.cpp` (§6), then `cargo test -p mp-platform --locked`.
- MSRV (`rust-version` in the workspace `Cargo.toml`, currently 1.95): `cargo check --workspace --all-targets --locked`,
  and the same command with `--target x86_64-pc-windows-msvc`. Slint requires a recent toolchain, so the MSRV is set by it,
  not by the P0 target.
- Supply chain: `cargo-deny check` (advisories, licenses, bans, sources) with `deny.toml` at the repo root,
  against the committed `Cargo.lock`.
