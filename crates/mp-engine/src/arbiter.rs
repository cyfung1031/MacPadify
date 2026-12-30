//! Exclusive ownership between recognizers. GESTURE_ENGINE.md §5.

use mp_core::{Micros, Vec2};

use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::recognizers::click::ClickRecognizer;
use crate::recognizers::thumb_pinch::hand_opposes;
use crate::recognizers::{self, Proposal, Recognizer};
use crate::tracker::TouchState;

/// How long the click of the tap that ended a drag stays claimed: Windows makes it after the tap,
/// at the latest once its own double-tap time has passed.
const CLAIM_TAIL: Micros = Micros::from_ms(400);

/// Feeds every recognizer and grants exclusive ownership of the touch to one of them.
pub struct Arbiter {
    recognizers: Vec<Box<dyn Recognizer>>,
    /// Index into `recognizers` of the current owner.
    owner: Option<usize>,
    /// Kind of the owner's `Begin`, so a silent owner `Fail` can still be terminated with a
    /// `Cancel` (the mapper must release whatever the `Begin` pressed).
    owner_kind: Option<GestureKind>,
    /// (finger count, until) — swipes of this finger count are ignored until `until`.
    cooldown: Option<(u8, Micros)>,
    /// The current touch session already produced a discrete gesture: no further discrete
    /// gesture until every finger lifts. Recognizers are reset after a discrete win, so this is
    /// what keeps one physical touch from firing a one-shot gesture twice.
    spent: bool,
    /// Finger count of the most recent touch frame. Used when a cooldown starts from a tick.
    count: u8,
    /// Physical clicks. They go on beside the owner, so they are not arbitrated.
    clicks: ClickRecognizer,
    /// A gesture that claimed clicks has ended, and Windows' click for it may still come.
    claim_until: Option<Micros>,
}

/// What a recognizer is fed this round.
#[derive(Clone, Copy)]
enum Input<'a> {
    Touch(&'a TouchState),
    Tick,
}

impl Arbiter {
    /// An arbiter with the recognizers `cfg` enables.
    pub fn new(cfg: &EngineConfig) -> Self {
        Arbiter::with_recognizers(recognizers::build(cfg))
    }

    fn with_recognizers(recognizers: Vec<Box<dyn Recognizer>>) -> Self {
        Arbiter {
            recognizers,
            owner: None,
            owner_kind: None,
            cooldown: None,
            spent: false,
            count: 0,
            clicks: ClickRecognizer::new(),
            claim_until: None,
        }
    }

    /// Rebuild after a settings change; cancels the owner first (stuck-button guard).
    pub fn rebuild(&mut self, cfg: &EngineConfig, now: Micros, out: &mut Vec<GestureEvent>) {
        self.cancel_owner(now, out);
        *self = Arbiter::new(cfg);
    }

    /// Feed one touch frame. Rules (GESTURE_ENGINE.md §5):
    /// - An owner receives every frame. It ends by returning `End` or `Fail`. If the finger count
    ///   is one it does not accept (`accepts_count`), it is fed that frame first, so it can end
    ///   gracefully, and cancelled only if it still owns the touch afterwards.
    /// - With no owner, every recognizer is fed. Among `Begin` proposals the highest priority wins,
    ///   with the lower `RecognizerId` breaking ties. The other recognizers are reset.
    /// - A `Begin` containing a `Discrete` event is one-shot: it ends at once and starts a
    ///   cooldown for the gesture's finger count. Swipes of that count are dropped during the
    ///   cooldown.
    /// - One touch session (first finger down to last finger up) yields at most one discrete
    ///   gesture from touch frames: after one fires, discrete begins are dropped until the
    ///   finger count returns to zero, or a new touch begins around a resting thumb
    ///   (`TouchState::new_touch`). A new touch can fire again (subject to the cooldown).
    pub fn update(&mut self, s: &TouchState, cfg: &EngineConfig, out: &mut Vec<GestureEvent>) {
        self.count = s.count;
        if s.new_touch {
            self.spent = false;
        }
        self.expire_cooldown(s.t);
        let dragging = matches!(self.owner_kind, Some(GestureKind::Drag { .. }));
        self.clicks.update(s, cfg, !dragging, out);
        let claimed = self.owner_claims();
        match self.owner {
            Some(i) => {
                self.feed_owner(i, Input::Touch(s), s.t, cfg, out);
                if let Some(i) = self.owner {
                    if !self.recognizers[i].accepts_count(s.count) {
                        self.terminate_owner(i, s.t, out);
                        self.release();
                    }
                }
            }
            None => self.arbitrate(Input::Touch(s), s.t, cfg, out),
        }
        if s.count == 0 {
            self.spent = false;
        }
        if claimed && !self.owner_claims() {
            self.claim_until = Some(Micros(s.t.0.saturating_add(CLAIM_TAIL.0)));
        }
    }

    fn owner_claims(&self) -> bool {
        self.owner
            .is_some_and(|i| self.recognizers[i].claims_click())
    }

    /// Whether the next press of the pad's button, or the one in progress, is MacPadify's.
    pub fn claims_click(&self) -> bool {
        self.clicks.claims() || self.owner_claims() || self.claim_until.is_some()
    }

    /// Deliver a deadline. Only recognizers whose `next_deadline` has passed are ticked.
    pub fn tick(&mut self, now: Micros, cfg: &EngineConfig, out: &mut Vec<GestureEvent>) {
        self.expire_cooldown(now);
        match self.owner {
            Some(i) => self.feed_owner(i, Input::Tick, now, cfg, out),
            None => self.arbitrate(Input::Tick, now, cfg, out),
        }
    }

    /// The owner's gesture is over but its button is still held (see
    /// [`Recognizer::in_release_delay`]).
    pub fn in_release_delay(&self) -> bool {
        self.owner
            .is_some_and(|i| self.recognizers[i].in_release_delay())
    }

    /// Ends the release delay now instead of at its deadline. Does nothing outside one.
    pub fn end_release_delay(&mut self, now: Micros, out: &mut Vec<GestureEvent>) {
        if let Some(i) = self.owner.filter(|_| self.in_release_delay()) {
            out.extend(self.recognizers[i].end_release_delay(now));
            self.release();
        }
    }

