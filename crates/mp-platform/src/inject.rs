//! `OutputCommand` → raw input events, and which buttons and keys MacPadify holds. Portable: the
//! Windows sink (`windows/sendinput.rs`) only turns [`RawEvent`]s into `SendInput` calls, so the
//! rules that keep a button or key from getting stuck are tested on every platform.
//!
//! - One [`RawInject::inject`] call per command batch, split only around a `Launch` or a
//!   `ReleaseAll`. The buffers are reused, so a batch does not allocate.
//! - A press counts as held as soon as it is queued (releasing a button that is not down is
//!   harmless), but a release counts only once it was inserted. A release that failed stays held
//!   and is sent again at the start of the next batch.
//! - `ReleaseAll` is an obligation: it is attempted even when the events before it fail. When it
//!   fails itself, every held button and key becomes a failed release, so the next batch starts
//!   with all of them.
//! - A held button has one owner. While a logical or a physical button is held, another press of
//!   it (a click from a second touchpad during a drag) is absorbed together with its release, so
//!   it cannot let go of the drag. That holds when the user swaps the buttons during the drag:
//!   the press keeps the physical button it started with. Clicks of other buttons pass.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use mp_core::{Button, DesktopSwipe, KeyStroke, OutputCommand, VirtualKey};

use crate::{OutputSink, Result};

/// A physical mouse button, as Windows names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Physical {
    /// Left button.
    Left,
    /// Right button.
    Right,
    /// Middle button.
    Middle,
    /// First extra button.
    X1,
    /// Second extra button.
    X2,
}

/// Every physical button, in bit order.
pub const ALL_PHYSICAL: [Physical; 5] = [
    Physical::Left,
    Physical::Right,
    Physical::Middle,
    Physical::X1,
    Physical::X2,
];

impl Physical {
    /// The physical button for a logical one; `swapped` is the user's "switch primary and
    /// secondary buttons" setting.
    pub fn from_logical(button: Button, swapped: bool) -> Physical {
        match (button, swapped) {
            (Button::Primary, false) | (Button::Secondary, true) => Physical::Left,
            (Button::Secondary, false) | (Button::Primary, true) => Physical::Right,
            (Button::Middle, _) => Physical::Middle,
            (Button::X1, _) => Physical::X1,
            (Button::X2, _) => Physical::X2,
        }
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// One input event to insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawEvent {
    /// A mouse button goes down or up.
    Button(Physical, bool),
    /// Relative pointer motion.
    Move(i32, i32),
    /// Vertical wheel delta.
    Wheel(i32),
    /// Horizontal wheel delta.
    HWheel(i32),
    /// A key goes down or up.
    Key(KeyStroke),
}

/// Inserts events into the system.
pub trait RawInject: Send {
    /// Inserts `events` in one call. An error means some may be missing.
    fn inject(&mut self, events: &[RawEvent]) -> Result<()>;
    /// The user's "switch primary and secondary buttons" setting.
    fn buttons_swapped(&self) -> bool;
    /// Opens a program, document or link.
    fn launch(&mut self, path: &str, args: &[String]) -> Result<()>;
    /// Opens the definition of the word under the pointer. Must not wait for other programs.
    fn look_up(&mut self) -> Result<()>;
    /// Shows the windows of the app in front, or closes them. Must not wait for other programs.
    fn app_windows(&mut self) -> Result<()>;
    /// Does one step of a swipe to another desktop. Must not wait for other programs.
    fn desktop_swipe(&mut self, step: DesktopSwipe) -> Result<()>;
    /// Closes Task View if it is open or opening. Must not wait for other programs.
    fn close_task_view(&mut self) -> Result<()>;
}

/// The Ctrl key a zoom holds: the right one, which a hand on the touchpad rarely holds itself.
const ZOOM_CTRL: u16 = 0xA3;

/// The physical buttons held down, one bit per [`Physical`]. Outside the sink so a panic hook can
/// release them without a lock or an allocation.
#[derive(Debug, Default)]
pub struct HeldButtons {
    mask: AtomicU8,
    /// The process is dying: the sink presses nothing more.
    closed: AtomicBool,
}

impl HeldButtons {
    /// Nothing held.
    pub const fn new() -> Self {
        HeldButtons {
            mask: AtomicU8::new(0),
            closed: AtomicBool::new(false),
        }
    }

