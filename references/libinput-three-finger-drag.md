# libinput three-finger drag (Linux prior art)

libinput (the input stack of Wayland and most X11 desktops) implements three-finger drag as a
configuration option. Its documented edge-case rules are a useful second opinion when
deciding what MacPadify's drag recognizer should do. Read for behaviour only.

Sources (checked 2026-12-06; documentation version 1.32):
- https://wayland.freedesktop.org/libinput/doc/latest/drag-3fg.html
- https://wayland.freedesktop.org/libinput/doc/latest/configuration.html
- https://wayland.freedesktop.org/libinput/doc/latest/gestures.html

## Rules, summarised

- Three fingers down **and moving** produce a button down followed by motion (the drag).
- Lifting one finger while two stay down **keeps** the drag (it does not switch to two-finger
  scrolling).
- Lifting two fingers while one stays down **ends** the drag (button up) and continues as
  normal pointer motion.
- Lifting all three and immediately putting three back **continues** the drag, as if the
  fingers never left.
- Lifting all three and putting one or two back **ends** the drag and continues as pointer
  motion or two-finger scrolling.
- With tap-to-click enabled: a three-finger tap right after a drag does not tap until a timeout
  has passed; a one- or two-finger tap right after a drag taps immediately.
- With tapping disabled, a three-finger gesture is practically always a drag; with tapping
  enabled the start is ambiguous between a three-finger tap and a drag until the fingers move.

## Comparison with MacPadify's state machine (`docs/GESTURE_ENGINE.md` §4.1)

| Situation | libinput | MacPadify (current spec) |
|---|---|---|
| 3 → 2 fingers | keep dragging | keep dragging (`continue_with_two_fingers`) |
| 3 → 1 finger | end drag | enter Releasing, end after `release_delay_ms` unless 3 return |
| All lift, 3 return quickly | continue | continue within `release_delay_ms` |
| All lift, 1–2 return | end immediately | end after the delay — **consider ending immediately**, as libinput does, so pointer motion is not delayed |
| 3-finger tap right after drag | suppressed until timeout | not specified — add to the spec |
