# MacPadify

macOS-style trackpad gestures for Windows Precision Touchpads, in Rust.
Repository: https://github.com/cyfung1031/MacPadify

A ground-up redesign inspired by
[ThreeFingerDragOnWindows](https://github.com/ClementGre/ThreeFingerDragOnWindows) by Clément
Grennerat (MIT). No code is copied from it; its behaviour is documented in
`references/threefingerdragonwindows.md`.

**Status: alpha, awaiting hardware verification.** The platform-independent core (ROADMAP P1)
is implemented and tested: frame assembly, contact tracking, the arbiter, three-finger drag, tap,
swipe and edge swipe, the action mapper, settings validation and migration, the agent, the IPC
protocol and the settings window. The Win32 backend (P2–P4) is implemented and compiled for x64
and ARM64: Raw Input from Precision Touchpads, `SendInput` with an emergency button release, the
single-instance mutex, the named pipe, the tray, Windows' own touchpad settings with restore,
autostart and the elevated logon task. It has not yet been checked on real touchpads; the items
to check are marked **VERIFY** in `docs/WINDOWS_INTEGRATION.md`. The P5 recognizers (scroll,
pinch, rotate, thumb pinch, pointer, click) are inert stubs, so Windows keeps handling those.
Progress per phase: `docs/ROADMAP.md`.

## Try a test build

Testers: start with `docs/ALPHA_TESTING.md` (setup, recovery commands, checklist, what to
report). Pre-releases are published by the manual `Pre-release` workflow (`.github/workflows/prerelease.yml`)
and listed under GitHub Releases as test builds. They are not code-signed. If MacPadify leaves
Windows' touchpad settings changed, run `macpadify --restore-windows`; `macpadify --uninstall`
also removes autostart. Set `MACPADIFY_LOG=debug` to get a detailed log for a bug report.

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

One file, no installer: `macpadify.exe` (x64, ARM64 or 32-bit x86) runs on a clean Windows 10/11 machine.
Put a `MacPadifyData` folder next to it for fully portable mode; otherwise settings go to
`%APPDATA%\MacPadify`. `macpadify --uninstall` undoes autostart and puts back the Windows touchpad settings
MacPadify changed, unless its saved originals file is damaged; then the command says which
file to check by hand (`docs/WINDOWS_INTEGRATION.md` §4). Size, memory and latency budgets: `docs/ARCHITECTURE.md` §11.

## Command line

```
macpadify                         start the agent and open settings
macpadify --background            start the agent only (autostart uses this)
macpadify --settings              open the settings window
macpadify --restore-windows       stop MacPadify and restore Windows' touchpad settings
macpadify --uninstall             --restore-windows, and remove autostart and the logon task
macpadify --help, -h              show the options
macpadify --version               show the version
macpadify --mock [--script f.mprec] [--loop]    mock platform, see docs/TESTING.md
```

Run `--restore-windows` and `--uninstall` from your own account. Started with another account's password, they
change nothing and say so.

At most one of `--settings`, `--restore-windows`, `--uninstall`, `--help` and `--version` may be
given, and none of them takes `--background`, `--mock`, `--script` or `--loop`. `--script` needs
`--mock`, and `--loop` needs `--script`. Each option may be given once. A wrong command line exits
with code 2, and, when a logs folder can be resolved, the message is appended to
`logs/cli-errors.log`. The message is shown on the console, or in a message box in the Windows
release build; in the Windows release build a `--background` run only logs it, since nobody is watching a background run.

## Develop (macOS/Linux or Windows)

```bash
cargo test --workspace
cargo check --workspace --target x86_64-pc-windows-msvc
MACPADIFY_CONFIG_DIR=/tmp/tf cargo run -p macpadify -- --mock     # mock agent + settings window
cargo build --release -p macpadify --target x86_64-pc-windows-msvc   # on Windows: the release exe
```

Find work: `grep -rn 'todo!("\[P1\]' crates`.