    fn holds(&self, b: Physical) -> bool {
        self.mask.load(Ordering::SeqCst) & b.bit() != 0
    }

    /// Last release of a dying process, from any thread. Stops the sink from pressing anything
    /// more, then releases with up to three attempts. A button is forgotten only once its release
    /// was inserted. Uses a fixed array: no allocation in a panic hook.
    pub fn emergency_release(&self, mut inject: impl FnMut(&[RawEvent]) -> Result<()>) {
        self.closed.store(true, Ordering::SeqCst);
        for _ in 0..3 {
            let held = self.mask.load(Ordering::SeqCst);
            if held == 0 {
                return;
            }
            let mut events = [RawEvent::Button(Physical::Left, false); ALL_PHYSICAL.len()];
            let mut n = 0;
            for b in ALL_PHYSICAL {
                if held & b.bit() != 0 {
                    events[n] = RawEvent::Button(b, false);
                    n += 1;
                }
            }
            if inject(&events[..n]).is_ok() {
                self.mask.fetch_and(!held, Ordering::SeqCst);
            }
        }
    }
}

/// Index of a logical button in the per-button tables.
fn logical_index(button: Button) -> usize {
    match button {
        Button::Primary => 0,
        Button::Secondary => 1,
        Button::Middle => 2,
        Button::X1 => 3,
        Button::X2 => 4,
    }
}

/// An [`OutputSink`] over a [`RawInject`].
pub struct Injector<R> {
    raw: R,
    held: &'static HeldButtons,
    /// Reused event buffer.
    buf: Vec<RawEvent>,
    /// Keys pressed by a `Keys` command and not yet released (normally empty between batches).
    held_keys: Vec<u16>,
    /// Button releases in `buf`, no longer held once the batch is inserted.
    batch_up: u8,
    /// Key releases in `buf`, no longer held once the batch is inserted.
    batch_key_up: Vec<u16>,
    /// Button releases that failed: sent again before the next batch.
    retry_up: u8,
    /// Key releases that failed: sent again before the next batch.
    retry_key_up: Vec<u16>,
    /// The physical button each logical button was pressed as. A release uses it, so a drag lets
    /// go of the button it pressed even when the user swaps the buttons in the middle of it.
    pressed_as: [Option<Physical>; 5],
    /// Presses of each logical button that were absorbed and whose release must be too.
    absorbed: [u8; 5],
    /// A swipe to another desktop has begun and not ended.
    swiping: bool,
}

impl<R: RawInject> Injector<R> {
    /// A sink holding nothing yet. `held` is where it records its buttons.
    pub fn new(raw: R, held: &'static HeldButtons) -> Self {
        Injector {
            raw,
            held,
            buf: Vec::with_capacity(32),
            held_keys: Vec::new(),
            batch_up: 0,
            batch_key_up: Vec::new(),
            retry_up: 0,
            retry_key_up: Vec::new(),
            pressed_as: [None; 5],
            absorbed: [0; 5],
            swiping: false,
        }
    }

    /// Queues the events for one command. What is not a plain input event is handled by `send`.
    fn queue(&mut self, cmd: &OutputCommand, swapped: &mut Option<bool>) {
        match cmd {
            OutputCommand::Button { button, down } => self.queue_logical(*button, *down, swapped),
            OutputCommand::Move { dx, dy } => {
                if *dx != 0 || *dy != 0 {
                    self.buf.push(RawEvent::Move(*dx, *dy));
                }
            }
            OutputCommand::Wheel {
                vertical,
                horizontal,
            } => {
                if *vertical != 0 {
                    self.buf.push(RawEvent::Wheel(*vertical));
                }
                if *horizontal != 0 {
                    self.buf.push(RawEvent::HWheel(*horizontal));
                }
            }
            OutputCommand::Zoom { delta } => {
                if *delta != 0 {
                    self.queue_key(ZOOM_CTRL, true);
                    self.buf.push(RawEvent::Wheel(*delta));
                    self.queue_key(ZOOM_CTRL, false);
                }
            }
            OutputCommand::Keys(strokes) => {
                for s in strokes {
                    self.queue_key(s.vk.0, s.down);
                }
            }
            OutputCommand::Launch(_)
            | OutputCommand::LookUp
            | OutputCommand::AppWindows
            | OutputCommand::DesktopSwipe(_)
            | OutputCommand::CloseTaskView
            | OutputCommand::ReleaseAll => {}
        }
    }