    /// Earliest pending recognizer deadline or cooldown end.
    pub fn next_deadline(&self) -> Option<Micros> {
        let rec = self
            .recognizers
            .iter()
            .filter_map(|r| r.next_deadline())
            .min();
        let cool = self.cooldown.map(|(_, until)| until);
        rec.into_iter().chain(cool).chain(self.claim_until).min()
    }

    /// Cancels the owner (emitting its `Cancel` into `out`), resets every recognizer and clears
    /// the cooldown and session state.
    pub fn cancel_owner(&mut self, now: Micros, out: &mut Vec<GestureEvent>) {
        if let Some(i) = self.owner {
            self.terminate_owner(i, now, out);
        }
        self.owner = None;
        self.owner_kind = None;
        for r in &mut self.recognizers {
            r.reset();
        }
        self.cooldown = None;
        self.spent = false;
        self.clicks.reset();
        self.claim_until = None;
    }

    /// Number of constructed recognizers (disabled ones are not built).
    pub fn recognizer_count(&self) -> usize {
        self.recognizers.len()
    }

    /// Feed the owner and act on its proposal. Does nothing when a tick is not yet due.
    fn feed_owner(
        &mut self,
        i: usize,
        input: Input<'_>,
        now: Micros,
        cfg: &EngineConfig,
        out: &mut Vec<GestureEvent>,
    ) {
        let Some(proposal) = poll(self.recognizers[i].as_mut(), input, now, cfg) else {
            return;
        };
        match proposal {
            Proposal::Idle | Proposal::Possible => {}
            Proposal::Continue(events) | Proposal::Late(events) => out.extend(events),
            Proposal::End(events) => {
                let followed = events.iter().find_map(|e| match e.kind {
                    GestureKind::Follow { fingers, .. } => Some((fingers, e.phase)),
                    _ => None,
                });
                out.extend(events);
                self.release();
                if let Some((fingers, phase)) = followed {
                    // The touch has had its gesture, also when the fingers went back. Only a hand that
                    // turned out to close or open may still do that.
                    self.spent =
                        !matches!(input, Input::Touch(s) if cfg.thumb_pinch && hand_opposes(s));
                    if phase == Phase::End {
                        self.cool(fingers, now, cfg);
                    }
                }
            }
            Proposal::Fail => {
                self.terminate_owner(i, now, out);
                self.release();
            }
            Proposal::Begin(_) => {
                // Static text: this can repeat every frame if a recognizer misbehaves.
                log::debug!("recognizer proposed Begin while owning the touch; ignored");
            }
        }
    }

    /// Give up ownership without emitting anything and reset every recognizer.
    /// Ends the owner's gesture on every path that takes ownership away (Fail, a finger count it
    /// does not accept, reset). An owner has emitted a `Begin`, so downstream holds state for it
    /// (a pressed button, the agent's device ownership). Its `cancel` gets the chance to clean
    /// up; if that emits no `End`/`Cancel`, the arbiter emits a Cancel of the Begin's kind.
    fn terminate_owner(&mut self, i: usize, now: Micros, out: &mut Vec<GestureEvent>) {
        let before = out.len();
        out.extend(self.recognizers[i].cancel(now));
        let terminated = out[before..]
            .iter()
            .any(|e| matches!(e.phase, Phase::End | Phase::Cancel));
        if !terminated {
            if let Some(kind) = self.owner_kind {
                out.push(GestureEvent {
                    t: now,
                    phase: Phase::Cancel,
                    kind: at_rest(kind),
                });
            }
        }
    }

    fn release(&mut self) {
        self.owner = None;
        self.owner_kind = None;
        for r in &mut self.recognizers {
            r.reset();
        }
    }

    /// No owner: gather `Begin` proposals and grant the best one.
    fn arbitrate(
        &mut self,
        input: Input<'_>,
        now: Micros,
        cfg: &EngineConfig,
        out: &mut Vec<GestureEvent>,
    ) {
        let mut winner: Option<(usize, EventBuf)> = None;
        for i in 0..self.recognizers.len() {
            let Some(proposal) = poll(self.recognizers[i].as_mut(), input, now, cfg) else {
                continue;
            };
            let events = match proposal {
                Proposal::Begin(events) => events,
                Proposal::Late(events) => {
                    out.extend(events);
                    continue;
                }
                _ => continue,
            };
            if self.suppressed(&events, input) {
                self.recognizers[i].reset();
                continue;
            }
            let beats = match &winner {
                None => true,
                Some((j, _)) => self.beats(i, *j),
            };
            if beats {
                winner = Some((i, events));
            }
        }

        let Some((w, events)) = winner else { return };
        for (k, r) in self.recognizers.iter_mut().enumerate() {
            if k != w {
                out.extend(r.overtaken(now));
                r.reset();
            }
        }
        let discrete = events.iter().find(|e| e.phase == Phase::Discrete).copied();
        let begin = events
            .iter()
            .find(|e| e.phase == Phase::Begin)
            .map(|e| e.kind);
        out.extend(events);
        if let Some(d) = discrete {
            self.recognizers[w].reset();
            self.owner = None;
            if matches!(input, Input::Touch(_)) {
                // A tick-driven decision (a tap resolved after its window) concerns an earlier
                // touch; only a discrete fired from touch frames spends the current session.
                self.spent = true;
            }
            let fingers = gesture_fingers(&d.kind).unwrap_or(self.count);
            self.cool(fingers, now, cfg);
        } else {
            self.owner = Some(w);
            self.owner_kind = begin;
        }
    }

    fn cool(&mut self, fingers: u8, now: Micros, cfg: &EngineConfig) {
        if cfg.cooldown > Micros::ZERO {
            // Saturating: `now` comes from device timestamps and must not overflow.
            let until = Micros(now.0.saturating_add(cfg.cooldown.0));
            self.cooldown = Some((fingers, until));
        }
    }

