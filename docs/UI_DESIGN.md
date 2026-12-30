# MacPadify — UI Design

Toolkit: **Slint** (`crates/mp-settings/ui/*.slint`). Chosen because the UI is declarative
markup separate from Rust logic (designers and agents can fill screens without touching
logic), it renders natively on Windows without WebView/WinUI runtime, and it builds and runs
on macOS for development.
Renderer: Slint's **software renderer** only (`renderer-software` + winit). It is the
smallest binary, has no GPU driver in the process (robust on ARM64, RDP and VMs), and
redraws only damaged regions, which is plenty for a settings window. The window is
`macpadify.exe --settings`, a separate process that exits when closed (ARCHITECTURE.md §2,
§11).
License note: Slint is GPLv3 or its free Royalty-Free license for desktop apps (attribution
required). Fallback if that is unacceptable: `egui` (MIT/Apache) — the view-model layer in
`src/vm.rs` is toolkit-agnostic so only `ui/` would be rewritten.

**Visual reference:** [`ui-design.html`](ui-design.html) is an interactive mockup of this
document (open it in any browser): every tab and row, the gesture preview, conflict notes,
haptic-touchpad (CAP) rows, the offline state, the Try-it sheet and the tray menu, in light and
dark. Its "Developer annotations" switch shows each row's settings key and Slint file, and it
lists the colour tokens and component map. When this document and the mockup disagree, this
document wins; update the mockup in the same change.

## 1. Principles

1. **macOS Trackpad pane, not a Windows settings app.** One window, tabs at top, a row per
   option, an animated preview of the gesture on the right.
2. **Plain language first, numbers second.** Rows say "Swipe between pages — Scroll left or
   right with two fingers". Millimetres appear only under *Fine tuning*.
3. **Everything is reachable, nothing is noisy.** Advanced knobs live behind a single
   disclosure per tab; never on a separate "Advanced" app.
4. **Changes apply instantly** (no Save button). Agent validates; conflicts show as one-line
   notes under the row ("Set to four fingers because Three Finger Drag is on").
5. **You can always test right here.** Gestures work in this window, and every tab has a
   "Try it" area.

## 2. Window

- 820 × 600 logical px, min 720 × 520, Mica-like flat background, 8 px radius cards.
- Light/dark follows Windows; accent = Windows accent color.
- Font: Segoe UI Variable (fallback Segoe UI); 13 px body, 11 px captions, 20 px titles.

```
┌──────────────────────────────────────────────────────────────────────────┐
│  ◉ MacPadify                     [Built-in Touchpad ▾]        [ On ●]    │  header
├──────────────────────────────────────────────────────────────────────────┤
│   Point & Click │ Scroll & Zoom │ More Gestures │ Dragging │ General      │  segmented tabs
├───────────────────────────────────────────────┬──────────────────────────┤
│ Look up & data detectors                      │                          │
│   Tap with three fingers              [▾]     │     ┌────────────────┐   │
│ ───────────────────────────────────────────── │     │  ●  ●  ●       │   │  preview: animated
│ Secondary click                               │     │   (tap ripple) │   │  trackpad + fingers
│   Click or tap with two fingers       [▾]     │     └────────────────┘   │  for hovered/focused row
│ ───────────────────────────────────────────── │                          │
│ Tap to click                                  │   "Tap with three        │
│   Tap with one finger                 [ ●]    │    fingers to look up"   │
│ ───────────────────────────────────────────── │                          │
│ Tracking speed   Slow ├────●─────┤ Fast       │                          │
│ Click            Light ├──●──┤ Firm   (CAP)   │                          │
│ ▸ Fine tuning                                  │                          │
├───────────────────────────────────────────────┴──────────────────────────┤
│  ⓘ Windows 3-finger gestures are managed by MacPadify.   [Try it]  [?]   │  status bar
└──────────────────────────────────────────────────────────────────────────┘
```

### 2.1 First start

Until the user has chosen what MacPadify should do (SETTINGS_SPEC.md §1.2), one question takes the place of the
header, the tabs and the status bar: "Three-finger drag only" or "Full Mac-style trackpad", each a card with what
it does and a button. Neither is preselected. The second has a checkbox for the
Mac-style pointer and gliding scroll, on at first. The page says that nothing in Windows has changed, that General can
change the choice, that MacPadify will start at sign-in, and what closing the window means.

## 3. Tabs and rows (bind 1:1 to `SETTINGS_SPEC.md` keys)