    fn queue_logical(&mut self, button: Button, down: bool, swapped: &mut Option<bool>) {
        let slot = logical_index(button);
        if down {
            // The logical button is down already: its slot remembers what the outer release must
            // let go of, whatever the buttons are swapped to by now.
            let free = self.pressed_as[slot].is_none().then(|| {
                let swap = *swapped.get_or_insert_with(|| self.raw.buttons_swapped());
                Physical::from_logical(button, swap)
            });
            // So is the physical one, and not on its way up in this very batch.
            let free = free.filter(|b| !self.held.holds(*b) || self.batch_up & b.bit() != 0);
            let Some(b) = free else {
                self.absorbed[slot] = self.absorbed[slot].saturating_add(1);
                return;
            };
            self.pressed_as[slot] = Some(b);
            self.queue_button(b, true);
        } else {
            if self.absorbed[slot] > 0 {
                self.absorbed[slot] -= 1;
                return;
            }
            let b = self.pressed_as[slot].take().unwrap_or_else(|| {
                let swap = *swapped.get_or_insert_with(|| self.raw.buttons_swapped());
                Physical::from_logical(button, swap)
            });
            self.queue_button(b, false);
        }
    }

    /// Queues a button event. A press counts as held at once; a release only once sent.
    fn queue_button(&mut self, b: Physical, down: bool) {
        self.buf.push(RawEvent::Button(b, down));
        if down {
            self.held.mask.fetch_or(b.bit(), Ordering::SeqCst);
            self.batch_up &= !b.bit();
        } else {
            self.batch_up |= b.bit();
        }
    }

    /// Queues a key event. A press counts as held at once; a release only once sent.
    fn queue_key(&mut self, vk: u16, down: bool) {
        self.buf.push(RawEvent::Key(KeyStroke {
            vk: VirtualKey(vk),
            down,
        }));
        if down {
            if !self.held_keys.contains(&vk) {
                self.held_keys.push(vk);
            }
            self.batch_key_up.retain(|k| *k != vk);
        } else if !self.batch_key_up.contains(&vk) {
            self.batch_key_up.push(vk);
        }
    }

    /// Queues a release of every held button, then every held key in reverse order of pressing
    /// (modifiers last). Anything still queued is dropped first: it is superseded.
    fn queue_release_all(&mut self) {
        self.buf.clear();
        self.pressed_as = [None; 5];
        self.absorbed = [0; 5];
        self.batch_up = 0;
        self.batch_key_up.clear();
        self.retry_up = 0;
        self.retry_key_up.clear();
        for b in ALL_PHYSICAL {
            if self.held.holds(b) {
                self.queue_button(b, false);
            }
        }
        for i in (0..self.held_keys.len()).rev() {
            self.queue_key(self.held_keys[i], false);
        }
    }

    /// Queues the releases that failed before, for buttons and keys still held.
    fn queue_owed(&mut self) {
        let buttons = std::mem::take(&mut self.retry_up);
        for b in ALL_PHYSICAL {
            if buttons & b.bit() != 0 && self.held.holds(b) {
                self.queue_button(b, false);
            }
        }
        for vk in std::mem::take(&mut self.retry_key_up) {
            if self.held_keys.contains(&vk) {
                self.queue_key(vk, false);
            }
        }
    }

