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
| `general.enabled` | bool | `true` | Master switch (tray toggle). Off ⇒ engine idle, OS settings restored. |
| `general.launch_at_login` | bool | `true` | `Autostart`. |
| `general.work_with_admin_apps` | bool | `false` | Elevated scheduled task (UIPI). |
| `general.show_tray_icon` | bool | `true` | Hidden ⇒ relaunching the exe opens Settings. |
| `general.language` | `"system"` or BCP-47 | `"system"` | en-US, fr-FR, ja-JP, zh-CN, zh-TW at launch (reference parity). |
| `general.manage_windows_gestures` | bool | `true` | Let MacPadify switch off conflicting Windows gestures (§8). |
| `general.restore_windows_gestures_on_exit` | bool | `true` | Restore originals on quit/disable. |
| `general.pause_hotkey` | KeyChord or none | `Ctrl+Alt+Shift+T` | Toggles `enabled`. |
| `general.log_level` | off/error/warn/info/debug/trace | `info` | |

## 2. `point_click` (macOS: Point & Click)

| Key | Type / range | Default | macOS source | Strategy |
|---|---|---|---|---|
| `point_click.tracking_speed` | 0.0‥1.0 (10 ticks in UI) | 0.5 | Tracking speed | `OS` (`cursorSpeed` 0‥20) or `ENG` when `pointer_engine = "macpadify"` |
| `point_click.pointer_engine` | `"windows"` \| `"macpadify"` | `"windows"` | — | `macpadify` = our macOS-like acceleration curve (ENG+SUP) |
| `point_click.acceleration` | 0.0‥1.0 | 0.5 | (implicit in macOS) | ENG only; hidden unless `pointer_engine = macpadify` |
| `point_click.click_pressure` | light/medium/firm | medium | Click | `CAP` (`clickForceSensitivity`) |
| `point_click.force_click_haptics` | bool | true | Force Click and haptic feedback | `CAP` (`feedbackEnabled`) |
| `point_click.haptic_intensity` | 0.0‥1.0 | 0.5 | — | `CAP` (`feedbackIntensity`) |
| `point_click.look_up` | off \| three_finger_tap \| force_click | three_finger_tap | Look up & data detectors | ENG; action from `bindings.look_up` |
| `point_click.secondary_click` | off \| two_finger \| bottom_right \| bottom_left | two_finger | Secondary click | two_finger/bottom_right: `OS`; bottom_left: `ENG+SUP` |
| `point_click.tap_to_click` | bool | true | Tap to click | `OS` (`tapEnabled`) |
| `point_click.ignore_when_mouse_present` | bool | false | Accessibility ▸ Ignore built-in trackpad when mouse… | `OS` (`allowActiveWhenMousePresent` inverted) |

## 3. `scroll_zoom` (macOS: Scroll & Zoom)

| Key | Type / range | Default | macOS source | Strategy |
|---|---|---|---|---|
| `scroll_zoom.natural_scrolling` | bool | true | Natural scrolling | `OS` (`scrollDirectionReversed`) or ENG |
| `scroll_zoom.scroll_engine` | `"windows"` \| `"macpadify"` | `"windows"` | — | `macpadify` = our pan + macOS inertia (ENG+SUP, requires OS pan off) |
| `scroll_zoom.scroll_speed` | 0.0‥1.0 | 0.5 | Accessibility ▸ Scrolling speed | ENG (macpadify engine only) |
| `scroll_zoom.momentum` | off \| short \| natural \| long | natural | Accessibility ▸ "with inertia" | ENG (macpadify engine only) |
| `scroll_zoom.zoom_in_out` | bool | true | Zoom in or out (pinch) | `OS` (`zoomEnabled`) |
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
| `dragging.style` | off \| three_finger \| double_tap \| double_tap_lock | three_finger | macOS "Dragging style": Without Drag Lock / With Drag Lock / Three Finger Drag. `double_tap*` maps to OS `tapAndDragEnabled` + ENG lock. |
| `dragging.button` | primary \| secondary \| middle | primary | Logical button (respects swapped buttons). |
| `dragging.release_delay_ms` | 0‥2000 | 500 | Grace period to lift and re-place fingers without dropping (reference: `ReleaseDelay`). 0 = drop immediately. |
| `dragging.cursor_speed` | 0.0‥1.0 | 0.5 | Drag motion gain. |
| `dragging.cursor_acceleration` | 0.0‥1.0 | 0.5 | Uses the reference's sigmoid curve (see `GESTURE_ENGINE.md` §6). |
| `dragging.start_distance_mm` | 0.5‥10 | 2.0 | Movement before the drag button goes down (reference `StartThreshold`, now mm). |
| `dragging.continue_with_two_fingers` | bool | true | Keep dragging if one of the three fingers lifts (reference behaviour). |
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
- `keys { chord }` — e.g. `"Ctrl+Shift+Esc"`. Grammar (`mp-actions::keys`): keys separated by
  `+`; names case-insensitive; whitespace around names ignored; repeated keys pressed once;
  the + and − keys are `Plus` and `Minus`; an empty segment (`"Ctrl++"`) is an error.
