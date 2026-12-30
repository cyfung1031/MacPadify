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
  `Phase::Up` and then dropped. Silence > `LIFT_SILENCE` (fixed 40 ms, independent of `finger_settle_ms`) ⇒ synthesize Up for all (fallback
  for devices that never send tip=false).
- Units: `DeviceInfo.axes` (logical min/max + physical extent from HID value caps) converts raw
  to millimetres. Y grows downward (Windows convention). Missing physical units ⇒ assume a
  100 × 65 mm pad and flag `DeviceInfo.size_is_guess`.

Clarified behaviour (implemented in `mp-core/src/assembler.rs`):
- A hybrid frame completes at N unique ids; a parallel report (`contact_count == contacts.len()`)
  is complete even if duplicate ids reduced its unique count.
- `contact_count > 10` (capacity) drops the report. `Some(0)` with contacts and nothing pending
  is dropped. `Some(0)` with no contacts is an empty frame: every touching contact lifts.
- A partial frame with no contacts received is dropped, not padded. Padding fills the announced
  count with touching contacts of the last frame that did not arrive, at their last positions;
  any touching contact left over lifts. This is the spec rule;
  `references/threefingerdragonwindows.md` §3 says to invent positions instead, which we do not do.
- Every frame is a complete snapshot of the touching contacts. A touching contact missing from a
  complete frame is emitted as `Up` in that frame when there is room; when the survivors and new
  contacts fill all 10 slots, the lift is left implicit (absent = lifted) rather than sent as a
  separate lift-only frame, which would make the survivors look lifted. A tip-0 contact that was
  never touching is dropped silently. Idle empty reports emit nothing.
- Physical button: a change emits a frame even when no contact touches. Silence releases it.
- A pad that repeats the frame's Contact Count in every report instead of sending 0 (reference
  issues #63, #66) is recognized by an equal Scan Time and a contact the frame lacks.
