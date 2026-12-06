# MacPadify — Gesture Engine

`mp-engine` turns `Frame`s into `GestureEvent`s. It is pure: no clock, no OS, no threads.
Input = frames + `on_tick(now)`. Output = events. Deterministic ⇒ replayable.

## 1. Pipeline

```
RawReport ─► FrameAssembler (mp-core) ─► Frame ─► ContactTracker ─► TouchState
                                                          │
                       ┌──────────────────────────────────┘
                       ▼
             Recognizer set (each implements `Recognizer`)
                       │ proposals (Possible / WantsToBegin(priority))
                       ▼
                    Arbiter ── exclusive owner, cooldowns ──► GestureEvent*
```

## 2. FrameAssembler (`mp-core/src/assembler.rs`)

Windows PTPs report in one of two modes; the reference's `ContactsManager` handled both
heuristically. We make it explicit:

- **Parallel mode**: one report has all contacts; `contact_count == contacts.len()`.
- **Hybrid mode**: first report has `contact_count = N` and k < N contacts; following reports
  have `contact_count = 0` and the remaining contacts. Assemble until N unique ids.
- Recovery rules (ported from reference, now unit-tested):
  - New non-zero `contact_count` arrives while a partial frame is pending ⇒ flush the pending
    frame padded with its last-known positions (do NOT invent new ids as the reference did;
    use previous frame's positions for the missing ids, else drop them).
  - More contacts than announced ⇒ truncate, log at debug.
  - Duplicate contact ids ⇒ keep first.
- Lift detection: use the HID **Tip Switch** (0x0D/0x42) — the reference ignored it and
  inferred lifts from a 40 ms silence. A contact with tip=false is emitted once with
  `Phase::Up` and then dropped. Silence > `finger_settle_ms` ⇒ synthesize Up for all (fallback
  for devices that never send tip=false).
- Units: `DeviceInfo.axes` (logical min/max + physical extent from HID value caps) converts raw
  to millimetres. Y grows downward (Windows convention). Missing physical units ⇒ assume a
  100 × 65 mm pad and flag `DeviceInfo.size_is_guess`.

## 3. ContactTracker (`mp-engine/src/tracker.rs`)

Per contact id: `down_at`, `start_pos`, `pos`, `prev_pos`, `velocity` (EMA, α=0.4, mm/ms),
`total_travel`, `class: Finger | Thumb | Palm`, `settled: bool` (down ≥ `finger_settle_ms`).

Classification
- `Palm`: HID confidence=0, or contact width/height > 15 mm when reported.
  Palms are invisible to recognizers (strict mode also rejects contacts in the top/side 3 mm
  band while typing — future).
- `Thumb`: the lowest contact, inside `thumb_zone_mm` from bottom edge, when ≥4 contacts, or
  moving opposite to the centroid of the others during a pinch.

TouchState (what recognizers see): `fingers: SmallVec<TrackedContact>` (palms removed),
`count`, `centroid`, `centroid_delta`, `spread` (mean distance to centroid), `spread_ratio`
vs gesture start, `angle_delta`, `button_down`, `t`.

## 4. Recognizers (`mp-engine/src/recognizers/*.rs`)

```rust
trait Recognizer {
    fn id(&self) -> RecognizerId;
    fn priority(&self) -> u8;                         // tie-break, higher wins
    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal;
    fn tick(&mut self, now: Micros, cfg: &EngineConfig) -> Proposal { Proposal::Idle }
    fn next_deadline(&self) -> Option<Micros> { None }
    fn reset(&mut self);
}
enum Proposal { Idle, Possible, Begin(Vec<GestureEvent>), Continue(Vec<GestureEvent>),
                End(Vec<GestureEvent>), Fail }
```

| Recognizer | File | Fingers | Emits | Default prio |
|---|---|---|---|---|
| `Pointer` | `pointer.rs` | 1 | `PointerMove{dx_mm,dy_mm}` (only when pointer_engine=macpadify) | 10 |
| `Tap` | `tap.rs` | 1–4 | `Tap{n}` (look up = 3), `DoubleTap{2}` (smart zoom) | 40 |
| `Click` | `click.rs` | any + button | `SecondaryClick`, `MiddleClick` (3-finger click) | 90 |
| `Scroll` | `scroll.rs` | 2 | `Scroll{dx,dy}` + `Momentum`, `PageSwipe{dir}` | 50 |
| `Pinch` | `pinch.rs` | 2 | `Pinch{scale}` (only if scroll_engine=macpadify; else OS) | 55 |
| `Rotate` | `rotate.rs` | 2 | `Rotate{deg}` discrete at threshold | 45 |
| `Swipe` | `swipe.rs` | 3,4 | `Swipe{fingers, dir}` discrete | 60 |
| `EdgeSwipe` | `edge.rs` | 2 from right edge | `EdgeSwipe{Right}` | 80 |
| `ThumbPinch` | `thumb_pinch.rs` | thumb+3 | `ThumbPinch{In|Out}` | 70 |
| `ThreeFingerDrag` | `drag.rs` | 3 (→2) | `Drag{Begin|Move{dx,dy}|End}` | 75 |

### 4.1 ThreeFingerDrag state machine (port of reference `ThreeFingerDrag.cs` + `FingerCounter.cs`)

```
Idle ──3 settled fingers, travel ≥ start_distance_mm, origin = 3──► Dragging (emit Begin)
Idle ──origin > 3, or origin = 3 and count ≠ 3──► Failed (until all lift)
Dragging ──frame, ≥2 fingers, same ids──► Dragging (emit Change; restart release timer)
Dragging ──fingers < 2 or origin≠3──► Releasing (deadline = now + release_delay_ms)
Releasing ──3 fingers return within delay, origin = 3──► Dragging (no new mouse-down)
Releasing ──deadline──► Idle (emit End)
Any ──engine reset / device lost──► Idle (emit Cancel)  // stuck-button guard
```
Decisions (recognizer `drag.rs`):
- **Origin** = `TouchState.session_max_count`: the largest finger count since all fingers were last
  lifted. It is the reference's `originalFingersCount`, and it does not shrink while fingers stay down.
- **Failed** (not in the reference's state list): a touch whose origin exceeds 3, or whose origin is 3
  and whose count later drops below 3, can never start a drag. Re-placing fingers does not re-arm it.
  Only all-lift returns to `Idle`. Otherwise a three-finger touch that loses one finger before the
  start would re-arm when a finger returns.
- **Travel** (`Idle` → `Dragging`): the longest per-finger *net* displacement from each finger's anchor.
  Anchors are the positions when arming began (or when the contact ids last changed, with travel reset to
  zero). The arming frame is the anchor, so its own motion is not counted. Non-finite positions are ignored.
  Net displacement does not depend on frame rate. Zero-mean sensor noise stays bounded and cannot start
  a drag, while a slow, steady start still reaches `start_distance_mm`. Travel can fall when fingers drift back.
  The reference's per-frame summing with a per-frame floor was rejected: it never started a slow drag, and
  its result depended on the sample rate.
- **Four or more fingers while dragging** go to `Releasing` (origin ≠ 3). `accepts_count` is true while
  the drag owns the touch, so the arbiter does not cut the owner off on a 4th finger. The Releasing
  grace then applies, and the origin keeps the drag from resuming.
- **Two fingers while dragging** keep the drag when `continue_with_two_fingers` is on, and otherwise
  enter `Releasing`.
- **`release_delay_ms = 0`** ends the drag on the frame that leaves `Dragging`, with no `Releasing` state.
- **Still frames** while `Dragging` emit `Change` with zero delta. The mapper's `smoothing_frames`
  window counts frames (reference `CursorAveraging`). Dropping still frames would hold pending motion
  until the next move. Frames dropped by the jump filter, id changes or non-finite deltas emit nothing.
- **Cancel vs End**: a forced end (reset, device lost, arbiter rebuild) emits `Phase::Cancel`, not
  `End`, through `Recognizer::cancel`. The button is released either way. `Cancel` is emitted only
  while the button is held (`Dragging`/`Releasing`).
- Deadlines are `t + release_delay` with saturating arithmetic. Timestamps are never subtracted.

Motion = longest per-finger displacement among settled, common ids (reference
`DistanceManager.GetLongestDist2D`) — more robust than centroid when one finger slips.

### 4.2 Swipe vs three-finger drag
When drag style = three_finger, 3-finger swipes are disabled by config resolution, so `Swipe`
only listens to 4 fingers. Taps with 3 fingers still go to `Tap` (look up), because Tap fails
as soon as travel exceeds `tap_max_travel_mm`, which is below `start_distance_mm`.

## 5. Arbiter (`mp-engine/src/arbiter.rs`)

- While no owner: feed all enabled recognizers; collect `Begin` proposals; highest priority
  wins; all others `reset()`. Same-priority tie ⇒ lower `RecognizerId` (stable).
- While owned: only the owner receives updates until it returns `End`/`Fail`, or the finger
  set changes in a way the owner declared it cannot handle (`accepts_count(n)`).
- Discrete gestures (Swipe, EdgeSwipe, ThumbPinch, Tap, Rotate) end immediately after Begin;
  arbiter starts a `gesture_cooldown_ms` window for that finger count.
- Disabled-by-config recognizers are not constructed (`EngineConfig::build_recognizers`).

## 6. Transfer curves (`mp-actions/src/transfer.rs`)

- Pointer/drag: `px = mm × dpi/25.4 × gain(speed) × accel(v)`.
  - `gain(s) = 0.5 × 4^s` (s∈[0,1] → 0.5×…2×).
  - Drag accel: the reference sigmoid
    `0.7 + 0.8·σ(2.6a·(v − 1 + (3 − log2(0.8/0.3 − 1))/(2.6a)) − 3)` with a = acceleration×2;
    a=0 ⇒ 1.0. Velocity v normalized to "1 = average speed" ≈ 0.08 mm/ms.
  - Sub-pixel remainder carried between frames (reference `_decimalX`).
- Scroll (macpadify engine): wheel units = mm × 120/`mm_per_notch(speed)`; hi-res wheel
  deltas sent as-is (Windows supports < 120). Momentum: v₀ from last 50 ms, exponential decay
  τ = {short: 120, natural: 325, long: 600} ms (macOS ≈ 325), stop at < 0.02 mm/ms or on touch.

## 7. EngineConfig

`EngineConfig::compile(&Settings, &DeviceInfo) -> EngineConfig` converts every user value to
engine units once (mm, µs, enabled recognizer list). The engine never reads `Settings`.

## 8. Test strategy

- Unit tests per recognizer with scripted `TouchState`s (`mp-engine/src/testkit.rs` builders:
  `fingers(3).at(...).move_by(...)`).
- Golden replay tests: `fixtures/*.mprec` → events must equal `fixtures/*.events`.
  Record real ones on Windows with `macpadify-replay record`.