The first four tabs begin with a switch for all that the tab is about (`Feature`). Off, the tab shows only that
switch and says that Windows does this now. General begins with a picker for the presets ("Features") and
the same four switches, so that somebody who wants only the three-finger drag gets there in one place.
"Custom" in the picker says that the switches fit no preset; picking it changes nothing. The switch in the header is for all of MacPadify.

**Point & Click**: Look up & data detectors (dropdown + action), Secondary click (dropdown),
Tap to click (toggle), Tracking speed (slider 10 ticks), Pointer feel (Windows / Mac-style; Acceleration), Click pressure (slider 3 stops, CAP),
Force Click & haptic feedback (toggle, CAP), Haptic intensity (CAP), ▸ Fine tuning:
Ignore when a mouse is connected, tap timings.

**Scroll & Zoom**: Natural scrolling, Scrolling feel (Windows / Mac-style; with it Scrolling speed and
Momentum: Off/Short/Natural/Long), Zoom in or out, Pinch feel (Windows / MacPadify), Smart zoom, Rotate,
▸ Fine tuning: pinch/rotate thresholds.

**More Gestures**: Swipe between pages, Swipe between desktops, Notification Center, Mission
Control (Task View), App Exposé, Launchpad (Start), Show Desktop. Each row: dropdown/toggle +
a small "Action: Task View ▾" link that opens the action picker (bindings).
▸ Fine tuning: swipe distance, direction ratio, edge zone, cooldown, extra gestures
(4-finger tap, 3-finger click …).

**Dragging**: Dragging style, as three illustrated cards (Three Finger Drag / Double-tap drag / Double-tap with
drag lock), Drag button, Release delay ("Keep holding for …"),
Drag speed, Drag acceleration, Continue with two fingers, ▸ Fine tuning: start distance,
max jump, smoothing.

**General**: What MacPadify does (four switches), Launch at login, Work with administrator apps (shows UAC shield),
Manage Windows gestures, Restore on exit, Tray icon, Language, Pause shortcut, Devices list
(rename, enable, per-device drag speed, and tracking speed with the MacPadify pointer engine), App rules (add a
program, turn its gestures off, or give it actions of its own),
Diagnostics: open logs folder, record a gesture (writes `.mprec` from the touchpad picked at the top;
the result says when it is empty or incomplete), version.

## 4. Components

Files: `ui/components/row.slint` (Row, Disclosure, Heading), `ui/panes/common.slint`
(Toggle, Feature, Choice, TickSlider, Number, BindingPicker, ShortcutField), `ui/components/preview.slint` (GesturePreview,
TouchpadLive), `ui/components/gesture_log.slint`, `ui/components/playground.slint` (Try it),
`ui/components/action_editor.slint` (ActionEditor), `ui/app.slint` (Header, StatusBar, Sandbox).

| Component | Purpose |
|---|---|
| `Row` | title, subtitle, trailing control slot, warning line, hover → preview id |
| `Toggle` | macOS-style switch |
| `Feature` | row with the switch for a whole group of features |
| `Choice` | dropdown with optional per-item illustration id |
| `TickSlider` | slider with labelled ends and n ticks |
| `Disclosure` | "▸ Fine tuning" expander |
| `GesturePreview` | animated trackpad: draws finger dots from a `PreviewScript` (keyframes) |
| `BindingPicker` | dropdown: "None", the system actions, "Custom…"; for an app also "Same as everywhere". A custom action has "Edit…" beside it and its text under the title |
| `ActionEditor` | sheet over the window for a custom action: keyboard shortcut, mouse click, or a program, file or link with arguments. It is saved only when it would do something; otherwise it says what is missing |
| `ShortcutField` | a shortcut, recorded or typed. Windows keeps most shortcuts with the Windows key for itself, so those are typed |
| `TouchpadLive` | live contacts (dots sized by contact size, colored by class finger/thumb/palm) |
| `GestureLog` | last 20 recognized gestures with phase, fingers, resulting action |
| `StatusBar` | agent connection, touchpad presence, elevation, warnings |

## 5. Try-it sandbox

"Try it" opens a sheet over the current tab: left = `TouchpadLive`, right = a sandbox area
with a draggable card, a scrollable text, a selectable paragraph and a "zoomable" image; bottom =
`GestureLog`. In sandbox mode the agent still performs real actions *except* system-level
ones (Task View, Show Desktop, desktops, Start, Notification Center), which are shown in
the log as "would run: Task View" so the window does not lose focus. Toggle "Perform system
actions" to run them for real; it is off again the next time. The sheet belongs to the window's
connection: when that ends (closed, crashed, evicted), the agent performs everything normally again,
and when the agent goes away the sheet closes.