    /// True when `i` should beat `j`: higher priority, or equal priority and lower id.
    fn beats(&self, i: usize, j: usize) -> bool {
        let (a, b) = (&self.recognizers[i], &self.recognizers[j]);
        a.priority() > b.priority() || (a.priority() == b.priority() && a.id() < b.id())
    }

    /// A discrete begin is ignored when the touch session is already spent (touch input only),
    /// or when it is a swipe of the cooldown's finger count. In a spent session the fingers that
    /// are still down do not start to scroll or zoom, or a followed swipe, either. The next touch may
    /// be a followed swipe at once: desktops are often switched twice in a row.
    fn suppressed(&self, events: &[GestureEvent], input: Input<'_>) -> bool {
        let spent = self.spent && matches!(input, Input::Touch(_));
        let scrolls = |e: &GestureEvent| {
            matches!(
                e.kind,
                GestureKind::Scroll { .. } | GestureKind::Pinch { .. } | GestureKind::Follow { .. }
            )
        };
        if spent && events.iter().any(scrolls) {
            return true;
        }
        events
            .iter()
            .filter(|e| e.phase == Phase::Discrete)
            .any(|e| {
                let cooling = is_swipe(&e.kind)
                    && matches!(self.cooldown, Some((c, _))
                    if c == gesture_fingers(&e.kind).unwrap_or(self.count));
                spent || cooling
            })
    }

    fn expire_cooldown(&mut self, now: Micros) {
        if self.claim_until.is_some_and(|until| now >= until) {
            self.claim_until = None;
        }
        if let Some((_, until)) = self.cooldown {
            if now >= until {
                self.cooldown = None;
            }
        }
    }
}

/// Finger count a gesture was performed with, when its kind records it.
fn gesture_fingers(kind: &GestureKind) -> Option<u8> {
    match *kind {
        GestureKind::Tap { fingers }
        | GestureKind::DoubleTap { fingers }
        | GestureKind::PageSwipe { fingers, .. }
        | GestureKind::Swipe { fingers, .. }
        | GestureKind::Follow { fingers, .. } => Some(fingers),
        GestureKind::EdgeSwipeFromRight => Some(2),
        // Thumb + three fingers. The thumb is not a finger (GESTURE_ENGINE.md §3), so the count is
        // three, the unit `Swipe { fingers }` uses.
        GestureKind::ThumbPinch { .. } => Some(3),
        _ => None,
    }
}

/// Swipe-like gestures, the ones `gesture_cooldown_ms` debounces (SETTINGS_SPEC.md).
fn is_swipe(kind: &GestureKind) -> bool {
    matches!(
        kind,
        GestureKind::Swipe { .. } | GestureKind::PageSwipe { .. } | GestureKind::EdgeSwipeFromRight
    )
}

/// `kind` with its per-event motion zeroed, for a synthesized terminal event.
fn at_rest(kind: GestureKind) -> GestureKind {
    match kind {
        GestureKind::PointerMove { .. } => GestureKind::PointerMove { delta: Vec2::ZERO },
        GestureKind::Scroll { .. } => GestureKind::Scroll {
            delta: Vec2::ZERO,
            momentum: false,
        },
        GestureKind::Pinch { .. } => GestureKind::Pinch { scale: 1.0 },
        GestureKind::Drag { .. } => GestureKind::Drag { delta: Vec2::ZERO },
        other => other,
    }
}

