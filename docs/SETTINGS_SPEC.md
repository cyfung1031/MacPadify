# MacPadify — Settings Specification

Source of truth for every user-facing option. The Rust schema in
`crates/mp-config/src/schema.rs` mirrors this file one-to-one; if they disagree, fix both in
the same change.

Columns
- **Key**: TOML path in `settings.toml`.
- **macOS source**: where the option lives in macOS Sequoia (System Settings ▸ Trackpad, or
  Accessibility ▸ Pointer Control ▸ Trackpad Options).
- **Strategy**: how Windows gets the behaviour.
  - `OS` — delegated to Windows' own PTP stack via `SystemTouchpad` (registry/SPI). MacPadify
    only writes the Windows setting.
  - `ENG` — recognized by `mp-engine` and executed by `mp-actions`.
  - `ENG+SUP` — engine plus `Suppressor` (we swallow the OS event and emit our own).
  - `CAP` — shown only when the device/OS reports the capability.
- Conflicts: see §8 — the resolver is part of `mp-config::validate`.

---

## 1. `general`

| Key | Type / range | Default | Notes |
|---|---|---|---|
| `general.enabled` | bool | `true` | Master switch. Off ⇒ engine idle, OS settings restored. Pause and resume (tray, hotkey) do nothing while it is off: only this switch turns gestures on again. |
| `general.launch_at_login` | bool | `true` | `Autostart`. |
| `general.work_with_admin_apps` | bool | `false` | Elevated scheduled task (UIPI). Changed only by the restart into the other mode, never by an ordinary edit (`WINDOWS_INTEGRATION.md` §6). |
| `general.show_tray_icon` | bool | `true` | Hidden ⇒ relaunching the exe opens Settings. |
| `general.language` | `"system"` or BCP-47 | `"system"` | en-US, fr-FR, ja-JP, zh-CN, zh-TW at launch (reference parity). A value that is not `"system"` or a basic language tag (`en`, `en-US`, `zh-Hant-TW`) resets to `"system"`. |
| `general.manage_windows_gestures` | bool | `true` | Let MacPadify switch off conflicting Windows gestures (§8). |
| `general.restore_windows_gestures_on_exit` | bool | `true` | Restore originals on quit/disable. |
| `general.pause_hotkey` | KeyChord or `"none"` | `Ctrl+Alt+Shift+T` | Pauses and resumes for now; `enabled` is not changed. Exactly one key besides Ctrl, Alt, Shift and Win. `"none"` (or an empty string) disables it. |
| `general.log_level` | off/error/warn/info/debug/trace | `info` | |

## 2. `point_click` (macOS: Point & Click)

| Key | Type / range | Default | macOS source | Strategy |
|---|---|---|---|---|
| `point_click.tracking_speed` | 0.0‥1.0 (10 ticks in UI) | 0.5 | Tracking speed | `OS` (`cursorSpeed` 1‥20, `max(1, round(speed × 20))`) or `ENG` when `pointer_engine = "macpadify"` |
| `point_click.pointer_engine` | `"windows"` \| `"macpadify"` | `"windows"` | — | `macpadify` = our macOS-like acceleration curve (ENG+SUP). Takes effect only once `ENGINE_POINTER_READY` is set (ROADMAP P5); until then Windows moves the pointer, nothing is suppressed, and the settings window shows the choice as unavailable |
| `point_click.acceleration` | 0.0‥1.0 | 0.5 | (implicit in macOS) | ENG only; hidden unless `pointer_engine = macpadify` |
| `point_click.click_pressure` | light/medium/firm | medium | Click | `CAP` (`clickForceSensitivity`) |
| `point_click.force_click_haptics` | bool | true | Force Click and haptic feedback | `CAP` (`feedbackEnabled`) |
| `point_click.haptic_intensity` | 0.0‥1.0 | 0.5 | — | `CAP` (`feedbackIntensity`) |
| `point_click.look_up` | off \| three_finger_tap \| force_click | three_finger_tap | Look up & data detectors | ENG; action from `bindings.look_up`. The default action has no Windows equivalent (ROADMAP open question 1), so until it is rebound the tap stays with Windows |
| `point_click.secondary_click` | off \| two_finger \| bottom_right \| bottom_left | two_finger | Secondary click | two_finger/bottom_right: `OS`; bottom_left: `ENG+SUP` |
| `point_click.tap_to_click` | bool | true | Tap to click | `OS` (`tapEnabled`) |
| `point_click.ignore_when_mouse_present` | bool | false | Accessibility ▸ Ignore built-in trackpad when mouse… | `OS` (`allowActiveWhenMousePresent` inverted) |

