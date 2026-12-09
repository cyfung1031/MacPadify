# macOS trackpad behaviour (the target experience)

MacPadify's goal is that a Mac user feels at home on a Windows Precision Touchpad. This file
records what macOS actually does, so engine and settings decisions are checked against the
real thing rather than memory. Our option-by-option mapping lives in `docs/SETTINGS_SPEC.md`.

Sources (checked 2026-12-06):
- Multi-Touch gestures: https://support.apple.com/en-us/102482
- Trackpad gestures overview: https://support.apple.com/guide/mac-help/use-trackpad-and-mouse-gestures-mh35887/mac
- Trackpad settings: https://support.apple.com/guide/mac-help/change-trackpad-settings-mchlp1226/mac
- Trackpad Options (Accessibility, dragging style): https://support.apple.com/guide/mac-help/trackpad-options-accessibility-mchlb8c6f3d4/mac

## 1. Gestures (Apple's current list)

| Gesture | macOS action | Fingers |
|---|---|---|
| Tap to click | Click | 1 (tap) |
| Secondary click | Right-click | 2 (click or tap) |
| Smart zoom | Zoom a web page or PDF in/out | 2 (double-tap) |
| Scroll | Scroll, with momentum | 2 (slide) |
| Zoom in or out | Pinch/spread | 2 |
| Rotate | Rotate a photo or item | 2 (twist) |
| Swipe between pages | Back / forward | 2 (left/right) |
| Notification Center | Open | 2 (swipe left from the right edge) |
| Three finger drag | Drag items; "click or tap to drop" | 3 (enabled in Accessibility) |
| Look up & data detectors | Look up the word under the pointer | 3 (tap) |
| Show desktop | Show desktop | thumb + 3 (spread) |
| Apps (formerly Launchpad) | Show installed apps | thumb + 3 (pinch) |
| Mission Control | Overview of windows and spaces | 4 (swipe up)¹ |
| App Exposé | All windows of the current app | 4 (swipe down)¹ |
| Swipe between full-screen apps | Switch desktop/space | 4 (left/right)¹ |

¹ Apple's page notes that some macOS versions use three fingers instead of four. When three
finger drag is enabled, three-finger swipes are not available, so these gestures use four
fingers. `docs/SETTINGS_SPEC.md` §4 footnote 1 says the macOS default is three fingers; that
holds for older releases only. Newer macOS renamed Launchpad to "Apps"; our setting key
`gestures.launchpad` keeps its name, the UI label may follow Apple's wording.

## 2. Settings panes

System Settings ▸ Trackpad has three tabs, mirrored by MacPadify's UI:
- **Point & Click:** tracking speed, click (pressure: light/medium/firm), Force Click and haptic
  feedback, look up & data detectors, secondary click (two fingers / bottom-right corner /
  bottom-left corner), tap to click.
- **Scroll & Zoom:** natural scrolling, zoom in or out, smart zoom, rotate.
- **More Gestures:** swipe between pages, swipe between full-screen apps, Notification Center,
  Mission Control, App Exposé, Launchpad/Apps, show desktop.

Accessibility ▸ Pointer Control ▸ Trackpad Options holds the rest: **dragging style**
(off / without drag lock / with drag lock / three finger drag), scrolling speed, scrolling with
or without inertia, and "ignore built-in trackpad when mouse or wireless trackpad is present".

## 3. Three finger drag — behaviour to match

- Put three fingers on an item and move them: the item is picked up (button down) once the
  fingers move; it follows the fingers.
- The drag continues while the fingers stay down. Lifting all fingers and putting three back
  quickly continues the same drag; after a short pause the item is dropped. Apple's current
  wording is "click or tap to drop".
- A three-finger *tap* without movement is not a drag (it is look up, when enabled).
- Enabling three finger drag moves Mission Control, App Exposé and space switching to four
  fingers, which MacPadify's conflict resolver does too.
- **VERIFY** on a Mac before tuning: the exact drop delay after lifting, whether one or two
  remaining fingers keep the drag alive, how far and how fast the fingers must move before pickup,
  and whether resting fingers that creep ever pick up an item. MacPadify requires `start_distance_mm`
  within any rolling 1 s span (`GESTURE_ENGINE.md` §4.1, `ARM_WINDOW`). That window is our choice, not a
  documented macOS value. Record the observations here; `dragging.release_delay_ms`, `dragging.continue_with_two_fingers` and
  `dragging.start_distance_mm` should be calibrated against them.

## 4. Scrolling feel

- Natural scrolling: content follows the fingers (the inverse of a classic wheel).
- Momentum: content keeps moving after the fingers lift and decelerates smoothly; touching
  the pad again stops it immediately.
- Elastic overscroll at the edges is drawn by the app (AppKit), not the trackpad driver;
  Windows apps cannot be made to rubber-band from outside, so MacPadify does not attempt it.