    /// Inserts the queued events, then settles the held state: inserted releases are no longer
    /// held; failed ones stay held and are retried with the next batch.
    fn flush(&mut self) -> Result<()> {
        let result = if self.buf.is_empty() {
            Ok(())
        } else if self.held.closed.load(Ordering::SeqCst) {
            Err(crate::Error::Unsupported("input while shutting down"))
        } else {
            let sent = self.raw.inject(&self.buf);
            // An emergency release that ran during the call may have come before these presses.
            if self.held.closed.load(Ordering::SeqCst) {
                self.buf.retain(|e| matches!(e, RawEvent::Button(_, true)));
                for e in &mut self.buf {
                    if let RawEvent::Button(_, down) = e {
                        *down = false;
                    }
                }
                if !self.buf.is_empty() {
                    let _ = self.raw.inject(&self.buf);
                }
            }
            sent
        };
        self.buf.clear();
        let ups = std::mem::take(&mut self.batch_up);
        if result.is_ok() {
            self.held.mask.fetch_and(!ups, Ordering::SeqCst);
            let key_ups = &self.batch_key_up;
            self.held_keys.retain(|k| !key_ups.contains(k));
        } else {
            self.retry_up |= ups;
            for vk in &self.batch_key_up {
                if !self.retry_key_up.contains(vk) {
                    self.retry_key_up.push(*vk);
                }
            }
        }
        self.batch_key_up.clear();
        result
    }
}

impl<R: RawInject> OutputSink for Injector<R> {
    fn send(&mut self, cmds: &[OutputCommand]) -> Result<()> {
        let mut swapped = None;
        let mut first_error = None;
        let mut note = |r: Result<()>| {
            if let Err(e) = r {
                first_error.get_or_insert(e);
            }
        };
        self.queue_owed();
        for cmd in cmds {
            match cmd {
                OutputCommand::Launch(l) => {
                    note(
                        self.flush()
                            .and_then(|()| self.raw.launch(&l.path, &l.args)),
                    );
                }
                OutputCommand::LookUp => note(self.flush().and_then(|()| self.raw.look_up())),
                OutputCommand::AppWindows => {
                    note(self.flush().and_then(|()| self.raw.app_windows()));
                }
                OutputCommand::DesktopSwipe(step) => {
                    self.swiping = !matches!(step, DesktopSwipe::End { .. });
                    note(self.flush().and_then(|()| self.raw.desktop_swipe(*step)));
                }
                OutputCommand::CloseTaskView => {
                    note(self.flush().and_then(|()| self.raw.close_task_view()));
                }
                OutputCommand::ReleaseAll => {
                    // Attempted whatever happened to the events before it.
                    note(self.flush());
                    note(self.release_all());
                }
                other => self.queue(other, &mut swapped),
            }
        }
        note(self.flush());
        first_error.map_or(Ok(()), Err)
    }

    fn release_all(&mut self) -> Result<()> {
        self.queue_release_all();
        let released = self.flush();
        if std::mem::take(&mut self.swiping) {
            let stay = DesktopSwipe::End { commit: false };
            return released.and(self.raw.desktop_swipe(stay));
        }
        released
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Records inserted events; fails the next `fail` calls.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<FakeState>>);

    #[derive(Default)]
    struct FakeState {
        events: Vec<RawEvent>,
        fail: u32,
        swapped: bool,
        swipes: Vec<DesktopSwipe>,
    }

    impl Fake {
        fn take(&self) -> Vec<RawEvent> {
            std::mem::take(&mut self.0.lock().unwrap().events)
        }
        fn fail(&self, n: u32) {
            self.0.lock().unwrap().fail = n;
        }
        fn insert(&self, events: &[RawEvent]) -> Result<()> {
            let mut s = self.0.lock().unwrap();
            if s.fail > 0 {
                s.fail -= 1;
                return Err(crate::Error::Os {
                    api: "SendInput",
                    detail: "refused".into(),
                });
            }
            s.events.extend_from_slice(events);
            Ok(())
        }
    }

    impl RawInject for Fake {
        fn inject(&mut self, events: &[RawEvent]) -> Result<()> {
            self.insert(events)
        }
        fn buttons_swapped(&self) -> bool {
            self.0.lock().unwrap().swapped
        }
        fn desktop_swipe(&mut self, step: DesktopSwipe) -> Result<()> {
            self.0.lock().unwrap().swipes.push(step);
            Ok(())
        }
        fn close_task_view(&mut self) -> Result<()> {
            Ok(())
        }
        fn look_up(&mut self) -> Result<()> {
            Ok(())
        }
        fn app_windows(&mut self) -> Result<()> {
            Ok(())
        }

        fn launch(&mut self, _: &str, _: &[String]) -> Result<()> {
            Ok(())
        }
    }