## 6. Gesture previews

Previews are data, not videos: `crates/mp-settings/src/previews.rs` holds a `PreviewSpec` per preview id
(`tap3`, `twofinger-tap`, `scroll-v`, `pinch`, `rotate`, `smart-zoom`, `swipe2-h`, `swipe3-h`,
`swipe4-h`, `swipe4-up`, `swipe4-down`, `edge-right`, `thumb-pinch-in`, `thumb-spread`,
`drag3`, `double-tap-drag`). A spec = finger count, thumb, motion (dx/dy/spread/rotate in pad
fractions), taps, pressed, start-at-right-edge, caption. Looping 2.4 s. When Windows' animation effects are off, the preview stands
still on its first frame.

## 7. State flow (MVVM)

```
Agent ─(Welcome, Settings, Devices, Status, Frames, GestureEvents)─► ipc client thread
      ─► vm.rs (AppVm: owns Settings copy, warnings, device list)
      ─► Slint globals (SettingsBridge) via slint::invoke_from_event_loop
User edits ─► Slint callback ─► vm.read (window's current values) ─► SetSettings
```
The UI never computes conflicts itself; it renders `warnings` returned by the agent.

- **Loaded gate.** The window edits nothing until `Welcome` delivers the agent's settings on the
  current connection (`Bridge.loaded`, `edit_gate.rs`). Every settings control is disabled until
  then, and an edit that reaches Rust anyway is refused and the agent's state is shown again. Until
  `Welcome` the controls show built-in placeholder values, disabled; they are never sent.
- **Snapshots.** Every `SetSettings` is built from the values on screen, so an edit never drops a
  control the user just moved. Bindings are read the same way.
