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
Status: `Scroll`, `Pinch`, `Rotate`, `ThumbPinch`, `Pointer` and `Click` exist as inert
`stub_recognizer!`s that propose nothing; the tracker already classifies pinch thumbs.
- `Scroll` (macpadify engine + momentum), `Pinch`, `Rotate`, `ThumbPinch`, `Pointer`,
  bottom-left secondary click (the `hook.rs` suppressor already swallows touchpad motion and
  wheel), the app rules editor, per-device tracking speed (per-device name, on/off,
  three-finger drag on/off and drag speed/acceleration are done).
- Exit item: when `Click`, `Rotate` or `ThumbPinch` work, set `ENGINE_CLICK_READY`,
  `ENGINE_ROTATE_READY` or `ENGINE_THUMB_PINCH_READY` (`mp-config::system_plan`). Until then
  the settings window marks their rows "later version" (SETTINGS_SPEC §9), and
  `secondary_click = bottom_left` keeps Windows' two-finger tap right-click on.
- Exit item: when `Pointer` / `Scroll` work, set `ENGINE_POINTER_READY` / `ENGINE_SCROLL_READY`
  (`mp-config::system_plan`); until then choosing the MacPadify engines changes nothing and
  the settings window shows them as unavailable.
- Exit item: when `Pinch` and the mapper emit zoom, set `ENGINE_PINCH_READY` to `true`
  (`mp-config::system_plan`). Then re-check the zoom gate, the `warn-zoom-macpadify-pinch`
  advisory and its text (`en-US.ftl`, `vm.rs`), SETTINGS_SPEC §3 and §9 rule 4, and the two
  shipped-state tests (`shipped_plan_keeps_windows_pinch_zoom_under_macpadify`,
  `shipped_build_stays_silent_about_pinch`), which fail on purpose at that flip.

## P6 — Polish
- Gesture previews, i18n (5 languages), exe icon + version info, code signing, Windows CI
  (x64 + ARM64 release builds: the manual `Pre-release` workflow builds both, size budget gate, clean-VM run, 24 h soak test; TESTING.md §6).
- Distribution is the portable `macpadify.exe` (zip with an optional `MacPadifyData` folder).
  An installed edition (uiAccess, Program Files) is optional (open question 6).

## Open questions (decide before the phase that needs them)

| # | Question | Needed by | Current default |
|---|---|---|---|
| 1 | What does "Look up" do on Windows? No system dictionary lookup exists. Options: select word (double-click) + Win+S search; Copilot; user-chosen shortcut only. | P1 | `SystemAction::LookUp.chord()` is `None` → no-op; users can rebind |
| 2 | Relative vs absolute `SendInput` moves for drag (relative is affected by Windows pointer speed / "Enhance pointer precision"). | P2 | relative |
| 3 | Which PrecisionTouchPad registry changes apply live, and exact `*FingerSlideEnabled` semantics. | P4 | write 0 = off, warn "after sign-out" |
| 4 | Smart zoom requires owning two-finger tap (SETTINGS_SPEC.md §9.7). | P5 | shown as "Preview" |
| 5 | Slint licence (GPLv3 or royalty-free with attribution) acceptable? Fallback egui. | P3 | Slint |
| 6 | Ship an installed edition at all (MSIX for Store/auto-update, or MSI for uiAccess in Program Files) next to the portable exe? | P6 | portable exe only |
| 7 | Auto-update for the portable exe: none, "new version" notice from a release feed, or self-replace? | P6 | none |