    fn sink() -> (Injector<Fake>, Fake, &'static HeldButtons) {
        let fake = Fake::default();
        let held: &'static HeldButtons = Box::leak(Box::default());
        (Injector::new(fake.clone(), held), fake, held)
    }

    fn button(button: Button, down: bool) -> OutputCommand {
        OutputCommand::Button { button, down }
    }

    fn key(vk: u16, down: bool) -> OutputCommand {
        OutputCommand::Keys(vec![KeyStroke {
            vk: VirtualKey(vk),
            down,
        }])
    }

    fn up(b: Physical) -> RawEvent {
        RawEvent::Button(b, false)
    }

    fn down(b: Physical) -> RawEvent {
        RawEvent::Button(b, true)
    }

    fn key_up(vk: u16) -> RawEvent {
        RawEvent::Key(KeyStroke {
            vk: VirtualKey(vk),
            down: false,
        })
    }

    #[test]
    fn logical_buttons_follow_the_swap_setting() {
        use Physical as P;
        assert_eq!(P::from_logical(Button::Primary, false), P::Left);
        assert_eq!(P::from_logical(Button::Primary, true), P::Right);
        assert_eq!(P::from_logical(Button::Secondary, true), P::Left);
        assert_eq!(P::from_logical(Button::Middle, true), P::Middle);
        assert_eq!(P::from_logical(Button::X2, false), P::X2);
    }

    #[test]
    fn one_batch_is_one_insertion_and_empty_motion_is_dropped() {
        let (mut s, fake, _) = sink();
        s.send(&[
            OutputCommand::Move { dx: 0, dy: 0 },
            OutputCommand::Move { dx: 3, dy: -1 },
            OutputCommand::Wheel {
                vertical: -120,
                horizontal: 30,
            },
        ])
        .unwrap();
        assert_eq!(
            fake.take(),
            [
                RawEvent::Move(3, -1),
                RawEvent::Wheel(-120),
                RawEvent::HWheel(30)
            ]
        );
    }

    /// Ctrl never stays down: not when a zoom fails, and not in the next batch.
    #[test]
    fn a_zoom_is_the_wheel_with_ctrl_held() {
        let (mut s, fake, _) = sink();
        let ctrl = |down| {
            RawEvent::Key(KeyStroke {
                vk: VirtualKey(ZOOM_CTRL),
                down,
            })
        };
        s.send(&[
            OutputCommand::Zoom { delta: 0 },
            OutputCommand::Zoom { delta: 12 },
        ])
        .unwrap();
        assert_eq!(fake.take(), [ctrl(true), RawEvent::Wheel(12), ctrl(false)]);
        fake.fail(1);
        assert!(s.send(&[OutputCommand::Zoom { delta: -5 }]).is_err());
        s.send(&[]).unwrap();
        assert_eq!(fake.take(), [ctrl(false)]);
    }

    #[test]
    fn a_release_uses_the_physical_button_of_its_press() {
        let (mut s, fake, _) = sink();
        s.send(&[button(Button::Primary, true)]).unwrap();
        fake.0.lock().unwrap().swapped = true;
        s.send(&[button(Button::Primary, false)]).unwrap();
        assert_eq!(fake.take(), [down(Physical::Left), up(Physical::Left)]);
    }

    #[test]
    fn a_failed_release_stays_held_and_is_sent_again() {
        let (mut s, fake, held) = sink();
        s.send(&[button(Button::X2, true), key(0x7B, true)])
            .unwrap();
        fake.take();
        fake.fail(1);
        assert!(s
            .send(&[button(Button::X2, false), key(0x7B, false)])
            .is_err());
        assert!(held.holds(Physical::X2), "a failed release keeps it");
        s.send(&[]).unwrap();
        assert_eq!(fake.take(), [up(Physical::X2), key_up(0x7B)]);
        s.send(&[]).unwrap();
        assert!(fake.take().is_empty(), "nothing left to retry");
    }