/// Input for one recognizer, or `None` when a tick is not due for it.
fn poll(
    r: &mut dyn Recognizer,
    input: Input<'_>,
    now: Micros,
    cfg: &EngineConfig,
) -> Option<Proposal> {
    match input {
        Input::Touch(s) => Some(r.update(s, cfg)),
        Input::Tick => {
            if r.next_deadline().is_some_and(|d| d <= now) {
                Some(r.tick(now, cfg))
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use mp_config::Settings;
    use mp_core::{DeviceInfo, Vec2};

    use crate::event::GestureKind;
    use crate::recognizers::RecognizerId;

    fn cfg() -> EngineConfig {
        EngineConfig::compile(&Settings::default(), &DeviceInfo::mock())
    }

    /// Scripted recognizer. Everything it is asked to do is written to a shared log so tests
    /// can inspect it after the arbiter owns it.
    #[derive(Default)]
    struct Shared {
        calls: Vec<(RecognizerId, &'static str)>,
        /// Proposals returned by `update` and `tick`, front first. `Idle` when empty.
        script: VecDeque<Proposal>,
        deadline: Option<Micros>,
    }

    type Handle = Arc<Mutex<Shared>>;

    struct Fake {
        id: RecognizerId,
        priority: u8,
        accepts: fn(u8) -> bool,
        h: Handle,
    }

    impl Fake {
        fn boxed(
            id: RecognizerId,
            priority: u8,
            accepts: fn(u8) -> bool,
        ) -> (Box<dyn Recognizer>, Handle) {
            let h: Handle = Arc::new(Mutex::new(Shared::default()));
            (
                Box::new(Fake {
                    id,
                    priority,
                    accepts,
                    h: h.clone(),
                }),
                h,
            )
        }

        fn log(&self, what: &'static str) {
            self.h.lock().unwrap().calls.push((self.id, what));
        }

        fn next(&self) -> Proposal {
            self.h
                .lock()
                .unwrap()
                .script
                .pop_front()
                .unwrap_or(Proposal::Idle)
        }
    }

    impl Recognizer for Fake {
        fn id(&self) -> RecognizerId {
            self.id
        }
        fn priority(&self) -> u8 {
            self.priority
        }
        fn accepts_count(&self, n: u8) -> bool {
            (self.accepts)(n)
        }
        fn update(&mut self, _s: &TouchState, _cfg: &EngineConfig) -> Proposal {
            self.log("update");
            self.next()
        }
        fn tick(&mut self, _now: Micros, _cfg: &EngineConfig) -> Proposal {
            self.log("tick");
            let p = self.next();
            self.h.lock().unwrap().deadline = None;
            p
        }
        fn next_deadline(&self) -> Option<Micros> {
            self.h.lock().unwrap().deadline
        }
        fn reset(&mut self) {
            self.log("reset");
        }
        fn cancel(&mut self, _now: Micros) -> EventBuf {
            self.log("cancel");
            EventBuf::one(ev(0, Phase::Cancel))
        }
    }

    fn ev(t_ms: u64, phase: Phase) -> GestureEvent {
        GestureEvent {
            t: Micros::from_ms(t_ms),
            phase,
            kind: GestureKind::Drag { delta: Vec2::ZERO },
        }
    }

    /// A four-finger swipe (the fake recognizers' usual discrete gesture).
    fn discrete(t_ms: u64) -> GestureEvent {
        swipe(t_ms, 4)
    }

    fn swipe(t_ms: u64, fingers: u8) -> GestureEvent {
        GestureEvent {
            t: Micros::from_ms(t_ms),
            phase: Phase::Discrete,
            kind: GestureKind::Swipe {
                fingers,
                dir: mp_core::geom::Direction::Left,
            },
        }
    }

    fn tap(t_ms: u64, fingers: u8) -> GestureEvent {
        GestureEvent {
            t: Micros::from_ms(t_ms),
            phase: Phase::Discrete,
            kind: GestureKind::Tap { fingers },
        }
    }

    fn touch(t_ms: u64, count: u8) -> TouchState {
        TouchState {
            t: Micros::from_ms(t_ms),
            count,
            ..TouchState::default()
        }
    }

    fn arbiter(recs: Vec<(Box<dyn Recognizer>, Handle)>) -> (Arbiter, Vec<Handle>) {
        let handles = recs.iter().map(|(_, h)| h.clone()).collect();
        let arb = Arbiter::with_recognizers(recs.into_iter().map(|(r, _)| r).collect());
        (arb, handles)
    }

    fn any_count(_: u8) -> bool {
        true
    }

    fn only_two(n: u8) -> bool {
        n == 2
    }

    fn calls(h: &Handle) -> Vec<&'static str> {
        h.lock().unwrap().calls.iter().map(|(_, w)| *w).collect()
    }

    fn script(h: &Handle, proposals: Vec<Proposal>) {
        h.lock().unwrap().script.extend(proposals);
    }

    fn set_deadline(h: &Handle, t: Option<Micros>) {
        h.lock().unwrap().deadline = t;
    }

    #[test]
    fn empty_arbiter_is_inert() {
        let cfg = cfg();
        let mut arb = Arbiter::with_recognizers(Vec::new());
        let mut out = Vec::new();
        arb.update(&touch(0, 2), &cfg, &mut out);
        arb.tick(Micros::from_ms(100), &cfg, &mut out);
        assert!(out.is_empty());
        assert_eq!(arb.next_deadline(), None);
        assert_eq!(arb.recognizer_count(), 0);
    }

    #[test]
    fn begin_grants_ownership_and_emits_events() {
        let cfg = cfg();
        let (r, h) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![(r, h.clone())]);
        script(
            &h,
            vec![Proposal::Begin(EventBuf::one(ev(1, Phase::Begin)))],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin)]);
        assert_eq!(arb.owner, Some(0));
    }

    #[test]
    fn owner_receives_updates_and_others_do_not() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (b, hb) = Fake::boxed(RecognizerId::Rotate, 45, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone()), (b, hb.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(ev(1, Phase::Begin))),
                Proposal::Continue(EventBuf::one(ev(2, Phase::Change))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        let before_b = calls(&hb).len();
        arb.update(&touch(9, 2), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin), ev(2, Phase::Change)]);
        assert_eq!(
            calls(&hb).len(),
            before_b,
            "non-owner must not be fed while owned"
        );
        assert_eq!(calls(&ha).last(), Some(&"update"));
    }

    #[test]
    fn highest_priority_begin_wins_and_others_are_reset() {
        let cfg = cfg();
        let (lo, hlo) = Fake::boxed(RecognizerId::Pointer, 10, any_count);
        let (hi, hhi) = Fake::boxed(RecognizerId::EdgeSwipe, 90, any_count);
        let (mid, hmid) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![
            (lo, hlo.clone()),
            (hi, hhi.clone()),
            (mid, hmid.clone()),
        ]);
        script(
            &hlo,
            vec![Proposal::Begin(EventBuf::one(ev(1, Phase::Begin)))],
        );
        script(
            &hhi,
            vec![Proposal::Begin(EventBuf::one(ev(2, Phase::Begin)))],
        );
        script(
            &hmid,
            vec![Proposal::Begin(EventBuf::one(ev(3, Phase::Begin)))],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        assert_eq!(out, vec![ev(2, Phase::Begin)]);
        assert_eq!(arb.owner, Some(1));
        assert!(calls(&hlo).contains(&"reset"));
        assert!(calls(&hmid).contains(&"reset"));
        assert!(!calls(&hhi).contains(&"reset"), "the winner is not reset");
    }

    #[test]
    fn equal_priority_ties_go_to_lower_recognizer_id() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (b, hb) = Fake::boxed(RecognizerId::Pinch, 60, any_count);
        // Listed in reverse id order so the tie-break is not just list order.
        let (mut arb, _) = arbiter(vec![(b, hb.clone()), (a, ha.clone())]);
        script(
            &ha,
            vec![Proposal::Begin(EventBuf::one(ev(1, Phase::Begin)))],
        );
        script(
            &hb,
            vec![Proposal::Begin(EventBuf::one(ev(2, Phase::Begin)))],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 3), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin)], "Swipe < Pinch");
        assert_eq!(arb.owner, Some(1), "Swipe sits at index 1 in this arbiter");
    }

    #[test]
    fn non_begin_proposals_do_not_reset_others_or_grant() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (b, hb) = Fake::boxed(RecognizerId::Pinch, 55, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone()), (b, hb.clone())]);
        script(&ha, vec![Proposal::Possible, Proposal::Idle]);
        script(&hb, vec![Proposal::Fail]);
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        arb.update(&touch(2, 2), &cfg, &mut out);
        assert!(out.is_empty());
        assert_eq!(arb.owner, None);
        assert!(!calls(&ha).contains(&"reset"));
        assert!(!calls(&hb).contains(&"reset"));
    }

    #[test]
    fn owner_possible_and_idle_keep_ownership() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(ev(1, Phase::Begin))),
                Proposal::Idle,
                Proposal::Possible,
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        arb.update(&touch(2, 2), &cfg, &mut out);
        arb.update(&touch(3, 2), &cfg, &mut out);
        assert_eq!(arb.owner, Some(0));
        assert_eq!(out, vec![ev(1, Phase::Begin)]);
    }

    #[test]
    fn owner_end_emits_final_events_and_releases() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(ev(1, Phase::Begin))),
                Proposal::End(EventBuf::one(ev(2, Phase::End))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        arb.update(&touch(2, 2), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin), ev(2, Phase::End)]);
        assert_eq!(arb.owner, None);
        assert!(calls(&ha).contains(&"reset"), "owner is reset when it ends");
    }

    #[test]
    fn owner_fail_runs_cancel_before_release() {
        // Review ENG-02: an owner that emitted Begin and then fails is cancelled first.
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(ev(1, Phase::Begin))),
                Proposal::Fail,
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        arb.update(&touch(2, 2), &cfg, &mut out);
        // The fake's cancel emits a Cancel (stamped 0 by the fake).
        assert_eq!(out, vec![ev(1, Phase::Begin), ev(0, Phase::Cancel)]);
        assert_eq!(arb.owner, None);
        let c = calls(&ha);
        let cancel = c.iter().position(|w| *w == "cancel").expect("cancelled");
        assert!(c[cancel..].contains(&"reset"), "reset after cancel");
    }

    /// A three-finger owner whose `cancel` emits nothing. It begins at 1 ms; afterwards it fails
    /// when `fails`, otherwise it continues silently.
    struct Silent {
        fails: bool,
    }

    impl Recognizer for Silent {
        fn id(&self) -> RecognizerId {
            RecognizerId::ThreeFingerDrag
        }
        fn priority(&self) -> u8 {
            75
        }
        fn accepts_count(&self, n: u8) -> bool {
            n == 3
        }
        fn update(&mut self, s: &TouchState, _cfg: &EngineConfig) -> Proposal {
            if s.t == Micros::from_ms(1) {
                Proposal::Begin(EventBuf::one(GestureEvent {
                    t: s.t,
                    phase: Phase::Begin,
                    kind: GestureKind::Drag {
                        delta: Vec2::new(1.0, 1.0),
                    },
                }))
            } else if self.fails {
                Proposal::Fail
            } else {
                Proposal::Continue(EventBuf::new())
            }
        }
        fn tick(&mut self, _now: Micros, _cfg: &EngineConfig) -> Proposal {
            Proposal::Idle
        }
        fn next_deadline(&self) -> Option<Micros> {
            None
        }
        fn reset(&mut self) {}
        fn cancel(&mut self, _now: Micros) -> EventBuf {
            EventBuf::new()
        }
    }

    #[test]
    fn owner_fail_with_silent_cancel_gets_a_synthesized_cancel() {
        let cfg = cfg();
        let mut arb = Arbiter::with_recognizers(vec![Box::new(Silent { fails: true })]);
        let mut out = Vec::new();
        arb.update(&touch(1, 3), &cfg, &mut out);
        arb.update(&touch(2, 3), &cfg, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[1],
            ev(2, Phase::Cancel),
            "Drag at rest, at the fail time"
        );
        assert_eq!(arb.owner, None);
    }

    #[test]
    fn owner_losing_its_count_or_reset_with_silent_cancel_gets_a_synthesized_cancel() {
        // Every path that takes ownership away terminates the gesture, so nothing downstream
        // (a held button, the agent's device ownership) is left waiting for an End.
        let cfg = cfg();
        let mut arb = Arbiter::with_recognizers(vec![Box::new(Silent { fails: false })]);
        let mut out = Vec::new();
        arb.update(&touch(1, 3), &cfg, &mut out);
        arb.update(&touch(2, 2), &cfg, &mut out);
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[1], ev(2, Phase::Cancel));
        assert_eq!(arb.owner, None);

        let mut arb = Arbiter::with_recognizers(vec![Box::new(Silent { fails: false })]);
        let mut out = Vec::new();
        arb.update(&touch(1, 3), &cfg, &mut out);
        arb.cancel_owner(Micros::from_ms(2), &mut out);
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[1], ev(2, Phase::Cancel));
        assert_eq!(arb.owner, None);
    }

    #[test]
    fn owner_begin_proposal_while_owning_is_ignored() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(ev(1, Phase::Begin))),
                Proposal::Begin(EventBuf::one(ev(2, Phase::Begin))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        arb.update(&touch(2, 2), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin)]);
        assert_eq!(arb.owner, Some(0));
    }

    #[test]
    fn non_owner_continue_or_end_is_ignored() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Continue(EventBuf::one(ev(1, Phase::Change))),
                Proposal::End(EventBuf::one(ev(2, Phase::End))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        arb.update(&touch(2, 2), &cfg, &mut out);
        assert!(out.is_empty());
        assert_eq!(arb.owner, None);
    }

    #[test]
    fn owner_is_cancelled_when_finger_count_is_not_accepted() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, only_two);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![Proposal::Begin(EventBuf::one(ev(1, Phase::Begin)))],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        arb.update(&touch(2, 3), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin), ev(0, Phase::Cancel)]);
        assert_eq!(arb.owner, None);
        assert!(calls(&ha).contains(&"cancel"));
    }

    #[test]
    fn owner_end_on_unaccepted_count_does_not_double_cancel() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Scroll, 50, only_two);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(ev(1, Phase::Begin))),
                Proposal::End(EventBuf::one(ev(2, Phase::End))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        arb.update(&touch(2, 3), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin), ev(2, Phase::End)]);
        assert!(!calls(&ha).contains(&"cancel"));
    }

    #[test]
    fn discrete_begin_ends_at_once_and_starts_cooldown_for_count() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(&ha, vec![Proposal::Begin(EventBuf::one(discrete(10)))]);
        let mut out = Vec::new();
        arb.update(&touch(10, 4), &cfg, &mut out);
        assert_eq!(out, vec![discrete(10)]);
        assert_eq!(arb.owner, None, "discrete gestures never own the touch");
        assert_eq!(arb.cooldown, Some((4, Micros::from_ms(360))));
        assert_eq!(arb.next_deadline(), Some(Micros::from_ms(360)));
    }

    #[test]
    fn discrete_begin_of_cooldown_count_is_suppressed() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(discrete(10))),
                Proposal::Begin(EventBuf::one(discrete(50))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 4), &cfg, &mut out);
        arb.update(&touch(50, 4), &cfg, &mut out);
        assert_eq!(
            out,
            vec![discrete(10)],
            "second swipe within cooldown is ignored"
        );
        assert!(
            calls(&ha).contains(&"reset"),
            "suppressed recognizer is reset"
        );
    }

    #[test]
    fn discrete_begin_of_other_count_is_allowed_during_cooldown() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(discrete(10))),
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(swipe(50, 3))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 4), &cfg, &mut out);
        arb.update(&touch(30, 0), &cfg, &mut out);
        arb.update(&touch(50, 3), &cfg, &mut out);
        assert_eq!(out, vec![discrete(10), swipe(50, 3)]);
    }

    #[test]
    fn cooldown_count_comes_from_the_gesture_not_the_current_frame() {
        // Review ENG-03: a 3-finger tap emitted on the lift frame (count 0) cools down 3-finger
        // swipes, not "0-finger" ones; and taps themselves are never debounced.
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(tap(10, 3))),
                Proposal::Begin(EventBuf::one(swipe(120, 3))),
                Proposal::Begin(EventBuf::one(tap(150, 4))),
                Proposal::Begin(EventBuf::one(swipe(210, 4))),
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(swipe(600, 4))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 0), &cfg, &mut out);
        assert_eq!(arb.cooldown, Some((3, Micros::from_ms(360))));
        arb.update(&touch(120, 3), &cfg, &mut out);
        arb.update(&touch(150, 0), &cfg, &mut out);
        assert_eq!(arb.cooldown, Some((4, Micros::from_ms(500))));
        arb.update(&touch(210, 4), &cfg, &mut out);
        arb.update(&touch(260, 0), &cfg, &mut out);
        arb.update(&touch(600, 4), &cfg, &mut out);
        assert_eq!(
            out,
            vec![tap(10, 3), tap(150, 4), swipe(600, 4)],
            "swipes of the cooling count are dropped, taps are not; later swipes fire"
        );
    }

    fn thumb_pinch(t_ms: u64) -> GestureEvent {
        GestureEvent {
            t: Micros::from_ms(t_ms),
            phase: Phase::Discrete,
            kind: GestureKind::ThumbPinch { inward: true },
        }
    }

    #[test]
    fn thumb_pinch_cooldown_counts_fingers_not_the_thumb() {
        // The tracker can show four contacts on the pinch's frame, before the thumb is latched
        // (a thumb landing with the hand). The cooldown must still be keyed on the three fingers
        // that swipes are counted in: a three-finger swipe right after it is debounced, a
        // four-finger swipe is not.
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (p, hp) = Fake::boxed(RecognizerId::ThumbPinch, 70, any_count);
        let (s, hs) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(p, hp.clone()), (s, hs.clone())]);
        script(&hp, vec![Proposal::Begin(EventBuf::one(thumb_pinch(10)))]);
        script(
            &hs,
            vec![
                Proposal::Idle,
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(swipe(50, 3))),
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(swipe(80, 4))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 4), &cfg, &mut out);
        assert_eq!(arb.cooldown, Some((3, Micros::from_ms(360))));
        arb.update(&touch(30, 0), &cfg, &mut out);
        arb.update(&touch(50, 3), &cfg, &mut out);
        arb.update(&touch(60, 0), &cfg, &mut out);
        arb.update(&touch(80, 4), &cfg, &mut out);
        assert_eq!(
            out,
            vec![thumb_pinch(10), swipe(80, 4)],
            "the three-finger swipe is debounced, the four-finger swipe is not"
        );
    }

    #[test]
    fn thumb_pinch_is_not_debounced_by_a_swipe_cooldown() {
        // Only swipes are dropped during the cooldown (GESTURE_ENGINE.md §5). The cooldown here is
        // started by a three-finger swipe, so its key is the same count the pinch carries. A pinch
        // is not a swipe, so it still fires during the window, as taps and rotates do.
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (p, hp) = Fake::boxed(RecognizerId::ThumbPinch, 70, any_count);
        let (s, hs) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(p, hp.clone()), (s, hs.clone())]);
        script(&hs, vec![Proposal::Begin(EventBuf::one(swipe(10, 3)))]);
        script(
            &hp,
            vec![
                Proposal::Idle,
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(thumb_pinch(60))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 3), &cfg, &mut out);
        arb.update(&touch(30, 0), &cfg, &mut out);
        arb.update(&touch(60, 3), &cfg, &mut out);
        assert_eq!(out, vec![swipe(10, 3), thumb_pinch(60)]);
    }

    #[test]
    fn one_touch_session_fires_at_most_one_discrete_gesture() {
        // Review ENG-01: same physical touch, past the cooldown and with zero cooldown.
        for cooldown in [Micros::from_ms(350), Micros::ZERO] {
            let mut cfg = cfg();
            cfg.cooldown = cooldown;
            let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
            let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
            script(
                &ha,
                vec![
                    Proposal::Begin(EventBuf::one(discrete(10))),
                    Proposal::Begin(EventBuf::one(discrete(500))),
                    Proposal::Begin(EventBuf::one(tap(600, 4))),
                    Proposal::Begin(EventBuf::one(discrete(700))),
                ],
            );
            let mut out = Vec::new();
            arb.update(&touch(10, 4), &cfg, &mut out);
            arb.update(&touch(500, 4), &cfg, &mut out);
            arb.update(&touch(600, 0), &cfg, &mut out);
            assert_eq!(out, vec![discrete(10)], "nothing more from the same touch");
            arb.update(&touch(700, 4), &cfg, &mut out);
            assert_eq!(out, vec![discrete(10), discrete(700)], "a new touch fires");
        }
    }

    #[test]
    fn discrete_begin_is_allowed_again_after_cooldown_expires() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(discrete(10))),
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(discrete(360))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 4), &cfg, &mut out);
        arb.update(&touch(200, 0), &cfg, &mut out);
        arb.update(&touch(360, 4), &cfg, &mut out);
        assert_eq!(out, vec![discrete(10), discrete(360)]);
    }

    #[test]
    fn continuous_begin_is_not_affected_by_cooldown() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (b, hb) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone()), (b, hb.clone())]);
        script(&ha, vec![Proposal::Begin(EventBuf::one(discrete(10)))]);
        script(
            &hb,
            vec![
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(ev(20, Phase::Begin))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 4), &cfg, &mut out);
        arb.update(&touch(20, 4), &cfg, &mut out);
        assert_eq!(out, vec![discrete(10), ev(20, Phase::Begin)]);
        assert_eq!(arb.owner, Some(1));
    }

    #[test]
    fn suppressed_discrete_does_not_block_a_lower_priority_continuous_begin() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (hi, hhi) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (lo, hlo) = Fake::boxed(RecognizerId::Scroll, 50, any_count);
        let (mut arb, _) = arbiter(vec![(hi, hhi.clone()), (lo, hlo.clone())]);
        // Frame 1 starts the cooldown with a discrete swipe.
        script(
            &hhi,
            vec![
                Proposal::Begin(EventBuf::one(discrete(10))),
                Proposal::Begin(EventBuf::one(discrete(50))),
            ],
        );
        script(
            &hlo,
            vec![
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(ev(50, Phase::Begin))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 4), &cfg, &mut out);
        arb.update(&touch(50, 4), &cfg, &mut out);
        assert_eq!(out, vec![discrete(10), ev(50, Phase::Begin)]);
        assert_eq!(arb.owner, Some(1));
    }

    #[test]
    fn zero_cooldown_does_not_suppress_or_schedule() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::ZERO;
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(discrete(10))),
                Proposal::Idle,
                Proposal::Begin(EventBuf::one(discrete(10))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 4), &cfg, &mut out);
        arb.update(&touch(10, 0), &cfg, &mut out);
        arb.update(&touch(10, 4), &cfg, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(arb.cooldown, None);
        assert_eq!(arb.next_deadline(), None);
    }

    #[test]
    fn tick_is_forwarded_only_to_recognizers_whose_deadline_passed() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (b, hb) = Fake::boxed(RecognizerId::Pointer, 10, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone()), (b, hb.clone())]);
        set_deadline(&ha, Some(Micros::from_ms(100)));
        set_deadline(&hb, Some(Micros::from_ms(300)));
        let mut out = Vec::new();
        arb.tick(Micros::from_ms(99), &cfg, &mut out);
        assert!(!calls(&ha).contains(&"tick"), "not yet due");
        arb.tick(Micros::from_ms(100), &cfg, &mut out);
        assert!(calls(&ha).contains(&"tick"), "due exactly at the deadline");
        assert!(!calls(&hb).contains(&"tick"));
    }

    #[test]
    fn tick_begin_from_non_owner_is_arbitrated() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        set_deadline(&ha, Some(Micros::from_ms(100)));
        script(
            &ha,
            vec![Proposal::Begin(EventBuf::one(ev(100, Phase::Begin)))],
        );
        let mut out = Vec::new();
        arb.tick(Micros::from_ms(100), &cfg, &mut out);
        assert_eq!(out, vec![ev(100, Phase::Begin)]);
        assert_eq!(arb.owner, Some(0));
    }

    #[test]
    fn tick_discrete_begin_starts_cooldown_for_last_seen_count() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        // A touch frame sets the count, then the tap timeout fires.
        // The tick's discrete carries no finger count of its own (a pinch-like kind).
        let thumb = GestureEvent {
            t: Micros::from_ms(100),
            phase: Phase::Discrete,
            kind: GestureKind::Rotate {
                dir: crate::event::RotateDir::Clockwise,
            },
        };
        script(
            &ha,
            vec![Proposal::Idle, Proposal::Begin(EventBuf::one(thumb))],
        );
        let mut out = Vec::new();
        arb.update(&touch(90, 2), &cfg, &mut out);
        set_deadline(&ha, Some(Micros::from_ms(100)));
        arb.tick(Micros::from_ms(100), &cfg, &mut out);
        assert_eq!(out, vec![thumb]);
        assert_eq!(arb.cooldown, Some((2, Micros::from_ms(450))));
    }

    #[test]
    fn owner_tick_only_fires_when_its_deadline_passed() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::ThreeFingerDrag, 75, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(ev(1, Phase::Begin))),
                Proposal::End(EventBuf::one(ev(50, Phase::End))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 3), &cfg, &mut out);
        set_deadline(&ha, Some(Micros::from_ms(50)));
        arb.tick(Micros::from_ms(49), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin)]);
        assert_eq!(arb.owner, Some(0));
        arb.tick(Micros::from_ms(50), &cfg, &mut out);
        assert_eq!(out, vec![ev(1, Phase::Begin), ev(50, Phase::End)]);
        assert_eq!(arb.owner, None);
    }

    #[test]
    fn cooldown_expires_on_tick_and_clears_deadline() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(&ha, vec![Proposal::Begin(EventBuf::one(discrete(0)))]);
        let mut out = Vec::new();
        arb.update(&touch(0, 3), &cfg, &mut out);
        assert_eq!(arb.next_deadline(), Some(Micros::from_ms(350)));
        arb.tick(Micros::from_ms(349), &cfg, &mut out);
        assert!(arb.cooldown.is_some());
        arb.tick(Micros::from_ms(350), &cfg, &mut out);
        assert_eq!(arb.cooldown, None);
        assert_eq!(arb.next_deadline(), None);
    }

    #[test]
    fn next_deadline_is_earliest_of_recognizers_and_cooldown() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (b, hb) = Fake::boxed(RecognizerId::Pointer, 10, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone()), (b, hb.clone())]);
        set_deadline(&ha, Some(Micros::from_ms(200)));
        set_deadline(&hb, Some(Micros::from_ms(120)));
        assert_eq!(arb.next_deadline(), Some(Micros::from_ms(120)));
        script(&ha, vec![Proposal::Begin(EventBuf::one(discrete(0)))]);
        let mut out = Vec::new();
        arb.update(&touch(0, 3), &cfg, &mut out);
        assert_eq!(arb.next_deadline(), Some(Micros::from_ms(120)));
        set_deadline(&hb, None);
        assert_eq!(arb.next_deadline(), Some(Micros::from_ms(200)));
    }

    #[test]
    fn cancel_owner_cancels_owner_resets_all_and_clears_cooldown() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::ThreeFingerDrag, 75, any_count);
        let (b, hb) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone()), (b, hb.clone())]);
        script(
            &ha,
            vec![Proposal::Begin(EventBuf::one(ev(1, Phase::Begin)))],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 3), &cfg, &mut out);
        arb.cooldown = Some((3, Micros::from_ms(400)));
        out.clear();
        arb.cancel_owner(Micros::from_ms(5), &mut out);
        assert_eq!(out, vec![ev(0, Phase::Cancel)]);
        assert_eq!(arb.owner, None);
        assert_eq!(arb.cooldown, None);
        assert!(calls(&ha).contains(&"cancel"));
        assert!(calls(&hb).contains(&"reset"));
    }

    #[test]
    fn cancel_owner_without_owner_emits_nothing() {
        let (a, ha) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        let mut out = Vec::new();
        arb.cancel_owner(Micros::ZERO, &mut out);
        assert!(out.is_empty());
        assert!(calls(&ha).contains(&"reset"));
    }

    #[test]
    fn engine_reset_during_owned_touch_releases_and_next_touch_arbitrates_again() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::ThreeFingerDrag, 75, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(ev(1, Phase::Begin))),
                Proposal::Begin(EventBuf::one(ev(9, Phase::Begin))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 3), &cfg, &mut out);
        arb.cancel_owner(Micros::from_ms(2), &mut out);
        arb.update(&touch(9, 3), &cfg, &mut out);
        assert_eq!(
            out,
            vec![
                ev(1, Phase::Begin),
                ev(0, Phase::Cancel),
                ev(9, Phase::Begin)
            ]
        );
    }

    #[test]
    fn equal_begin_priority_across_three_recognizers_picks_lowest_id() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Rotate, 45, any_count);
        let (b, hb) = Fake::boxed(RecognizerId::Scroll, 45, any_count);
        let (c, hc) = Fake::boxed(RecognizerId::Pinch, 45, any_count);
        let (mut arb, _) = arbiter(vec![(c, hc.clone()), (b, hb.clone()), (a, ha.clone())]);
        script(
            &ha,
            vec![Proposal::Begin(EventBuf::one(ev(1, Phase::Begin)))],
        );
        script(
            &hb,
            vec![Proposal::Begin(EventBuf::one(ev(2, Phase::Begin)))],
        );
        script(
            &hc,
            vec![Proposal::Begin(EventBuf::one(ev(3, Phase::Begin)))],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 2), &cfg, &mut out);
        assert_eq!(
            out,
            vec![ev(3, Phase::Begin)],
            "Pinch precedes Scroll and Rotate in RecognizerId order"
        );
    }

    #[test]
    fn update_with_no_begin_leaves_state_untouched() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        let mut out = Vec::new();
        for i in 0..5 {
            arb.update(&touch(i, 1), &cfg, &mut out);
        }
        assert!(out.is_empty());
        assert_eq!(arb.owner, None);
        assert_eq!(arb.cooldown, None);
        assert_eq!(calls(&ha), vec!["update"; 5]);
    }

    #[test]
    fn tick_discrete_begin_is_suppressed_during_cooldown_of_same_count() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Tap, 40, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![
                Proposal::Begin(EventBuf::one(swipe(10, 2))),
                Proposal::Begin(EventBuf::one(swipe(100, 2))),
            ],
        );
        let mut out = Vec::new();
        arb.update(&touch(10, 2), &cfg, &mut out);
        set_deadline(&ha, Some(Micros::from_ms(100)));
        arb.tick(Micros::from_ms(100), &cfg, &mut out);
        assert_eq!(
            out,
            vec![swipe(10, 2)],
            "the tick's discrete begin is dropped"
        );
        assert_eq!(arb.owner, None);
        let c = calls(&ha);
        assert_eq!(
            &c[c.len() - 2..],
            &["tick", "reset"],
            "suppressed begin is reset"
        );
    }

    #[test]
    fn cooldown_end_saturates_instead_of_overflowing() {
        let mut cfg = cfg();
        cfg.cooldown = Micros::from_ms(350);
        let (a, ha) = Fake::boxed(RecognizerId::Swipe, 60, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(&ha, vec![Proposal::Begin(EventBuf::one(discrete(0)))]);
        let s = TouchState {
            t: Micros(u64::MAX - 1),
            count: 4,
            ..TouchState::default()
        };
        let mut out = Vec::new();
        arb.update(&s, &cfg, &mut out);
        assert_eq!(arb.cooldown, Some((4, Micros(u64::MAX))));
    }

    #[test]
    fn rebuild_cancels_owner_and_installs_recognizers_for_new_config() {
        let cfg = cfg();
        let (a, ha) = Fake::boxed(RecognizerId::ThreeFingerDrag, 75, any_count);
        let (mut arb, _) = arbiter(vec![(a, ha.clone())]);
        script(
            &ha,
            vec![Proposal::Begin(EventBuf::one(ev(1, Phase::Begin)))],
        );
        let mut out = Vec::new();
        arb.update(&touch(1, 3), &cfg, &mut out);
        arb.cooldown = Some((3, Micros::from_ms(400)));
        out.clear();
        arb.rebuild(&cfg, Micros::from_ms(5), &mut out);
        assert_eq!(out, vec![ev(0, Phase::Cancel)]);
        assert_eq!(arb.owner, None);
        assert_eq!(arb.cooldown, None);
        assert_eq!(arb.recognizer_count(), recognizers::build(&cfg).len());
    }
}
