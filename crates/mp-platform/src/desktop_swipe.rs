//! The desktops move with the fingers: what `windows/desktop_swipe.rs` does step by step. Portable, so
//! it is tested everywhere.
//!
//! Windows has this animation for its own four-finger swipe. The settings that would leave the swipe
//! to it cannot tell a swipe from a three-finger drag with a resting thumb, or from a pinch with the
//! thumb, and know no app rules. So MacPadify decides what the fingers do, as for every other
//! gesture, and passes the movement on as the touch-screen swipe Windows also knows.
//!
//! - One swipe changes the desktop once or not at all. MacPadify decides that when the fingers lift,
//!   and moves the touches on, or back, far enough that Windows sees it the same way.
//! - Windows then says which desktop is in front. If it is still the old one, the shortcut does it.
//! - Where Windows cannot follow the fingers, the shortcut does it as soon as they have gone far
//!   enough.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use mp_core::DesktopSwipe;

use crate::Result;

/// The part of the screen's width the desktops move for one millimetre of the fingers: as with
/// Windows' own swipe (measured on Windows 11 25H2).
const WIDTH_PER_MM: f32 = 0.0185;
/// The farthest the touches follow. The rest of the way is the animation of Windows.
const FARTHEST: f32 = 0.45;
/// The last push that makes it a swipe to Windows, at whatever speed the fingers went.
const PUSH: f32 = 0.15;
/// How often Windows hears of the touches.
const FRAME: Duration = Duration::from_millis(8);
/// Frames of the last push.
const PUSH_FRAMES: u8 = 4;
/// Frames of the way back, and of the rest after it. Windows goes by the speed of the last tenth of a
/// second or so: lifted earlier, it still switches after a swipe that was fast until then (measured).
const BACK_FRAMES: u8 = 6;
const REST_FRAMES: u8 = 18;
/// How long Windows has to say that the desktop changed. It takes about 20 ms.
const SETTLE: Duration = Duration::from_millis(400);
/// The same after a swipe that went back, where it is not expected.
const SETTLE_BACK: Duration = Duration::from_millis(150);

/// The desktop in front (from 0), and how many there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desktops {
    /// The one in front.
    pub current: usize,
    /// All of them.
    pub count: usize,
}

/// What a swipe acts on.
pub trait Stage {
    /// Puts the touches down for a swipe to the next or the previous desktop. An error: Windows
    /// cannot follow the fingers now.
    fn begin(&mut self, next: bool) -> Result<()>;
    /// Moves them to `shift` widths of the screen from where they went down.
    fn place(&mut self, shift: f32) -> Result<()>;
    /// Lifts them where they are.
    fn lift(&mut self);
    /// Which desktop is in front. `None`: Windows does not say, or there is only one.
    fn desktops(&self) -> Option<Desktops>;
    /// The shortcut to the next or the previous desktop.
    fn shortcut(&mut self, next: bool);
    /// Lets `time` pass.
    fn wait(&mut self, time: Duration);
}

/// Does the swipes that arrive on `steps`, until the sender is gone.
pub fn run(stage: &mut impl Stage, steps: &Receiver<DesktopSwipe>) {
    let mut next = None;
    loop {
        let step = match next.take() {
            Some(step) => step,
            None => match steps.recv() {
                Ok(step) => step,
                Err(_) => return,
            },
        };
        if let DesktopSwipe::Begin {
            next: forward,
            mm,
            commit_mm,
        } = step
        {
            next = one_swipe(stage, steps, forward, mm, commit_mm);
        }
    }
}

