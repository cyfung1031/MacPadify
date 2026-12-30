# MacPadify — Fill Order

Every `todo!("…")` in the code names its phase tag (`[P1]`, `[P2]` …). Grep them:

```bash
grep -rn 'todo!("\[P1\]' crates
```

Each phase ends with: `cargo test --workspace` green, `cargo check --target
x86_64-pc-windows-msvc` green, and the listed manual checks on Windows.

## P0 — Skeleton (done)
Workspace, all crates, all types, traits, settings schema with defaults/validation, IPC
protocol, Slint shell with all tabs and rows bound, mock platform, docs.

## P1 — Pure core (macOS-doable) (done)
- `mp-core::assembler` (hybrid mode), `record` read/write.
- `mp-engine`: tracker, arbiter, `ThreeFingerDrag`, `Tap`, `Swipe`, `EdgeSwipe`.
- `mp-actions`: mapper, transfer curves, key-chord parsing.
- `mp-config`: migrations (`system_plan` is already implemented; values marked VERIFY need hardware).
- Synthetic tests from `testkit`.

## P2 — Windows input/output (needs Windows)
Status: implemented, awaiting the manual checks below. The agent threads are wired, the Win32
pieces below are written (no `todo!("[P2]")` remains) and their portable parts are unit-tested.
Recording works from the settings window (General → Diagnostics → Record a gesture) and from
`macpadify-replay record`; the fixture list still needs recording on hardware.
- `rawinput.rs`, `sendinput.rs` (incl. `emergency_release`), `instance.rs`, `tray.rs` (incl.
  session/power/end-session events), `perf.rs`, agent threads wired; log level from settings.
- `macpadify-replay record` working; record the fixture list in `TESTING.md`.
- Manual: 3-finger drag moves windows, selects text, works in MacPadify's own window; device
  hot-plug; stuck-button guard (kill engine mid-drag → button released); lock the screen and
  sleep mid-drag → nothing stays pressed; Task Manager shows the agent not in efficiency mode.
- Measure and record the budgets in ARCHITECTURE.md §11 (exe size, private bytes, idle wakeups).

## P3 — Settings UI end-to-end
Status: the view model, every row, offline-safe edits, the one-window rule and the live
visualizer work against the mock platform. `pipe.rs` (the Windows transport) is implemented
(overlapped, per-user SDDL, server-owner check); the manual checks remain.
- `pipe.rs` (named pipe + SDDL), vm, every row live; Try-it sandbox; live visualizer;
  `Activate` brings the window to the front.
- Manual: every row changes behaviour without restart; warnings shown on conflicts.
- Manual (Windows): hold a title-bar drag on the settings window for 10 s, click Open Settings
  from the tray during the drag, and confirm the window is not replaced (UI_DESIGN.md §7
  "Frozen window": the reply is expected to be delivered in the modal loop).

## P4 — System integration
Status: implemented, awaiting the manual checks below. The logon task is created with
`schtasks` and task XML, and read through `ITaskService`.
- `system_touchpad.rs` (SPI + registry), originals restore, autostart (self-healing path),
  elevation task, `--apply-elevation`.
- Manual: Windows gestures switch off/on with MacPadify enabled/disabled; works with an
  elevated Task Manager when "Work with administrator apps" is on.

## P5 — Advanced engines
Status: implemented and covered by unit, pipeline and fuzz tests; not run on a touchpad yet.
- `Scroll` (macpadify engine + momentum), `Pinch`, `Rotate`, `ThumbPinch`, `Pointer`, `Click` (corner,
  three fingers, force click), drag lock, strict palm rejection, Look up, smart zoom without a stray
  menu, the action editor, the app rules editor, the Try-it playground, per-device tracking speed.
- Every option in the settings window has an effect. The numbers of the new recognizers and curves
  are judgements from the references, named constants to calibrate later.

## P6 — Polish
Status: implemented. Open: a certificate for signing, and the checks that need a touchpad or days of time.
- Gesture previews (still when Windows' animations are off), illustrated dragging styles, five languages,
  exe icon and version info.
- A switch per group of features, down to the three-finger drag alone (SETTINGS_SPEC.md §1.1), presets for them,
  and a first start that asks before it changes anything (§1.2).
- Windows CI: size budget, imports, icon, version and manifest are checked, and the release executable runs
  (`.github/scripts/smoke.ps1`, TESTING.md §6). The manual `Soak test` workflow does it for up to 5 hours.
- Code signing: the release workflows sign when the repository has a certificate (WINDOWS_INTEGRATION.md §8).
- Distribution is the portable `macpadify.exe` (zip with an optional `MacPadifyData` folder).
  An installed edition (uiAccess, Program Files) is optional (open question 6).

## Open questions (decide before the phase that needs them)

| # | Question | Needed by | Current default |
|---|---|---|---|
| 1 | What does "Look up" do on Windows? No system dictionary lookup exists. | P1 | Decided: a small window with the meanings from Wiktionary, and a link to a web search (`WINDOWS_INTEGRATION.md` §2). Open: a dictionary in the user's language |
| 2 | Relative vs absolute `SendInput` moves for drag (relative is affected by Windows pointer speed / "Enhance pointer precision"). | P2 | relative |
| 3 | Which PrecisionTouchPad registry changes apply live, and exact `*FingerSlideEnabled` semantics. | P4 | Measured on Windows 11 25H2: three- and four-finger settings apply once the shell is told (`WINDOWS_INTEGRATION.md` §4). Elsewhere: write 0 = off, broadcast, and say that it may need a sign-out |
| 4 | Smart zoom requires owning two-finger tap (SETTINGS_SPEC.md §9.7). | P5 | Decided: MacPadify owns it while smart zoom is on |
| 5 | Slint licence (GPLv3 or royalty-free with attribution) acceptable? Fallback egui. | P3 | Slint, royalty-free; attributed under General, About, and in the README |
| 6 | Ship an installed edition at all (MSIX for Store/auto-update, or MSI for uiAccess in Program Files) next to the portable exe? | P6 | portable exe only |
| 7 | Auto-update for the portable exe: none, "new version" notice from a release feed, or self-replace? | P6 | none |