    #[test]
    fn a_press_after_a_release_in_one_batch_stays_held() {
        let (mut s, fake, held) = sink();
        s.send(&[button(Button::Primary, true), key(0x7A, true)])
            .unwrap();
        s.send(&[
            button(Button::Primary, false),
            button(Button::Primary, true),
            key(0x7A, false),
            key(0x7A, true),
        ])
        .unwrap();
        fake.take();
        assert!(held.holds(Physical::Left));
        s.release_all().unwrap();
        assert_eq!(fake.take(), [up(Physical::Left), key_up(0x7A)]);
    }

    /// MP-07: a drag is held, a key-up is owed. The reset batch fails to send that key-up, and
    /// later empty retries go through: both releases arrive and nothing is pressed again.
    #[test]
    fn release_all_is_owed_until_it_goes_through() {
        for failures in [1, 2, 3] {
            let (mut s, fake, held) = sink();
            s.send(&[button(Button::Primary, true), key(0x11, true)])
                .unwrap();
            fake.fail(1);
            assert!(s.send(&[key(0x11, false)]).is_err());
            fake.take();

            fake.fail(failures);
            assert!(s.send(&[OutputCommand::ReleaseAll]).is_err());
            let mut tries = 0;
            while s.send(&[]).is_err() {
                tries += 1;
                assert!(tries < 5, "the retry ends");
            }
            let out = fake.take();
            assert!(out.contains(&up(Physical::Left)), "{failures}: {out:?}");
            assert!(out.contains(&key_up(0x11)), "{failures}: {out:?}");
            assert!(!out.contains(&down(Physical::Left)), "{failures}: {out:?}");
            assert_eq!(held.mask.load(Ordering::SeqCst), 0);
            assert!(s.held_keys.is_empty());
            s.send(&[]).unwrap();
            assert!(fake.take().is_empty(), "released once");
        }
    }

    /// The owed release comes before what the next gesture presses, and does not undo it.
    #[test]
    fn an_owed_release_precedes_the_next_press() {
        let (mut s, fake, held) = sink();
        s.send(&[button(Button::Primary, true)]).unwrap();
        fake.take();
        fake.fail(1);
        assert!(s.send(&[OutputCommand::ReleaseAll]).is_err());
        s.send(&[button(Button::Primary, true)]).unwrap();
        assert_eq!(fake.take(), [up(Physical::Left), down(Physical::Left)]);
        assert!(held.holds(Physical::Left));
    }

    /// MP-06: a failed emergency release forgets nothing, so the next attempt still can.
    #[test]
    fn a_failed_emergency_release_keeps_the_button_held() {
        let (mut s, fake, held) = sink();
        s.send(&[button(Button::Primary, true)]).unwrap();
        fake.take();
        fake.fail(3);
        held.emergency_release(|e| fake.insert(e));
        assert!(held.holds(Physical::Left));

        fake.fail(1);
        held.emergency_release(|e| fake.insert(e));
        assert_eq!(fake.take(), [up(Physical::Left)], "the retry released it");
        assert!(!held.holds(Physical::Left));
        assert!(
            s.send(&[button(Button::Middle, true)]).is_err(),
            "a dying process presses nothing more"
        );
        assert!(fake.take().is_empty());
    }