/// One swipe, up to its end. Returns a step of the next one that arrived meanwhile.
fn one_swipe(
    stage: &mut impl Stage,
    steps: &Receiver<DesktopSwipe>,
    forward: bool,
    start: f32,
    commit_mm: f32,
) -> Option<DesktopSwipe> {
    let before = stage.desktops();
    let mut follows = match stage.begin(forward) {
        Ok(()) => true,
        Err(e) => {
            log::info!("the desktops do not follow the fingers: {e}");
            false
        }
    };
    // Whether Windows has seen any of it, and so may have changed the desktop already.
    let seen = follows;
    let (mut mm, mut shift, mut done) = (start, 0.0f32, false);
    let (commit, after) = loop {
        if !follows && !seen && !done && mm >= commit_mm {
            stage.shortcut(forward);
            done = true;
        }
        let step = if follows {
            // Touches of which nothing is heard for a while count as lifted.
            steps.recv_timeout(FRAME)
        } else {
            steps.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        // What has piled up meanwhile is one step.
        let mut step = step;
        while let Ok(DesktopSwipe::Move { mm: now }) = step {
            mm = now;
            step = match steps.try_recv() {
                Ok(step) => Ok(step),
                Err(_) => Err(RecvTimeoutError::Timeout),
            };
        }
        match step {
            Ok(DesktopSwipe::End { commit }) => break (commit, None),
            Ok(begin) => break (false, Some(begin)),
            Err(RecvTimeoutError::Disconnected) => break (false, None),
            Err(RecvTimeoutError::Timeout) => {}
        }
        if follows {
            shift = ((mm - start) * WIDTH_PER_MM).clamp(0.0, FARTHEST);
            if let Err(e) = stage.place(shift) {
                log::warn!("the desktops stopped following the fingers: {e}");
                stage.lift();
                follows = false;
            }
        }
    };
    log::debug!(
        "desktops {before:?}, next {forward}: {mm:.1} mm, moved {shift:.2}, commit {commit}"
    );
    if follows {
        finish(stage, shift, commit);
    }
    if done || after.is_some() {
        return after;
    }
    if !commit {
        if seen && before.is_some() {
            let (changed, after) = wait_for_change(stage, steps, before, SETTLE_BACK);
            if changed {
                log::info!("Windows changed the desktop though the fingers went back; the shortcut returns");
                stage.shortcut(!forward);
            }
            return after;
        }
        return None;
    }
    if !seen {
        stage.shortcut(forward);
        return None;
    }
    let (changed, after) = wait_for_change(stage, steps, before, SETTLE);
    if !changed && has_neighbour(before, forward) {
        log::info!("Windows did not change the desktop; the shortcut does");
        stage.shortcut(forward);
    }
    after
}

/// The last frames, after which Windows goes to the other desktop or stays.
fn finish(stage: &mut impl Stage, shift: f32, commit: bool) {
    let (end, moving, rest) = if commit {
        (shift + PUSH, PUSH_FRAMES, 0)
    } else {
        (0.0, BACK_FRAMES, REST_FRAMES)
    };
    for i in 1..=moving + rest {
        let part = f32::from(i.min(moving)) / f32::from(moving);
        if stage.place(shift + (end - shift) * part).is_err() {
            break;
        }
        stage.wait(FRAME);
    }
    stage.lift();
}

/// Waits until another desktop than `before` is in front, or a new swipe begins, whose first step is
/// returned.
fn wait_for_change(
    stage: &mut impl Stage,
    steps: &Receiver<DesktopSwipe>,
    before: Option<Desktops>,
    settle: Duration,
) -> (bool, Option<DesktopSwipe>) {
    let until = Instant::now() + settle;
    let mut after = None;
    loop {
        let now = stage.desktops();
        if now.map(|d| d.current) != before.map(|d| d.current) {
            return (true, after);
        }
        if after.is_some() || Instant::now() >= until {
            return (false, after);
        }
        stage.wait(FRAME);
        after = steps.try_recv().ok();
        if after.is_some() {
            // A last chance: this takes Windows about 20 ms.
            stage.wait(FRAME * 4);
        }
    }
}

/// Whether there is a desktop to go to. Not when Windows does not say: a shortcut could then be a
/// second change.
fn has_neighbour(desktops: Option<Desktops>, forward: bool) -> bool {
    desktops.is_some_and(|d| {
        if forward {
            d.current + 1 < d.count
        } else {
            d.current > 0
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::Error;

    #[derive(Debug, Clone, PartialEq)]
    enum Did {
        Begin(bool),
        Lift(f32),
        Shortcut(bool),
    }

    /// Windows as measured: a swipe that ends fast or past 0.3 of the width changes the desktop.
    struct Windows {
        did: Vec<Did>,
        places: Vec<f32>,
        at: Desktops,
        next: bool,
        says: bool,
        follows: bool,
        /// Fails at this many places.
        breaks_at: Option<usize>,
        /// Takes the swipe for something else.
        ignores: bool,
        /// Changes the desktop whatever the touches did.
        insists: bool,
    }

    impl Windows {
        fn new(current: usize, count: usize) -> Windows {
            Windows {
                did: Vec::new(),
                places: Vec::new(),
                at: Desktops { current, count },
                next: true,
                says: true,
                follows: true,
                breaks_at: None,
                ignores: false,
                insists: false,
            }
        }

        fn go(&mut self, next: bool) {
            if has_neighbour(Some(self.at), next) {
                self.at.current = if next {
                    self.at.current + 1
                } else {
                    self.at.current - 1
                };
            }
        }
    }

    impl Stage for Windows {
        fn begin(&mut self, next: bool) -> Result<()> {
            self.next = next;
            if !self.follows {
                return Err(Error::Unsupported("touch"));
            }
            self.places = vec![0.0];
            self.did.push(Did::Begin(next));
            Ok(())
        }
        fn place(&mut self, shift: f32) -> Result<()> {
            assert!((0.0..=0.6).contains(&shift), "on the screen: {shift}");
            if self.breaks_at == Some(self.places.len()) {
                return Err(Error::Unsupported("touch"));
            }
            self.places.push(shift);
            Ok(())
        }
        fn lift(&mut self) {
            let end = *self.places.last().unwrap();
            self.did.push(Did::Lift(end));
            // The fastest way on in the last tenth of a second.
            let last = &self.places[self.places.len().saturating_sub(13)..];
            let fast = last.windows(4).any(|w| w[3] - w[0] > 0.05);
            if self.insists || (!self.ignores && (fast || end >= 0.3)) {
                self.go(self.next);
            }
        }
        fn desktops(&self) -> Option<Desktops> {
            self.says.then_some(self.at)
        }
        fn shortcut(&mut self, next: bool) {
            self.did.push(Did::Shortcut(next));
            self.go(next);
        }
        fn wait(&mut self, _: Duration) {}
    }

    fn begin(next: bool) -> DesktopSwipe {
        DesktopSwipe::Begin {
            next,
            mm: 5.0,
            commit_mm: 12.0,
        }
    }

    fn swipe(w: &mut Windows, next: bool, path: &[f32], commit: bool) {
        play(w, &steps(next, path, commit));
    }

    fn steps(next: bool, path: &[f32], commit: bool) -> Vec<DesktopSwipe> {
        let mut all = vec![begin(next)];
        all.extend(path.iter().map(|mm| DesktopSwipe::Move { mm: *mm }));
        all.push(DesktopSwipe::End { commit });
        all
    }

    fn play(w: &mut Windows, steps: &[DesktopSwipe]) {
        let (send, steps_in) = channel();
        for s in steps {
            send.send(*s).unwrap();
        }
        drop(send);
        run(w, &steps_in);
    }

    #[test]
    fn a_swipe_changes_the_desktop_once_however_far_or_fast() {
        for path in [&[][..], &[7.0], &[8.0, 12.0], &[10.0, 30.0], &[40.0, 90.0]] {
            for next in [true, false] {
                let mut w = Windows::new(1, 3);
                swipe(&mut w, next, path, true);
                assert_eq!(w.at.current, if next { 2 } else { 0 }, "{path:?}");
                assert!(!w.did.iter().any(|d| matches!(d, Did::Shortcut(_))));
            }
        }
    }

    #[test]
    fn a_swipe_that_goes_back_changes_nothing() {
        for path in [&[][..], &[30.0], &[30.0, 6.0], &[60.0, 2.0], &[-20.0]] {
            let mut w = Windows::new(0, 3);
            swipe(&mut w, true, path, false);
            assert_eq!(w.at.current, 0, "{path:?}");
            assert_eq!(w.did, [Did::Begin(true), Did::Lift(0.0)]);
        }
    }

    /// Windows does not always see it the same way. Then the shortcut goes back, once.
    #[test]
    fn a_change_nobody_wanted_is_undone() {
        for next in [true, false] {
            let mut w = Windows::new(1, 3);
            w.insists = true;
            swipe(&mut w, next, &[30.0, 6.0], false);
            assert_eq!(w.at.current, 1);
            let undo = Did::Shortcut(!next);
            assert_eq!(w.did, [Did::Begin(next), Did::Lift(0.0), undo]);
        }
    }

    #[test]
    fn the_desktops_follow_the_fingers_both_ways() {
        let (send, steps_in) = channel();
        let player = std::thread::spawn(move || {
            send.send(begin(true)).unwrap();
            for mm in [10.0, 20.0, 15.0] {
                send.send(DesktopSwipe::Move { mm }).unwrap();
                std::thread::sleep(Duration::from_millis(60));
            }
            send.send(DesktopSwipe::End { commit: false }).unwrap();
        });
        let mut w = Windows::new(0, 2);
        run(&mut w, &steps_in);
        player.join().unwrap();
        let mut stops = w.places.clone();
        stops.dedup();
        let want = [0.0, 5.0, 15.0, 10.0].map(|mm: f32| mm * WIDTH_PER_MM);
        for (got, want) in stops.iter().zip(want) {
            assert!((got - want).abs() < 1e-4, "{stops:?}");
        }
        assert!(w.places.len() > 10, "fingers at rest are still reported");
    }

    #[test]
    fn where_windows_cannot_follow_the_shortcut_goes_as_soon_as_it_is_far_enough() {
        let mut w = Windows::new(0, 3);
        w.follows = false;
        swipe(&mut w, true, &[8.0, 13.0, 40.0], true);
        assert_eq!(w.did, [Did::Shortcut(true)]);
        let mut w = Windows::new(2, 3);
        w.follows = false;
        swipe(&mut w, false, &[8.0], true);
        assert_eq!(w.did, [Did::Shortcut(false)], "a short flick counts too");
        let mut w = Windows::new(0, 3);
        w.follows = false;
        swipe(&mut w, true, &[8.0], false);
        assert_eq!(w.did, []);
    }

    /// The fingers go on, back or lift after the shortcut has done it.
    #[test]
    fn a_shortcut_that_went_at_the_distance_is_not_sent_again() {
        for commit in [true, false] {
            let (send, steps_in) = channel();
            let player = std::thread::spawn(move || {
                for step in steps(true, &[8.0, 13.0, 40.0, 3.0, 20.0], commit) {
                    send.send(step).unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            let mut w = Windows::new(0, 3);
            w.follows = false;
            run(&mut w, &steps_in);
            player.join().unwrap();
            assert_eq!(w.did, [Did::Shortcut(true)], "commit {commit}");
        }
    }

    #[test]
    fn a_swipe_windows_ignored_or_lost_is_made_up_for_once() {
        let mut w = Windows::new(0, 3);
        w.ignores = true;
        swipe(&mut w, true, &[20.0], true);
        assert_eq!(w.at.current, 1);
        assert_eq!(w.did.last(), Some(&Did::Shortcut(true)));
        for breaks_at in 1..8 {
            let mut w = Windows::new(0, 3);
            w.breaks_at = Some(breaks_at);
            swipe(&mut w, true, &[20.0], true);
            assert_eq!(w.at.current, 1, "{breaks_at}: {:?}", w.did);
        }
    }

    #[test]
    fn at_the_last_desktop_or_when_windows_does_not_say_there_is_no_second_try() {
        let mut w = Windows::new(2, 3);
        swipe(&mut w, true, &[20.0], true);
        assert_eq!((w.at.current, w.did.len()), (2, 2), "{:?}", w.did);
        let mut w = Windows::new(0, 3);
        w.says = false;
        swipe(&mut w, true, &[20.0], true);
        assert_eq!((w.at.current, w.did.len()), (1, 2), "{:?}", w.did);
    }

    #[test]
    fn swipes_in_a_row_each_count() {
        let mut all = steps(true, &[14.0], true);
        all.extend(steps(true, &[9.0, 20.0], true));
        all.extend(steps(false, &[], true));
        all.extend(steps(true, &[25.0], false));
        let mut w = Windows::new(0, 4);
        play(&mut w, &all);
        assert_eq!(w.at.current, 1, "{:?}", w.did);
    }

    /// A pause, or the end of MacPadify, in the middle of a swipe.
    #[test]
    fn a_swipe_cut_short_stays_on_the_desktop() {
        for more in [&[][..], &[DesktopSwipe::Move { mm: 30.0 }]] {
            let mut all = vec![begin(true)];
            all.extend(more);
            let mut w = Windows::new(0, 3);
            play(&mut w, &all);
            assert_eq!((w.at.current, w.did.last()), (0, Some(&Did::Lift(0.0))));
            all.extend(steps(true, &[20.0], true));
            let mut w = Windows::new(0, 3);
            play(&mut w, &all);
            assert_eq!(w.at.current, 1, "the next one still works: {:?}", w.did);
        }
    }

    #[test]
    fn a_stray_step_does_nothing() {
        let mut w = Windows::new(0, 3);
        play(
            &mut w,
            &[
                DesktopSwipe::Move { mm: 30.0 },
                DesktopSwipe::End { commit: true },
            ],
        );
        assert_eq!(w.did, []);
    }
}