- `launch { path, args }`

Binding keys (one per discrete gesture id; continuous gestures — pointer, scroll, pinch-zoom,
drag — are not rebindable): `look_up`, `smart_zoom`, `rotate_cw`, `rotate_ccw`,
`swipe_pages_left`, `swipe_pages_right`, `desktops_left`, `desktops_right`,
`notification_center`, `mission_control`, `app_expose`, `launchpad`, `show_desktop`,
`tap_three` (when look_up off), `tap_four`, `swipe_up_three/four`, `swipe_down_three/four`,
`swipe_left_three/four`, `swipe_right_three/four`, `click_three` (middle click by default).

## 7. Per-device and per-app

- `devices."<device-key>"` where device-key = `vid:pid:hash(device path)` (the reference used
  MD5 of the path; we keep the hash idea, use a stable 64-bit FNV of the path).
  - `name` (string, user label), `enabled` (bool), `tracking_speed` (Option), `dragging_cursor_speed` (Option)
- `app_rules[]` — `{ process = "photoshop.exe", disable_all = false, bindings = { … overrides } }`
  First matching rule wins; evaluated by `mp-actions` via `ForegroundApp`. `disable_all`
  suppresses every gesture in that app. A drag already in progress still releases its button;
  its owed smoothing motion is dropped, not moved into the app.

## 8. `advanced` (collapsed "Fine tuning" in UI; every value in mm/ms)

| Key | Default | Meaning |
|---|---|---|
| `advanced.tap_max_duration_ms` | 180 | Max contact time for a tap |
| `advanced.tap_max_travel_mm` | 1.5 | Max movement for a tap |
| `advanced.double_tap_window_ms` | 300 | Smart zoom / tap-drag window |
| `advanced.finger_settle_ms` | 40 | Quarantine before a newly placed finger affects motion (reference `RELEASE_FINGERS_THRESHOLD_MS`) |
| `advanced.swipe_min_distance_mm` | 12 | Discrete swipe trigger distance |
| `advanced.swipe_direction_ratio` | 1.6 | Dominant-axis ratio for a direction to win |
| `advanced.edge_zone_mm` | 6 | Right-edge zone for Notification Center |
| `advanced.pinch_min_scale` | 0.12 | |Δscale| that commits a pinch |
| `advanced.rotate_min_deg` | 20 | |
| `advanced.palm_rejection` | normal | off \| normal \| strict — uses HID confidence bit + size + thumb zone |
| `advanced.thumb_zone_mm` | 15 | Bottom band where a 4th/5th contact is treated as a thumb |
| `advanced.gesture_cooldown_ms` | 350 | After a discrete gesture fires, ignore same-finger-count swipes |

## 9. Conflict resolution (implemented in `mp-config::resolve_conflicts`)

Applied after every edit; each forced change returns a `Warning` the UI shows inline under
the affected row (never a modal).

1. `dragging.style = three_finger` ⇒ every `FingerChoice` set to `three` becomes `four`;
   `swipe_between_pages = three | two_or_three` becomes `two_finger_scroll`;
   `look_up = three_finger_tap` stays (taps don't conflict with drag).
2. Two gestures may not claim the same (fingers, direction). The only possible clash is
   3-finger horizontal: `swipe_between_desktops = three` wins and `swipe_between_pages` falls
   back to `two_finger_scroll`. (Mission Control = up and App Exposé = down never collide.)
3. `manage_windows_gestures = true` ⇒ the system plan turns Windows 3-/4-finger swipes and taps
   off whenever MacPadify owns those finger counts (see `WINDOWS_INTEGRATION.md` §5).
4. `scroll_engine = macpadify` ⇒ Windows pan is turned off (else double scrolling) and
   `swipe_between_pages = two_finger_scroll` is recognized by our engine.
5. `pointer_engine = macpadify` ⇒ requires the suppressor; if the hook fails to install the
   agent falls back to `windows` and reports a warning.
6. `secondary_click = bottom_left` ⇒ OS right-click zone off; ENG+SUP remaps.
7. `smart_zoom` vs Windows two-finger tap: Windows emits a right-click for each two-finger
   tap, so a two-finger double-tap would also right-click twice. Smart zoom therefore needs
   MacPadify to own two-finger tap (OS `twoFingerTapEnabled = off`, engine emits the secondary
   click after `double_tap_window_ms` when no second tap follows — exactly macOS's delay).
   Until that lands (ROADMAP P5) the UI marks Smart zoom "Preview".
