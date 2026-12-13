# MacPadify

macOS-style trackpad gestures for Windows Precision Touchpads, in Rust.
Repository: https://github.com/cyfung1031/MacPadify

A ground-up redesign inspired by
[ThreeFingerDragOnWindows](https://github.com/ClementGre/ThreeFingerDragOnWindows) by Clément
Grennerat (MIT). No code is copied from it; its behaviour is documented in
`references/threefingerdragonwindows.md`.

**Status: P0 skeleton.** Every crate, type, trait, setting, message and screen exists; behaviour
is filled in phase by phase (`docs/ROADMAP.md`). Unfilled pieces are `todo!("[Pn] …")`.

## Start here

1. `docs/ARCHITECTURE.md` — processes, threads, crates, data flow.
2. `docs/SETTINGS_SPEC.md` — every option (mirrors `crates/mp-config/src/schema.rs`).
3. `docs/GESTURE_ENGINE.md` — recognizers and the three-finger-drag state machine.
4. `docs/UI_DESIGN.md` — the Slint settings app; open `docs/ui-design.html` in a browser for the interactive mockup.
5. `docs/WINDOWS_INTEGRATION.md` — Win32 per platform trait; items marked **VERIFY**.
6. `docs/ROADMAP.md` — what to fill next, and how to know it's done.
7. `references/` — how Windows, the touchpad hardware, macOS and prior projects actually
   behave. Read the matching file before implementing a piece.

## Layout

```
crates/
  mp-core       types, FrameAssembler, .mprec recordings          (pure)
  mp-config     Settings schema, validation, Windows system plan   (pure)
  mp-engine     gesture recognizers + arbiter                       (pure)
  mp-actions    gesture → keys / mouse / wheel                      (pure)
  mp-ipc        agent ⇄ UI protocol + framing                       (pure)
  mp-platform   OS traits, IPC transport; windows/ (Win32) and mock/ (any OS)
  mp-agent      agent mode    (tray, input, engine, output, IPC server)
  mp-settings   settings mode (Slint UI, software renderer)
  macpadify     macpadify.exe — the one shipped, portable executable
  mp-replay     macpadify-replay (dev tool: inspect/replay recordings)
docs/           MacPadify's own design specs
references/     how external systems and prior projects behave
fixtures/       recorded touchpad sessions for replay tests
```

## Ship

One file, no installer: `macpadify.exe` (x64 or ARM64) runs on a clean Windows 10/11 machine.
Put a `MacPadifyData` folder next to it for fully portable mode; otherwise settings go to
`%APPDATA%\MacPadify`. `macpadify --uninstall` undoes autostart and puts back the Windows touchpad settings
MacPadify changed, unless its saved originals file is damaged; then the command says which
file to check by hand (`docs/WINDOWS_INTEGRATION.md` §4). Size, memory and latency budgets: `docs/ARCHITECTURE.md` §11.

## Develop (macOS/Linux or Windows)

```bash
cargo test --workspace
cargo check --workspace --target x86_64-pc-windows-msvc
MACPADIFY_CONFIG_DIR=/tmp/tf cargo run -p macpadify -- --mock     # mock agent + settings window
cargo build --release -p macpadify --target x86_64-pc-windows-msvc   # on Windows: the release exe
```

Find work: `grep -rn 'todo!("\[P1\]' crates`.