- **Replies.** The agent answers each `SetSettings` with one `SettingsApplied` and broadcasts it to
  every client, so a window also receives replies to other windows' edits. Each edit carries a
  `seq` (random base per window process, so windows never collide) and the reply echoes it as
  `reply_to`. The rules (`edit_gate.rs`, `EditGate::replied`):
  - The reply to the window's own newest edit is shown.
  - A reply to an older edit of its own is held: a newer edit is still pending.
  - Any other reply (another window's edit, or no `seq`) is shown only when nothing of its own is
    in flight. Otherwise it is held; the reply to its newest edit comes later and supersedes it,
    because the agent answers in the order it processed the edits.

  This keeps a window's own controls from moving back under the user while its edits are pending.
  It does not make two windows safe to run together, so the agent allows only one (next bullet).
- **One settings window.** `Hello` carries `window: true` from the settings window. The agent
  refuses a second such `Hello` with `err-settings-open`, brings the open window to the front, and
  drops the refused connection; the refused process exits. One-shot launchers (`Quit` on take-over)
  send `window: false` and are never refused. `OpenSettings` focuses the connected window, or starts
  one only if none is connected and no start is still waiting to connect (10 s). Two windows must
  never coexist: each full-replace `SetSettings` is built from one window's state, so a second
  window with stale fields would overwrite the first window's edit.
- **Link.** The IPC thread numbers each connection and stores the number in a link while it is
  open; the link is cleared the moment the agent connection drops, before the window hears
  `Disconnected`. The window records the connection number at `Welcome`, and sends an edit only
  while the live link still equals that number. So an edit built from settings loaded on a dropped
  connection is never sent on a replacement connection before that connection's own `Welcome`. Every
  message is also queued with that number, and the IPC thread drops it right before writing if the
  connection is another one by then, however long the window took.
- **Settings file not usable** (`AgentStatus.settings_held`): the panes show defaults, disabled, and a
  banner above them says why, with "Try again" (`RetrySettings`) and "Start over" (`ResetSettings`).
- **First start** (`AgentStatus.setup_pending`): §2.1. The answer is `ChooseSetup`; edits are refused until then.
  A window that is closed first sends the three-finger drag and stays until the agent has taken it, 2 s at most.
- **Settings not in effect.** The agent adds notes about Windows to the warnings of the rows: touchpad
  settings or autostart not (fully) changed yet, a hotkey that is taken, administrator mode without
  the rights, or rights without the mode. They disappear when it works.
- **Other entry at sign-in** (`AgentStatus.startup_conflict`): General shows one entry, its place and its whole
  command, with the button "Replace it" or "Remove it". The click (`ClaimAutostart`) approves that change of
  that entry only; a second entry follows as a question of its own. Another Windows user's entry has no button.
- **Picked touchpad.** The pick follows the touchpad, not its place in the list: it stays when others come and
  go, and moves to one of the same kind, else to the first, when it is gone itself.
- **Recording.** The window names the touchpad to record only to an agent that can pick
  (`Capabilities.record_device`). With an older agent, which always records its first touchpad, it refuses to
  record another one. A window that predates the field gets the first touchpad. `RecordingSaved` without
  counts comes from an older agent and is shown as "number of reports unknown", never as empty.
- **Administrator mode** is not an edit: the switch sends `SetWorkWithAdminApps` and stays disabled
  until the agent answers. The new agent's `Welcome`, or the old one's `err-elevation` or settings, sets it.
- **Reconnect.** Messages queued while the agent was away are discarded, not re-sent (`ipc_client.rs`).
  After a reconnect the window shows the agent's `Welcome` state; it never replays old edits.
- **Frozen window** (UI thread hung, connection alive). A window whose UI thread hangs keeps its
  IPC connection open, so the agent would send every tray click to it and Settings could never
  reopen. The agent therefore checks liveness on demand, and only when the user asks for Settings
  while a window is connected (`activate.rs`):
  1. The agent sends `Activate { token }` and waits `ACTIVATE_WAIT` (3 s).
  2. The window answers from its UI thread, after it has shown itself, with
     `Activated { token }`. A frozen UI cannot answer, and the IPC thread never answers for it.
  3. An answer with the awaited token ends the wait; nothing else happens. A stale token, an answer
     from another client, or a second click while waiting changes nothing.
  4. If the deadline passes with no answer, the agent sends `Error` `err-settings-unresponsive`,
     removes the client (its connection closes after that error), and starts one fresh window.
     The old window's IPC thread sees the error and exits the process after flushing the log, so
     it never reconnects and the next click always has a live window to reach.
  The check is not periodic: nothing is sent or waited for unless a request comes in. The refusal
  of a second window (`refuse_second_window`, when a second process starts) also asks the open
  window with `Activate`, so it takes the same wait. The decision is the pure `ActivateWait`
  (tested: answered, unanswered, stale token, foreign answer, second click, disconnect), and the
  wake-up time is the pure `next_wake`.
  Windows modal move and size loops: winit posts user events with `PostMessageW`, which the modal
  loop dispatches, so the reply is expected to still be delivered during a title-bar drag. If a
  platform delays it beyond 3 s, the window is replaced. This is not verified here: to be checked
  on Windows (ROADMAP P3).
- **Offline** (agent not running): banner "MacPadify isn't running — Start", all settings controls
  disabled and the last loaded values shown.

## 8. Accessibility & i18n

- Every control has `accessible-label`; full keyboard navigation (Tab/Arrows/Space).
  - A row's control is named by the row title. A `TickSlider` takes it as `label` and describes
    its ends ("Slow to Fast").
  - The "Fine tuning" expander is a button that reports expanded or collapsed. Space or Enter
    toggles it.
  - A row warning and the status line are polite live regions, so a screen reader reads them out
    when they appear.
  - The gesture preview and the live touchpad are images named by their caption.
- Languages: English, French, Japanese, Simplified and Traditional Chinese. `general.language` picks
  one; "Same as Windows" follows the language Windows shows itself in, and falls back to English. The
  window and the tray menu change at once.
- One catalogue for all text: `crates/mp-i18n/lang/<tag>/LC_MESSAGES/mp-settings.po` (gettext). The
  English text is the key. Markup uses `@tr("…")`, for which Slint bundles the files; Rust uses
  `mp_i18n::t` and `tf`, which read the same files. To change a text, change it in the source and in the four
  files; to add a language, add a file, and the tag in `mp-i18n` (`build.rs` and `Lang`).
- Chinese and Japanese characters come from the fonts that Windows has for them, in an order that depends on
  the language (`mp-settings/src/fonts.rs`). A test on Windows checks that no character is left blank.
- Tests fail when a text of the sources lacks a translation, when placeholders do not match, and when a
  file has a text that the others do not have (`mp-i18n/tests/coverage.rs`, `vm.rs`).
- Agent errors are shown as sentences (`vm::error_text`), never as a raw `err-…` id. Templates leave out
  details that are developer text (a panic message). What Windows or the file system answered
  stays English, as do the log, `--help` and command-line errors, so that they can be searched for.
- The Try it log gets ids from the agent (`swipe:4:up`) and names them in the window's language.