    /// The emergency release runs between the sink's check and its press: the press is undone.
    #[test]
    fn a_press_that_overtakes_the_emergency_release_is_undone() {
        struct Racing(Fake, &'static HeldButtons);
        impl RawInject for Racing {
            fn inject(&mut self, events: &[RawEvent]) -> Result<()> {
                self.1.emergency_release(|e| self.0.insert(e));
                self.0.insert(events)
            }
            fn buttons_swapped(&self) -> bool {
                false
            }
            fn desktop_swipe(&mut self, _: DesktopSwipe) -> Result<()> {
                Ok(())
            }
            fn close_task_view(&mut self) -> Result<()> {
                Ok(())
            }
            fn look_up(&mut self) -> Result<()> {
                Ok(())
            }
            fn app_windows(&mut self) -> Result<()> {
                Ok(())
            }

            fn launch(&mut self, _: &str, _: &[String]) -> Result<()> {
                Ok(())
            }
        }
        let held: &'static HeldButtons = Box::leak(Box::default());
        let fake = Fake::default();
        let mut s = Injector::new(Racing(fake.clone(), held), held);
        s.send(&[button(Button::Primary, true)]).unwrap();
        assert_eq!(fake.take().last(), Some(&up(Physical::Left)));
    }

    /// A pause in the middle of a swipe: the desktop stays, and only one swipe is ended.
    #[test]
    fn release_all_ends_a_swipe_that_has_not_ended() {
        let (mut s, fake, _) = sink();
        let begin = DesktopSwipe::Begin {
            next: true,
            mm: 5.0,
            commit_mm: 12.0,
        };
        let stay = DesktopSwipe::End { commit: false };
        let go = DesktopSwipe::End { commit: true };
        s.send(&[
            OutputCommand::DesktopSwipe(begin),
            OutputCommand::ReleaseAll,
        ])
        .unwrap();
        s.send(&[
            OutputCommand::DesktopSwipe(begin),
            OutputCommand::DesktopSwipe(go),
            OutputCommand::ReleaseAll,
        ])
        .unwrap();
        s.release_all().unwrap();
        assert_eq!(fake.0.lock().unwrap().swipes, [begin, stay, begin, go]);
    }

    /// MP-14: clicks of the dragged button from a second touchpad change nothing.
    #[test]
    fn a_click_of_the_held_button_cannot_release_the_drag() {
        let (mut s, fake, held) = sink();
        let click = [
            button(Button::Primary, true),
            button(Button::Primary, false),
        ];
        s.send(&[button(Button::Primary, true)]).unwrap();
        s.send(&click).unwrap();
        s.send(&[click.clone(), click].concat()).unwrap();
        s.send(&[OutputCommand::Move { dx: 4, dy: 0 }]).unwrap();
        assert!(held.holds(Physical::Left));
        s.send(&[button(Button::Primary, false)]).unwrap();
        assert_eq!(
            fake.take(),
            [
                down(Physical::Left),
                RawEvent::Move(4, 0),
                up(Physical::Left)
            ]
        );
    }

    /// MP-14: the user swaps the buttons during a drag, then a second touchpad clicks the dragged
    /// logical button, which now is the other physical one. The drag's release still goes to the
    /// button the drag pressed, exactly once, also when it has to be sent twice.
    #[test]
    fn a_click_after_a_swap_cannot_take_over_the_drags_release() {
        for (start_swapped, dragged) in [(false, Physical::Left), (true, Physical::Right)] {
            for clicks in [1, 2] {
                for failures in [0, 1] {
                    let (mut s, fake, held) = sink();
                    fake.0.lock().unwrap().swapped = start_swapped;
                    s.send(&[button(Button::Primary, true)]).unwrap();
                    fake.0.lock().unwrap().swapped = !start_swapped;
                    for _ in 0..clicks {
                        s.send(&[
                            button(Button::Primary, true),
                            button(Button::Primary, false),
                        ])
                        .unwrap();
                    }
                    assert_eq!(fake.take(), [down(dragged)], "no early release");
                    assert!(held.holds(dragged));

                    fake.fail(failures);
                    let sent = s.send(&[button(Button::Primary, false)]);
                    assert_eq!(sent.is_err(), failures == 1);
                    s.send(&[]).unwrap();
                    assert_eq!(fake.take(), [up(dragged)], "released once");
                    assert_eq!(held.mask.load(Ordering::SeqCst), 0);

                    // The next press follows the new setting.
                    s.send(&[button(Button::Primary, true)]).unwrap();
                    assert!(!held.holds(dragged));
                }
            }
        }
    }

    #[test]
    fn a_click_of_another_button_passes_and_a_swapped_collision_does_not() {
        let (mut s, fake, _) = sink();
        s.send(&[button(Button::Primary, true)]).unwrap();
        s.send(&[button(Button::Middle, true), button(Button::Middle, false)])
            .unwrap();
        // After a swap, the logical secondary button is the physical left one, which is held.
        fake.0.lock().unwrap().swapped = true;
        s.send(&[
            button(Button::Secondary, true),
            button(Button::Secondary, false),
        ])
        .unwrap();
        s.send(&[button(Button::Primary, false)]).unwrap();
        assert_eq!(
            fake.take(),
            [
                down(Physical::Left),
                down(Physical::Middle),
                up(Physical::Middle),
                up(Physical::Left)
            ]
        );
    }
}