## 3. `scroll_zoom` (macOS: Scroll & Zoom)

| Key | Type / range | Default | macOS source | Strategy |
|---|---|---|---|---|
| `scroll_zoom.natural_scrolling` | bool | true | Natural scrolling | `OS` (`scrollDirectionReversed`) or ENG |
| `scroll_zoom.scroll_engine` | `"windows"` \| `"macpadify"` | `"windows"` | — | `macpadify` = our pan + macOS inertia (ENG+SUP, requires OS pan off). Takes effect only once `ENGINE_SCROLL_READY` is set (ROADMAP P5); until then Windows pan stays on, the wheel is not suppressed, and the choice is shown as unavailable |
| `scroll_zoom.scroll_speed` | 0.0‥1.0 | 0.5 | Accessibility ▸ Scrolling speed | ENG (macpadify engine only) |
| `scroll_zoom.momentum` | off \| short \| natural \| long | natural | Accessibility ▸ "with inertia" | ENG (macpadify engine only) |
| `scroll_zoom.zoom_in_out` | bool | true | Zoom in or out (pinch) | `OS` (`zoomEnabled`). With `scroll_engine = macpadify`, Windows keeps pinch until the engine can pinch (`ENGINE_PINCH_READY`, ROADMAP P5); then the engine owns pinch and Windows zoom is off (§9 rule 4) |
| `scroll_zoom.smart_zoom` | bool | true | Smart zoom (double-tap two fingers) | ENG → `bindings.smart_zoom` |
| `scroll_zoom.rotate` | bool | false | Rotate | ENG → `bindings.rotate_cw/ccw` (default: none; many apps have no rotate) |

## 4. `gestures` (macOS: More Gestures)

`FingerChoice = off | three | four`. `PageSwipe = off | two_finger_scroll | three | two_or_three`.

| Key | Type | Default | macOS source | Windows action (default binding) |
|---|---|---|---|---|
| `gestures.swipe_between_pages` | PageSwipe | two_finger_scroll | Swipe between pages | Browser Back/Forward (`Alt+←/→`) |
| `gestures.swipe_between_desktops` | FingerChoice | four¹ | Swipe between full-screen applications | `Ctrl+Win+←/→` |
| `gestures.notification_center` | bool | true | Notification Center (2-finger from right edge) | `Win+N` |
| `gestures.mission_control` | FingerChoice | four¹ | Mission Control (swipe up) | Task View `Win+Tab` |
| `gestures.app_expose` | FingerChoice | four¹ | App Exposé (swipe down) | `show_app_windows`² |
| `gestures.launchpad` | bool | true | Launchpad (pinch thumb + 3) | Start `Win` |
| `gestures.show_desktop` | bool | true | Show Desktop (spread thumb + 3) | `Win+D` |

¹ macOS defaults are `three`, but three-finger drag (our headline feature) forces `four`
  (macOS does exactly the same). Default resolves to `four` because `dragging.style` defaults
  to `three_finger`.
² Windows has no App Exposé; the default binding is `ShowAppWindows`, implemented by the
  action layer as "Task View filtered" fallback → `Win+Tab`. Users can rebind (§6).

## 5. `dragging` (macOS: Accessibility ▸ Pointer Control ▸ Trackpad Options)