- A new contact at the logical minimum of both axes is not reported until it is elsewhere
  (reference issue #102: a contact the pad has not located yet).
- Silence is `LIFT_SILENCE` (40 ms). Once a device has reported a lift itself, touches older than
  250 ms get `LIFT_SILENCE_PROVEN` (120 ms), so a stalled Bluetooth link does not drop a drag. Short
  touches keep 40 ms: they may be taps.
- Silence: the lift happens at `last report + silence` (`next_deadline`). Whichever comes first,
  a tick at or after that instant or a later report whose gap reaches `silence`, the lift frame
  is stamped with the deadline, so output does not depend on tick cadence. Partial frames are
  dropped at the same point, and expiry is applied before a late report is classified, so a
  continuation arriving after the deadline is dropped whether or not a tick ran first.
- Frame time: Scan Time deltas (100 µs units, 16-bit wrap) from the last accepted report. The first
  value after inactivity is only a base; a step of at least half the range is read as a step
  backwards. A backward step of up to 500 units (50 ms) is a reordered report and keeps the clock.
  A larger backward step is a device clock restart and is rebased on host time, symmetric with the
  forward rule. Without Scan Time, host time, and the scan base is dropped. A scan time more than
  50 ms ahead of host time is a corrupt jump and is rebased on host time, so frame times stay in
  the host deadline domain. Frame times never decrease. The 50 ms bound is a judgement, to be
  verified on hardware. A restart smaller than the bound holds the clock, lagging frame time by at
  most 50 ms. The flip side: a genuine report more than 50 ms out of order is also treated as a
  restart and rebased on host time, to be checked on hardware too.
- Engine clock: `Engine` processes every frame, tick, reset and config change at no earlier than
  the latest time it has seen, so gesture event times never decrease even when a frame's rebased
  time lags a deadline already ticked.
- Zero heap allocation: `push` and `on_tick` use inline `ArrayVec`s; the caller owns `out`.

## 3. ContactTracker (`mp-engine/src/tracker.rs`)

Per contact id: `down_at`, `start_pos`, `pos`, `prev_pos`, `velocity` (EMA, α=0.4, mm/ms, sampled over ≥ 2.5 ms; see Timing),
`total_travel`, `class: Finger | Thumb | Palm`, `settled: bool` (down ≥ `finger_settle_ms`).

Classification
- `Palm`: HID confidence=0, or contact width or height > 15 mm when reported. Palms are tracked
  (so their lift and re-confidence are seen) but are invisible to recognizers and do not count.
  `palm_rejection = off` disables this. `strict` lowers the size to 12 mm, and while the user types it
  also takes a contact that *lands* within 3 mm of the top or a side edge for a palm, for as long as it
  stays down. The agent says when the user types (`Engine::set_typing`: a key in the last 500 ms, looked at
  every 20 ms and only with `strict`).
- A palm that turns into a finger starts a new lifetime at its current position: `down_at` and
  `start_pos` reset, travel and velocity reset, and the settle quarantine applies again. The
  jump is not counted as motion.
- `Thumb`: latched per contact lifetime, never re-decided per frame (no flicker). The state is
  `Open` (counts as a finger), `Thumb{promotable}`, or `Finger` (promoted, permanent).
  - Resting thumb: the lowest touching contact, on the pad and inside `thumb_zone_mm` of the bottom
    edge (0 ≤ y ≤ pad height, the bounds `edge.rs` uses; a contact reported below the pad is not in the zone), with
    ≥2 other fingers touching, and `THUMB_MIN_GAP_MM` (10 mm) below the lowest of them. It is
    decided either while the contact is unsettled (it lands with the hand, within
    `finger_settle`), or when the hand lands around it (review SEM-02): every other finger is
    still unsettled and the contact has stayed within the promotion threshold of where it landed.
    So a thumb that rests first and then has three fingers land above it is a resting thumb, but
    a settled contact that has already moved is a finger. Four fingers that land level, or a
    thumb with one other finger, are fingers.
  - Lifetime: the decision holds while the contact stays down, including while it is alone on
    the pad: a resting thumb left behind is not a finger, so the touch it rested in ends when
    the fingers lift (finger count zero). On the frame another contact joins a contact that was
    alone, that contact goes back to `Open` and is judged again, so a thumb (resting, promoted
    or pinch) from the previous gesture does not carry its role into the next one. One finger
    joining is not a hand to rest under: the old thumb is then a finger. The new judgement
    measures displacement from where the contact was left alone, not from where it first landed
    (review F-1): a pinch thumb that moved during the pinch and has stayed still since is a
    resting thumb under the next hand, not a fourth finger. One that has slid on its own since is
    a finger.
  - Promotion, one decision per lifetime. Once its net displacement from its anchor (the landing
    point, or where it was left alone) exceeds the promotion threshold and the other fingers have
    also moved at least that far, the contact becomes a `Finger` for the rest of its lifetime if
    it moved with them (positive dot product). If it moved against them it is a pinch thumb and
    is never promoted. Net displacement, not path length, so jitter never promotes.
    - Threshold = `min(THUMB_PROMOTE_MM, 0.5 × drag_start_mm)`, with `THUMB_PROMOTE_MM` = 1 mm.
      At the default 2 mm drag start that is 1 mm. At the 0.5 mm minimum it is 0.25 mm.
      `EngineConfig::drag_start_mm` is the only input, so the tracker stays allocation-free.
    - Promotion can happen after a gesture has begun. Such a gesture decides for itself what the
      promotion means. A resting thumb that was on the pad when a three-finger drag began (§4.1)
      does not end or degrade that drag: the drag keeps counting the fingers it began with, and a
      contact that was not present at `Begin` still counts as a finger. The exemption covers only
      thumbs resting at `Begin`. A thumb that lands after `Begin` and is later promoted is a new
      contact: it counts as a finger and follows §4.1.
  - Pinch thumb, any time while `Open`: the lowest contact in the zone with ≥3 touching
    contacts, moving against the others at ≥0.02 mm/ms on both. A slower pinch (review F-2)
    latches once the contact and the mean of the others have each moved `PINCH_MIN_TRAVEL_MM`
    (2 mm, net) in opposite directions. It is `Thumb{promotable: false}`.
  - The promotion threshold is at most half of `drag_start_mm` for every value in the
    configurable range 0.5..=10.0. That alone does not stop a three-finger drag from beginning
    before promotion when the fingers move unevenly (review SEM-01: one finger leads by 2 mm
    while the low contact trails). So while a resting thumb is still promotable, the drag also
    waits for joint motion (§4.1).
  - `TouchState.thumb_promoted` is set on the frame a resting thumb is promoted, and
    `thumb_pending` while a promotable resting thumb is touching. Recognizers use these flags
    instead of inferring a promotion from a count change (review SEM-04).
  - A thumb is not a finger. It is excluded from `count`, the origin, arming, the finger centroid
  and `ids_changed` (§3 TouchState), so a three-finger gesture with a thumb on the pad reads as
  three fingers. The thumb stays in `contacts` with `class = Thumb` for thumb gestures.

Timing and identity
- `dt` = gap to the previous frame, saturating at zero. A zero or backwards step moves positions
  but leaves velocity unchanged, so a non-monotonic clock cannot produce NaN or infinity.
- Velocity sampling floor (review E-02). Each velocity sample is the displacement since the last
  sample divided by the time since it, and it covers at least `VELOCITY_MIN_DT_MS` = 2.5 ms
  (`SENSOR_JITTER_MM / PINCH_MIN_SPEED` = 0.05 mm ÷ 0.02 mm/ms). Shorter reports still update
  position and travel every frame, but they do not sample velocity. Their displacement and time
  accumulate until the floor is reached, and the next sample covers the whole interval. Without the
  floor, one Scan Time unit (100 µs) of 0.05 mm jitter reads as 0.5 mm/ms, far above the 0.02 mm/ms
  pinch threshold, and it is latched for the touch (§3 Thumb). Over 2.5 ms the same jitter reads as
  at most 0.02 mm/ms, the slowest speed the engine acts on. Reports at the usual 8–10 ms cadence are
  unaffected.
- A contact missing from a frame without a `Phase::Up` is lifted, as if reported.
- The first occurrence of a duplicate id in one frame wins. Non-finite or out-of-range positions
  (beyond 1000 mm of the origin) hold the previous position; a new contact with such a position
  is dropped.

Jumps that are not motion (`tracker.rs` `accept`, `XBurst`; reference issues #1, #33, #39, #68, #77,
#85, #102, #108). On by default; `dragging.max_jump_mm` stays as an extra, manual limit.
- **Sudden step**: more than 2.5 mm (per 10 ms) and 4 × the contact's last speed. It is held for one
  report. If the contact goes on the same way at a third of that speed or more, it was a fast
  start and all of it is applied. If the contact came back, nothing happened. If it stays there,
  it was relocated: the jump goes into the contact's `offset` and recognizers see no motion. While
  landing, it simply starts at the new place. Either way the touch is no tap. Only a sudden step waits, for
  one report. The price: a motion that starts and stops within a report or two (a few millimetres,
  at slow report rates) looks like a relocation and is lost.
- **Repeated position**: a pad that reports faster than it scans sends a position several times.
  Repeats from a moving contact are ignored for 30 ms and their time added to the next report's gap.
- **Horizontal motion × 8**: some pads multiply every finger's X motion by exactly 8 for a few
  reports. Recognized in device units when at least two fingers move, every X step is a multiple
  of 8, the longest is at least 1 mm and over 4 × the previous one, and the pad has reported finer
  steps before. The steps are divided by 8.
- `offset` lasts until the contact lifts. Thresholds are judgements to calibrate on hardware.

TouchState (what recognizers see):
- `contacts`: non-palm contacts, touching ones plus those that lifted this frame. Thumbs are
  included, with `class = Thumb`.
- `touching()`: the touching contacts in `contacts`, thumbs included.
- `fingers()`: the touching contacts that are not thumbs. Finger-count recognizers use this.
- `count`: `fingers().count()`. `ids_changed`: the finger set changed. `session_max_count`: the
  largest finger count since a touch began (kept through the release frame). A touch begins from
  zero fingers, or when a hand lands around a contact that was the only finger and is latched as
  a resting thumb on that frame, with no finger carried over: the thumb's earlier one-finger
  session does not count toward the new touch's origin.
- `new_touch`: a touch began on this frame (the same rule). Recognizers that time a touch from
  its first finger (Tap) restart on it, and the arbiter ends the previous touch session.
- `thumb_pending`, `thumb_promoted`: see §3 Thumb.
- `centroid`, `spread_mm`, `centroid_delta`: over fingers. `centroid_delta` is the mean
  displacement of fingers present on both frames, so landing or lifting fingers do not move it.
- `button`, `t`, `dt`.

A recognizer that needs a thumb reads it from `contacts` (`ThumbPinch`). It never reads
`count` for that, because a resting thumb is not a finger. `update` returns a reference to a
snapshot the tracker owns, so the hot path does not allocate.

## 4. Recognizers (`mp-engine/src/recognizers/*.rs`)

```rust
trait Recognizer {
    fn id(&self) -> RecognizerId;
    fn priority(&self) -> u8;                         // tie-break, higher wins
    fn accepts_count(&self, n: u8) -> bool;           // counts it still handles once it owns the touch
    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal;
    fn tick(&mut self, now: Micros, cfg: &EngineConfig) -> Proposal { Proposal::Idle }
    fn next_deadline(&self) -> Option<Micros> { None }
    fn reset(&mut self);                              // lost arbitration, engine reset
    fn cancel(&mut self, now: Micros) -> EventBuf { EventBuf::new() }  // forced cancel while owning
}
enum Proposal { Idle, Possible, Begin(EventBuf), Continue(EventBuf),
                End(EventBuf), Fail }   // EventBuf: inline, at most MAX_EVENTS_PER_CALL (2) events
```

`EventBuf` keeps the per-frame path free of heap allocation. Every recognizer emits at most one
event per call today, and the second slot is headroom. An overflow asserts in debug builds and
drops the oldest event in release builds, with an error logged.

| Recognizer | File | Fingers | Emits | Default prio |
|---|---|---|---|---|
| `Pointer` | `pointer.rs` | 1 | `PointerMove{dx_mm,dy_mm}` (only when pointer_engine=macpadify), §4.5 | 10 |
| `Tap` | `tap.rs` | 3, 4; 2 for double tap | `Tap{3}` (look up, or `tap_three`; only when its action does something), `Tap{4}`, `DoubleTap{2}` (smart zoom), `Tap{2}` (secondary click, only while smart zoom is on; SETTINGS_SPEC §9 rule 7). One-finger taps emit nothing: tap to click belongs to Windows | 40 |
| `Click` | `click.rs` | any + button | `Click{Secondary}` (corner), `Click{Middle}` (three fingers), `Click{Force}` (look up), §4.6. Not a recognizer: it runs beside the owner | — |
| `Scroll` | `scroll.rs` | 2 | `Scroll{dx,dy}` with momentum, `PageSwipe{dir}` (only if scroll_engine=macpadify), §4.3 | 50 |
| `Pinch` | `pinch.rs` | 2 | `Pinch{scale}` (only if pinch_engine=macpadify; else OS), §4.4 | 55 |
| `Rotate` | `rotate.rs` | 2 | `Rotate{deg}` discrete at threshold, §4.4 | 45 |
| `Swipe` | `swipe.rs` | 3,4 | `Swipe{fingers, dir}` discrete | 60 |
| `EdgeSwipe` | `edge.rs` | 2 from right edge | `EdgeSwipe{Right}` | 80 |
| `ThumbPinch` | `thumb_pinch.rs` | thumb+3 | `ThumbPinch{In|Out}` discrete, §4.7 | 70 |
| `ThreeFingerDrag` | `drag.rs` | 3 (→2) | `Drag{Begin|Move{dx,dy}|End}` | 75 |
| `TapDrag` | `tap_drag.rs` | 1, after a tap | `Drag{Begin|Move|End}` (only when dragging.style=double_tap_lock), §4.8 | 78 |

### 4.1 ThreeFingerDrag state machine (port of reference `ThreeFingerDrag.cs` + `FingerCounter.cs`)

```
Idle ──3 settled fingers, travel ≥ start_distance_mm, origin = 3──► Dragging (emit Begin, record origin)
Idle ──origin > 3, or origin = 3 and count ≠ 3──► Failed (until all lift)
Dragging ──frame, drag count 3 (or 2 with either continue option, or 1 with continue_with_one), peak 3──► Dragging (emit Change; no timer)
Dragging ──drag count not kept, or peak > 3──► Releasing (deadline = now + release_delay_ms)
Releasing ──drag count 3 and peak 3 within delay──► Dragging (no new mouse-down)
Releasing ──deadline, a key press, or 1–2 fingers pointing──► Idle (emit End)
Dragging, Releasing ──engine reset / device lost──► Idle (emit Cancel)  // stuck-button guard
```
Decisions (recognizer `drag.rs`):
- **Origin** = `TouchState.session_max_count` while arming: the largest finger count since all fingers
  were last lifted. It is the reference's `originalFingersCount`, and it does not shrink while fingers
  stay down. A drag must begin with an origin of 3.
- **The drag's own count** (§3): once `Begin` fires, the drag does not
  read `session_max_count` any more. At `Begin` it records the ids of the thumbs touching then. Its
  *drag count* is the number of touching fingers, leaving out those recorded thumbs, whether or not
  the tracker has since promoted them. Identity is per contact lifetime, not per id: a recorded thumb
  is forgotten as soon as it lifts, because HID contact ids are reused. A later contact that takes
  the same id is a new contact and counts as a finger. Its *peak* is the largest drag count since the touch began, and
  it starts at 3. So a resting thumb promoted after `Begin` does not change the drag count, and the
  drag continues as it would have with the thumb still resting. A contact that was not present at
  `Begin` is counted as soon as it touches down, so a real fourth finger landing mid-drag makes the
  peak 4 (→ `Releasing`). A new touch (`TouchState::new_touch`) resets the record, as the tracker's
  session does, so a retouch during `Releasing` resumes only on three new fingers.
- **Failed** (not in the reference's state list): a touch whose origin exceeds 3, or whose origin is 3
  and whose count later drops below 3, can never start a drag. Re-placing fingers does not re-arm it.
  Only all-lift returns to `Idle`. Otherwise a three-finger touch that loses one finger before the
  start would re-arm when a finger returns.
- **Travel** (`Idle` → `Dragging`): the longest per-finger *net* displacement, over the fingers, from any
  position in the rolling arming history to the current position. Non-finite positions are ignored. Net
  displacement does not depend on frame rate. Zero-mean sensor noise stays bounded and cannot start a
  drag. Travel can fall when fingers drift back.
- **Rolling arming window** (review SEM-03): travel must reach `drag_start_mm` within the last
  `ARM_WINDOW` (1 s). The recognizer keeps a fixed ring of `ARM_SAMPLES` (9) finger positions, one
  per `ARM_SAMPLE_STEP` (125 ms), and drops samples older than the window, so it does not allocate.
  The same motion arms the same way whenever it starts: there is no window boundary for it to
  straddle. A sample exactly one window old no longer counts. A change of finger ids, a jump, or a
  clock that stepped back starts a new history at the current positions with zero travel. Creep
  slower than `drag_start_mm` per second never starts a drag (at the default 2 mm, 2 mm/s; the floor
  scales with the setting). A deliberate start does (2 mm in ~300 ms). Sampling every 125 ms can
  undercount by at most one step of motion, so a start just above the floor may take up to one step
  longer. The 1 s value is MacPadify's choice: neither libinput's nor Apple's public docs state a
  timing. It is listed for hardware calibration in `references/macos-trackpad.md` §3. The
  reference's per-frame summing with a per-frame floor was rejected: it never started a slow drag,
  and its result depended on the sample rate.
- **Pending thumb** (review SEM-01): while a resting thumb may still be promoted (§3), travel alone does
  not begin the drag. Every finger must also have moved at least the promotion threshold along the
  fingers' mean direction, and the thumb must have followed less than half of the mean motion. One
  finger leading alone is not a three-finger hand moving, and a thumb trailing the hand by a little
  is still moving with it: the tracker promotes it, and the touch becomes a four-finger swipe.
- **Four or more fingers while dragging** go to `Releasing` (drag peak ≠ 3, i.e. a fourth finger that
  was not resting at `Begin`). `accepts_count` is true while the drag owns the touch, so the arbiter does
  not cut the owner off on a 4th finger. The Releasing grace then applies, and the peak keeps the drag
  from resuming.
- **Two fingers while dragging** keep the drag when `continue_with_two_fingers` or
  `continue_with_one_finger` is on, and otherwise enter `Releasing`.
- **One finger while dragging** keeps the drag only when `continue_with_one_finger` is on (the
  default), with no time or speed limit: the finger anchors the item while the others reposition
  (reference issues #101, #103). The option includes two fingers, which 3 → 1 passes through. Under
  the Windows pointer engine it then emits nothing: Windows moves the pointer for one finger and
  the button stays held. Under the MacPadify pointer engine the drag moves it (`Change`).
- **Pointing or scrolling while `Releasing`** ends the drag at once (libinput does too), because
  Windows moves the pointer for those fingers and would drag the item along: one or two settled
  fingers of which one moved `RELEASE_POINT_MM` (1.5 mm). Fingers left over from the drag count
  only after `RELEASE_STRAGGLE` (100 ms), because fingers rarely lift together.
- **A key press while `Releasing`** ends the drag at once (reference issue #86): apps ignore
  Ctrl+C while a button is held. The agent looks for a new key every 10 ms during the delay only
  (`mp_platform::KeyWatch`) and calls `Engine::end_release_delay`.
- **Three contacts that are not a hand** (reference issues #19, #73, #106). If two fingers scrolled
  `SCROLL_MM` (3 mm) before the third contact landed, the touch is `Failed`. If a contact landed
  within `SIDE_GRIP_MM` (5 mm) of the left or right edge and has not moved, the drag waits for it.
- **`move_cursor_only`** is a mapper choice: the same recognizer events move the cursor, and no
  button is pressed or released.
- **`release_delay_ms = 0`** ends the drag on the frame that leaves `Dragging`, with no `Releasing` state.
- **Still frames** while `Dragging` emit `Change` with zero delta. The mapper's `smoothing_frames`
  window counts frames (reference `CursorAveraging`). Dropping still frames would hold pending motion
  until the next move. Frames dropped by the jump filter, id changes or non-finite deltas emit nothing.
  The frame on which a resting thumb is promoted is not an id change for the drag (the thumb was not
  one of its fingers), so it still emits its `Change`.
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
Tap travel counts fingers only (review DISC-03): a resting thumb that shifts while three fingers
tap does not spoil the tap, the same way it does not count toward the finger count.

Custom three-finger swipe bindings (`swipe_*_three`, global or in an app rule) do not make three
fingers eligible under `dragging.style = three_finger` (`config.rs` `custom_swipe_fingers`). The
drag owns three-finger motion there, so such a binding is inert until the drag style changes. Named
three-finger options are moved to four by config resolution (`validate.rs` rule 1).

A resting thumb that is promoted to a finger mid-gesture (§3) changes the finger count by one,
with every finger already settled, and sets `thumb_promoted` on that frame. `Swipe` then re-anchors at the new count, on the frame of the
promotion if it is tracking, or one frame later if it is still waiting, so a four-finger swipe
whose fourth contact started low is still a four-finger swipe. Only that flag permits the
re-anchor: any other count change cancels the swipe, including a settled contact joining without a
promotion (a palm turning into a finger, review SEM-04). A finger that lands mid-swipe is unsettled
and still cancels it, and so does a settled finger lifting.

Rule: a finger count change cancels the touch's swipe for the rest of the touch, except a
resting-thumb promotion (above), which re-anchors. Otherwise the fingers that remain do not start a
new swipe until every contact has lifted. This holds from the moment the swipe anchors (all fingers
settled), whether or not the fingers have moved, so a hand that rests on four fingers, loses one,
and then swipes three does not swipe. A swipe that has fired is spent the same way (§5 touch
session). A new swipe from the remaining fingers would be a re-anchor, which the rule above forbids
except for the resting-thumb promotion. Changing this rule means changing that sentence, the
promotion exception above, and the tests below. Tests:
`recognizers::swipe::tests::anchored_count_change_fails_and_the_touch_never_re_anchors` and
`mp-actions/tests/pipeline.rs` `count_change_on_an_anchored_swipe_cancels_it_for_the_whole_touch`,
`committed_swipe_is_not_switched_by_a_later_count_change`, and
`one_touch_fires_one_swipe_even_with_no_cooldown` (the spent guard).

**Followed swipes.** Something moves with the fingers for swipes left and right with the fingers of
`swipe_between_desktops`, and up with those of `mission_control` (`EngineConfig::follow_*`). They are
`GestureKind::Follow` with `Begin`, `Change` per frame, and one `End` or `Cancel`:
- They begin at 5 mm under the direction rule of the others, keep that direction, and own the touch. `mm` is
  the way from the start, less when the fingers go back.
- The first finger that lifts ends it. At 0.08 mm/ms or faster the fingers decide by where they go; slower, it
  counts from `swipe_min_distance_mm` on. Fingers silent for 50 ms are at rest.
- Another finger, a click, or a hand that closes or opens within `swipe_min_distance_mm` cancels it. In the last
  case the thumb pinch may still follow. Otherwise the touch is spent, however it ended.
- A cooldown holds back one-shot swipes, not these: desktops are often switched twice in a row.
- The mapper settles binding, app rule and sandbox at `Begin`. An action that cannot follow runs once, at
  `swipe_min_distance_mm` or at the `End` of a shorter flick.

### 4.3 Scroll and page swipe (`scroll.rs`)
Only with `scroll_engine = macpadify`; Windows pans otherwise.
- Begins once both settled fingers went the same way for 1 mm. That first motion is delivered with
  `Begin`, so nothing is lost.
- Page swipe: a sideways flick of `swipe_min_distance_mm` within 150 ms. Sideways motion therefore waits
  at most that long before it scrolls; vertical motion does not wait.
- Axis lock: motion at least 2 × as far along one axis scrolls that axis only, until the other one has
  4 mm of its own.
- The gesture belongs to the two fingers it began with. A palm that lands later is ignored.
- Momentum: when both fingers have lifted, the scroll goes on from the speed of the last 50 ms (at least
  0.05, at most 5 mm/ms) and decays exponentially (§6). Fingers that rested before they lifted throw
  nothing. It stops at a new touch, at a key press, or below 0.02 mm/ms.
- While Windows does the pinch zoom, two fingers that change their distance by `pinch_min_scale` are its
  pinch: they do not scroll until they have lifted.
- A coasting scroll does not keep another touchpad from starting its own gesture
  (`mp-agent/src/ownership.rs`).

### 4.4 Pinch and rotate (`pinch.rs`, `rotate.rs`)
- `pair.rs` tells the three two-finger gestures apart: fingers that move as one pair scroll.
- Pinch begins when the distance between the two fingers (at least 8 mm) has changed by
  `pinch_min_scale`. Every `Change` carries the scale since the last event: their product is the zoom.
- Rotate fires once per touch, at `rotate_min_deg`. The fingers must be at least 10 mm apart, and a pair
  that has moved more than 3 mm together is not rotating.

### 4.5 Pointer (`pointer.rs`)
Only with `pointer_engine = macpadify`; Windows moves the pointer otherwise.
- One settled finger, from 0.3 mm on, so a tap does not nudge the pointer.
- A second contact is allowed when it only holds the pad's button down, or is a thumb at rest near the
  bottom edge. The finger that moves is then the pointer.
- The finger left over from a bigger gesture must be alone for 150 ms first: fingers rarely lift
  together, and the last one slides.

### 4.6 Clicks (`click.rs`)
Three fingers → `bindings.click_three`. The bottom-left corner (a quarter of the width and of the height)
→ secondary click. A press 1.5 × as hard as the click itself, and harder by at least 8 % of the pad's
range → force click (Look up).
- Windows makes its own click of every press. For the first two the mouse hook swallows it, and that click
  reaches the hook at about the same time as the report that shows the press. So the decision is made
  one report earlier: `Engine::claims_click` says what a press *would* be, the hook goes by it
  (WINDOWS_INTEGRATION.md §3), and the press itself follows the same claim.
- A force click comes on top of the ordinary click, as on macOS.

### 4.7 Thumb pinch (`thumb_pinch.rs`)
The hand is every touching contact, whether or not the tracker calls one a thumb. Closing by a quarter of
its size is Launchpad, spreading by a quarter is Show Desktop. What makes the gesture is that contacts
move *against* each other (`hand_opposes`); a swipe and a three-finger drag ask the same question
before they begin, so a pinch never starts one.

### 4.8 Tap-and-drag with drag lock (`tap_drag.rs`)
A tap, then a second touch within `double_tap_window_ms` that moves further than a tap may: the button
goes down there, so Windows does not see a double click. Lifting keeps it down, with no time limit, and the
item can be carried over several strokes. A tap or a press of the pad drops it, and the click Windows makes of
that is swallowed. An engine reset (lock screen, sleep, pause, device lost) releases it too. Under the Windows
pointer engine Windows moves the pointer and the recognizer only holds the button.

## 5. Arbiter (`mp-engine/src/arbiter.rs`)

- While no owner: feed all enabled recognizers; collect `Begin` proposals; highest priority
  wins; all others `reset()`. Same-priority tie ⇒ lower `RecognizerId` (stable).
- While owned: only the owner receives updates until it returns `End`/`Fail`, or the finger
  set changes in a way the owner declared it cannot handle (`accepts_count(n)`).
- Discrete gestures (Swipe, EdgeSwipe, ThumbPinch, Tap, Rotate) end immediately after Begin.
  A `Begin` whose events carry `Phase::Discrete` is one-shot: the arbiter emits it, owns nothing,
  and starts a `gesture_cooldown_ms` window for the gesture's own finger count (from the event,
  e.g. `Tap { fingers }`, not the frame it fired on). `ThumbPinch` counts as 3, the thumb
  excluded, the same unit as `Swipe { fingers }`. Swipes (`Swipe`, `PageSwipe`,
  `EdgeSwipeFromRight`) of that count are dropped during the window. Taps, `ThumbPinch`,
  `Rotate`, other counts and continuous gestures are unaffected: only swipes are debounced.
- Touch session: one touch (first finger down to finger count 0, or to `TouchState::new_touch`
  when a hand lands around a resting thumb) fires at most one discrete gesture from touch
  frames. Recognizers are reset after a discrete win, so the arbiter marks the session spent and
  drops further discrete begins until every finger lifts or a new touch begins. The cooldown is a
  separate debounce between sessions. Tick-driven discretes (a tap resolved after its window)
  belong to an earlier touch and neither spend nor are blocked by the current session.
- The owner is cancelled (its `cancel` events are emitted, then everything is reset) when the
  finger count is one it does not accept. Owner `Fail` also runs `cancel` before releasing; if
  that emits no `End`/`Cancel`, the arbiter emits a `Cancel` of the owner's `Begin` kind, so a
  held output is always released. A `Begin` proposed by the owner is ignored.
- `tick` reaches only recognizers whose `next_deadline` has passed. An expired cooldown is cleared
  on the first frame or tick at or after its end.
- Disabled-by-config recognizers are not constructed (`recognizers::build`).

## 6. Transfer curves (`mp-actions/src/transfer.rs`)

- Pointer/drag: `px = mm × dpi/25.4 × gain(speed) × accel(v)`.
  - `gain(s) = 0.5 × 4^s` (s∈[0,1] → 0.5×…2×).
  - Drag accel: the reference sigmoid
    `0.7 + 0.8·σ(2.6a·(v − 1 + (3 − log2(0.8/0.3 − 1))/(2.6a)) − 3)` with a = acceleration×2;
    a=0 ⇒ 1.0. Velocity v normalized to "1 = average speed" ≈ 0.08 mm/ms.
    Deliberate taper below the default: for sliders under 0.5 (a < 1) the output is blended toward 1.0
    as `1 + min(a,1)·(raw − 1)`. The raw sigmoid tends to ≈0.959 at a→0⁺, so this meets the flat a=0
    curve (1.0) without a jump. a ≥ 1 (default slider 0.5 and above) is the raw sigmoid unchanged.
  - Finger speed for `a` is `|delta| / Δt` of the drag frame (ms); a frame with no time elapsed
    reuses the previous speed. The speed is clamped to 0‥4 × average (NaN counts as 0).
  - `dragging.smoothing_frames` = N averages the last N frames of px motion. The lag is owed,
    and End emits the owed motion. Cancel drops it.
  - Sub-pixel remainder carried between frames (reference `_decimalX`). End rounds the last
    remainder to nearest, so a finished drag is within ½ px of its exact total.
  - Non-finite input is never propagated: NaN deltas are dropped, non-finite or ≤ 0 DPI falls
    back to 96, and out-of-range sliders clamp (non-finite sliders use the spec default).
- Pointer (macpadify engine): `px = mm × dpi/25.4 × 2 × gain(tracking_speed) × a(v)`, where `a` rises
  smoothly from 1 below 0.03 mm/ms to `1 + 4 × acceleration` from 0.4 mm/ms on. Slow aiming is exact. A
  touchpad's own `tracking_speed` replaces the global one.
- Pinch: one wheel notch with Ctrl per factor 1.2, on a logarithmic scale, so a pinch and its reverse
  cancel out.
- Scroll (macpadify engine): wheel units = mm × 120/`mm_per_notch(speed)`; hi-res wheel
  deltas sent as-is (Windows supports < 120). Momentum: v₀ from last 50 ms, exponential decay
  τ = {short: 120, natural: 325, long: 600} ms (macOS ≈ 325), stop at < 0.02 mm/ms or on touch.

## 7. EngineConfig

`EngineConfig::compile(&Settings, &DeviceInfo) -> EngineConfig` converts every user value to
engine units once (mm, µs, enabled recognizer list). The engine never reads `Settings`.

## 8. Test strategy

- Unit tests per recognizer with scripted frames (`mp-engine/src/testkit.rs`:
  `Script::new().down(..).hold_ms(..).move_all(..).up_all().frames()`, TESTING.md §4).
- Golden replay tests: `fixtures/*.mprec` → events must equal `fixtures/*.events`.
  Record real ones on Windows with `macpadify-replay record`.