| Key | Type / range | Default | Notes |
|---|---|---|---|
| `dragging.style` | off \| three_finger \| double_tap \| double_tap_lock | three_finger | macOS "Dragging style": Without Drag Lock / With Drag Lock / Three Finger Drag. `double_tap*` maps to OS `tapAndDragEnabled`. The lock is not built yet (`DRAG_LOCK_READY`): `double_tap_lock` behaves like `double_tap` and is labelled "(later version)". |
| `dragging.button` | primary \| secondary \| middle | primary | Logical button (respects swapped buttons). `left`/`right` are also read. On the IPC wire (JSON) the button keeps its `MouseButton` spelling and `pause_hotkey = "none"` is `null`: the file spellings are disk-only (`mp_config::disk`). |
| `dragging.release_delay_ms` | 0‥2000 | 500 | Grace period to lift and re-place fingers without dropping (reference: `ReleaseDelay`). 0 = drop immediately. Ends early on a key press or when one or two fingers point or scroll. |
| `dragging.cursor_speed` | 0.0‥1.0 | 0.5 | Drag motion gain. |
| `dragging.cursor_acceleration` | 0.0‥1.0 | 0.5 | Uses the reference's sigmoid curve (see `GESTURE_ENGINE.md` §6). |
| `dragging.start_distance_mm` | 0.5‥10 | 2.0 | Movement before the drag button goes down (reference `StartThreshold`, now mm). Must be reached within any rolling 1 s span, so creep slower than this distance per second never starts a drag (`GESTURE_ENGINE.md` §4.1, `ARM_WINDOW`). |
| `dragging.continue_with_two_fingers` | bool | true | Keep dragging if one of the three fingers lifts (reference behaviour). |
| `dragging.continue_with_one_finger` | bool | true | Keep the button held for as long as at least one finger stays down (reference issues #101, #103): it anchors the item while the others reposition. Includes two fingers, whatever `continue_with_two_fingers` says. Under the Windows pointer engine Windows moves the pointer for that finger, so the drag only holds the button; under the MacPadify pointer engine the drag moves it. |
| `dragging.move_cursor_only` | bool | false | Three-finger motion moves the pointer and presses no button (reference "drag without click"). |
| `dragging.max_jump_mm` | 0 (off)‥30 | 0 | Discard per-frame jumps above this (reference `MaxFingerMoveDistance`). |
| `dragging.smoothing_frames` | 1‥10 | 1 | Averaging window (reference `CursorAveraging`). |

## 6. `bindings` — gesture → action (advanced, but in the main UI as "Action" pickers)

Every discrete gesture has an `Action`. The pickers in the UI default to the macOS-meaning
action; "Custom…" opens the shortcut recorder.

`Action` (tagged enum, `mp-config/src/action.rs`):
- `none`
- `system { name }` — `task_view`, `show_desktop`, `start_menu`, `notification_center`,
  `quick_settings`, `next_desktop`, `prev_desktop`, `browser_back`, `browser_forward`,
  `zoom_in`, `zoom_out`, `zoom_reset`, `app_switcher`, `search`, `snap_left`, `snap_right`,
  `maximize`, `minimize`, `close_window`, `copy`, `paste`, `undo`, `look_up`,
  `media_play_pause`, `media_next`, `media_prev`, `volume_up`, `volume_down`, `mute`,
  `show_app_windows`, `magnifier_toggle`
- `mouse { button, kind }` — `left|right|middle|x1|x2`, `click|double_click`
- `keys { chord }` — e.g. `"Ctrl+Shift+Esc"`. Grammar (`mp_config::chord`, re-exported as
  `mp_actions::keys`): keys separated by `+`; names case-insensitive; whitespace around names
  ignored; repeated keys pressed once; the + and − keys are `Plus` and `Minus`; an empty segment
  (`"Ctrl++"`) is an error. A chord that does not parse is reset when settings are normalized and
  logged, not shown: a global binding goes back to its default and an app rule's override is
  dropped. A `general.pause_hotkey` that cannot be a hotkey becomes `none` on load; as an edit it is
  refused and the previous one kept. Either way `warn-hotkey-invalid` is shown under its row.
- `launch { path, args }`

Binding keys (one per discrete gesture id; continuous gestures — pointer, scroll, pinch-zoom,
drag — are not rebindable): `look_up`, `smart_zoom`, `rotate_cw`, `rotate_ccw`,
`swipe_pages_left`, `swipe_pages_right`, `desktops_left`, `desktops_right`,
`notification_center`, `mission_control`, `app_expose`, `launchpad`, `show_desktop`,
`tap_three` (when look_up is off that tap, or has no effective action in the app), `tap_four`, `swipe_up_three/four`, `swipe_down_three/four`,
`swipe_left_three/four`, `swipe_right_three/four`, `click_three` (middle click by default).

## 7. Per-device and per-app

- `devices."<device-key>"` where device-key = `vid:pid:hash(device path)` (the reference used
  MD5 of the path; we keep the hash idea, use a stable 64-bit FNV of the path).
  - `name` (string, user label), `enabled` (bool), `tracking_speed` (Option),
    `dragging_cursor_speed` (Option), `dragging_cursor_acceleration` (Option),
    `three_finger_drag` (bool, default true).
  - A `None` speed or acceleration means the global `dragging` value. The drag speed and
    acceleration apply to drags made on that touchpad. `three_finger_drag = false` turns the
    three-finger drag off on that touchpad only: three fingers swipe there, as with the drag style
    `off`. Windows' own three-finger gestures stay off, because they are global (§9).
  - `tracking_speed` is stored and validated but not used yet: it needs MacPadify's pointer
    engine, and under the Windows engine the cursor speed is one system-wide setting.
  - UI: General → DEVICES shows the touchpad picked at the top of the window. An entry is stored
    only while some value differs from its default.
- `app_rules[]` — `{ process = "photoshop.exe", disable_all = false, bindings = { … overrides } }`
  First matching rule wins; evaluated by `mp-actions` via `ForegroundApp`. `disable_all`
  suppresses every gesture in that app. A drag already in progress still releases its button;
  its owed smoothing motion is dropped, not moved into the app.
  - **Limitation:** Windows' touchpad gestures are global, and MacPadify cannot hand one back to
    Windows for a single app. A `disable_all` rule therefore cannot restore a Windows gesture in
    its app. If any binding (global, or in another rule) needs that finger count, Windows'
    version is off everywhere, including in the `disable_all` app, and the gesture does nothing
    there. A `disable_all` rule's own bindings never count toward that ownership (§9 rule 3).

## 8. `advanced` (collapsed "Fine tuning" in UI; every value in mm/ms)

Clamped on load and on every edit (`mp-config::validate`): tap_max_duration_ms 50‥500,
tap_max_travel_mm 0.2‥5, double_tap_window_ms 100‥800, finger_settle_ms 20‥200,
swipe_min_distance_mm 3‥50, swipe_direction_ratio 1‥5, edge_zone_mm 1‥20, pinch_min_scale
0.02‥1, rotate_min_deg 5‥90, thumb_zone_mm 0‥40, gesture_cooldown_ms 0‥2000. NaN resets to the default.

| Key | Default | Meaning |
|---|---|---|
| `advanced.tap_max_duration_ms` | 180 | Max contact time for a tap |
| `advanced.tap_max_travel_mm` | 1.5 | Max movement for a tap |
| `advanced.double_tap_window_ms` | 300 | Smart zoom / tap-drag window |
| `advanced.finger_settle_ms` | 40 | Quarantine before a newly placed finger affects motion (reference `RELEASE_FINGERS_THRESHOLD_MS`). Not the assembler's lift silence, which is fixed at 40 ms (`mp-core` `LIFT_SILENCE`), so changing it never changes when a still finger counts as lifted. Lower bound 20 ms (`mp-config` `FINGER_SETTLE_MIN_MS`): about two report intervals (precision touchpads report about every 10 ms, references/windows-precision-touchpad.md §5, VERIFY on hardware); shorter would settle a finger on its first reports. Upper bound 200 ms (`mp-config` `FINGER_SETTLE_MAX_MS`): longer makes a joining finger feel ignored |
| `advanced.swipe_min_distance_mm` | 12 | Discrete swipe trigger distance |
| `advanced.swipe_direction_ratio` | 1.6 | Dominant-axis ratio for a direction to win |
| `advanced.edge_zone_mm` | 6 | Right-edge zone for Notification Center |
| `advanced.pinch_min_scale` | 0.12 | |Δscale| that commits a pinch |
| `advanced.rotate_min_deg` | 20 | |
| `advanced.palm_rejection` | normal | off \| normal \| strict — uses HID confidence bit + size + thumb zone. `strict` is not built yet (`STRICT_PALM_READY`): it behaves like `normal` and is labelled "(later version)" |
| `advanced.thumb_zone_mm` | 15 | Bottom band where the lowest contact may latch as a resting thumb (landing with the hand or resting before it lands, ≥10 mm below ≥2 other fingers; GESTURE_ENGINE §3). Thumbs are not counted as fingers |
| `advanced.gesture_cooldown_ms` | 350 | After a discrete gesture fires, ignore same-finger-count swipes |

## 9. Conflict resolution and clamping (implemented in `mp-config::validate::normalize`)

Applied after every load and every edit; each forced change, and each shadowed binding (rule 2b),
returns a `Warning` the UI shows inline under the affected row (never a modal). Values that parse
are clamped, never rejected (a parseable but disallowed enum value, such as drag button `x1`, maps
to an allowed one). A value of the wrong type or an unknown enum spelling is a parse failure: the
file is treated as corrupt (§10), not clamped. Device overrides that are NaN become "inherit". An
app rule with no process name is dropped; an unknown binding key is dropped from its rule, not the
whole rule (both logged only).

1. `dragging.style = three_finger` ⇒ every `FingerChoice` set to `three` becomes `four`;
   `swipe_between_pages = three | two_or_three` becomes `two_finger_scroll`;
   `look_up = three_finger_tap` stays (taps don't conflict with drag). Custom `swipe_*_three`
   bindings are not changed here, but the engine does not listen to three fingers for them under
   this style, so they are inert (GESTURE_ENGINE.md §4.2).
2. Two gestures may not claim the same (fingers, direction). The only possible clash is
   3-finger horizontal: `swipe_between_desktops = three` wins and `swipe_between_pages` falls
   back to `two_finger_scroll`. (Mission Control = up and App Exposé = down never collide.)
   - 2b. A swipe binding (`bindings.swipe_{left,right}_{three,four}`,
     `swipe_{up,down}_{three,four}`) whose (fingers, direction) a gesture setting claims never runs:
     the mapper tries desktops, then three-finger pages, then Mission Control (up) and App Exposé
     (down), and only then the binding. The binding is kept, not cleared, and gets
     `warn-binding-shadowed` under its row. A binding that is `none` shadows nothing and is not
     reported. Example: `mission_control = four` with `swipe_up_four = <an action>` gives the
     warning. Per-app-rule bindings (`[[app_rules]]`) are not checked for shadowing; only the global
     `bindings` are.
3. `manage_windows_gestures = true` ⇒ the system plan turns Windows 3-/4-finger swipes and taps
   off whenever MacPadify owns those finger counts (see `WINDOWS_INTEGRATION.md` §5).
   Ownership covers the global `bindings` and the `bindings` of every app rule that does not set
   `disable_all`. Windows' gestures are global, so one app binding on a finger count takes that
   count from Windows everywhere. A `disable_all` rule never fires, so its bindings claim
   nothing. A rule shadowed by an earlier rule for the same process never matches (first match
   wins, names compare case-insensitively, as in the action mapper), so it claims nothing either.
   An action that does nothing on Windows (`look_up` until it is rebound) claims nothing. The
   engine uses the same rule (`binding_in_use`), so a gesture taken from Windows is always recognized.
   Limitation: an app cannot get a Windows gesture back this way (§7).
4. `scroll_engine = macpadify` ⇒ Windows pan is turned off (else double scrolling) and
   `swipe_between_pages = two_finger_scroll` is recognized by our engine. Pinch is gated on
   `ENGINE_PINCH_READY` (`mp-config::system_plan`), which is `false` until ROADMAP P5. Today Windows
   keeps pinch zoom in both scroll engines until `ENGINE_PINCH_READY` is set in ROADMAP P5. Once
   it is `true`, the engine's `Pinch` recognizer owns pinch in this mode (`GESTURE_ENGINE.md` §3):
   Windows pinch zoom is turned off, so the two do not both zoom, `zoom_in_out` still reads On,
   and `validate` shows `warn-zoom-macpadify-pinch` under the zoom row. Both apply only when the
   master switch and `zoom_in_out` are on.
5. `pointer_engine = macpadify` ⇒ requires the suppressor; if the hook fails to install the
   agent falls back to `windows` and reports a warning.
6. `secondary_click = bottom_left` ⇒ OS right-click zone off; ENG+SUP remaps. Until the engine's
   `Click` recognizer works (`ENGINE_CLICK_READY`, ROADMAP P5) the engine cannot see the corner
   click, so Windows' two-finger tap right-click stays on in its place and the choice reads
   "(later version)".

**Not recognized yet (ROADMAP P5).** These settings are kept in the file but do nothing until
their recognizer works. The settings window says so, and greys out the toggles:
- `Click` (`ENGINE_CLICK_READY`): the three-finger click (`bindings.click_three`),
  `look_up = force_click` and `secondary_click = bottom_left` (both labelled "(later version)").
- `Rotate` (`ENGINE_ROTATE_READY`): `scroll_zoom.rotate`, `bindings.rotate_cw/ccw` and
  `advanced.rotate_min_deg`.
- `ThumbPinch` (`ENGINE_THUMB_PINCH_READY`): `gestures.launchpad`, `gestures.show_desktop` and
  their bindings.
- `Pointer`, `Scroll` and `Pinch`: the engine choices, see rule 4 and `ENGINE_*_READY`, and
  `advanced.pinch_min_scale`.
- Drag lock and strict palm rejection (`DRAG_LOCK_READY`, `STRICT_PALM_READY`), see §5 and §8.
- "Custom…" in the action pickers: a key, mouse or launch action is edited in `settings.toml` for now.
  Picking the entry changes nothing, and the picker shows the stored action again.
7. `smart_zoom` vs Windows two-finger tap: Windows emits a right-click for each two-finger
   tap, so a two-finger double-tap would also right-click twice. Smart zoom therefore needs
   MacPadify to own two-finger tap (OS `twoFingerTapEnabled = off`, engine emits the secondary
   click after `double_tap_window_ms` when no second tap follows — exactly macOS's delay).
   Until that lands (ROADMAP P5) the UI marks Smart zoom "Preview".

---

## 10. File format and versions (`settings.toml`, implemented in `mp-config::{store, migrate}`)

- `version = 1` is written by every build at the current schema. A file without `version` is
  version 1 and is not rewritten just to add it. A write always stamps the build's current
  version, whatever `version` the in-memory settings carry (the IPC JSON can carry any value).
- **Older versions** are migrated step by step on the raw TOML table before typed
  deserialization. The file is rewritten at the current version once, after the migration.
- **Newer versions** (`version` greater than this build's): the file is never read as this
  schema, never rewritten and never downgraded. The user's intent is then unknown: gestures are off,
  no Windows setting and no autostart entry is changed, edits are refused, and a banner
  (`warn-settings-newer`) offers to read the file again or to start over with defaults, which moves
  the file to a backup name first. If the
  file is not valid TOML for this build, a top-level `version = N` line is still looked for, so
  a newer file is recognised even when its body is unreadable here.
- **Unknown keys** are ignored on load (forward compatibility: a newer build may add keys to the
  same version) and kept on every rewrite. Keys inside `[[app_rules]]` entries, including unknown
  binding keys, are kept too: each rule's extra keys go back with the rule that has the same
  process name (case-insensitive, trimmed; when two rules share a name, the first rule's extra keys
  are used). A rule deleted in the UI takes its extra keys with it. Arrays are never merged by
  position.
- **Corrupt content** (not UTF-8, invalid TOML, invalid `version`, or a value the schema rejects,
  such as an unknown enum name) moves the file to `settings.toml.bad`, or `settings.toml.bad.N`
  when that name is taken, so earlier backups are never overwritten. Defaults are written and a
  warning (`warn-settings-reset`) is shown. A UTF-8 byte-order mark is accepted. The warning is shown
  only once both steps worked. If all backup names are taken or the file cannot be moved
  (`warn-settings-damaged`), or defaults cannot be written after the move (`warn-settings-moved`), the
  settings are held like those of a newer version, also after a restart, until a retry works.
- **Unreadable file**: like a newer version, with `warn-settings-unreadable`.
- **Unwritable folder**: the settings are used in memory and a warning is shown
  (`warn-settings-unwritable`). Startup never fails on content or I/O.
- These notes belong to no row: they have the key `general` and are shown above the panes.
- **Writes** are atomic: a uniquely named temp file in the same folder, `fsync`, rename over the
  target, and directory `fsync` on Unix. Missing folders are created. Saving clamps and resolves
  first, so the file never holds out-of-range values. A save that changes nothing writes nothing.
- **Crash leftovers**: a load removes the temp files a crashed write stranded. Only files named
  exactly `settings.toml.<pid>.<n>.tmp`, whose pid is not this process and that are at least five
  minutes old, are removed. Any other file in the folder is left alone.
