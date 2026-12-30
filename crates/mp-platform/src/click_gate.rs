//! Which touchpad clicks the mouse hook swallows. The engine thread says after every report on
//! which touchpads the next press belongs to a gesture ([`claim`]), and the input thread notes each
//! report ([`note_report`]). The hook sees button events that name no device, so [`ClickGate`] finds
//! out whose they are: a gesture on one touchpad must not take the click of another.
//! docs/WINDOWS_INTEGRATION.md §3.

use std::sync::{Mutex, MutexGuard, PoisonError};

use mp_core::{DeviceId, Micros};

/// A mouse event this soon after a touchpad report counts as coming from the touchpad.
pub const TOUCHPAD_WINDOW: Micros = Micros(30_000);
/// A touchpad silent for this long is forgotten when another one appears.
const FORGET: Micros = Micros(10_000_000);
/// Presses remembered at most: only lost releases can add up.
const MAX_PRESSES: usize = 16;

static PADS: Mutex<Pads> = Mutex::new(Pads::new());

/// Held for a few comparisons only, so the hook never waits noticeably.
fn pads() -> MutexGuard<'static, Pads> {
    PADS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Says on which touchpads a press now is MacPadify's.
pub fn claim(devices: impl Iterator<Item = DeviceId>) {
    pads().claim(devices);
}

/// Notes a report of `device`: when it came and whether the touchpad's button is down.
pub fn note_report(device: DeviceId, t: Micros, button: bool) {
    pads().note_report(device, t, button);
}

/// Whose button event at `now` this is, and whether it is claimed: see [`Pads::attribute`].
pub fn attribute(now: Micros, down: bool) -> Origin {
    pads().attribute(now, down)
}

/// Where a button event comes from, as far as it can be told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Origin {
    /// The touchpad, when it is certain which.
    pub device: Option<DeviceId>,
    /// A press there now is MacPadify's.
    pub claimed: bool,
}

#[derive(Debug)]
struct Pad {
    device: DeviceId,
    last: Option<Micros>,
    button: bool,
    /// When the button last changed, until a button event was put down to it.
    edge: Option<Micros>,
    claims: bool,
}

/// What is known of each touchpad.
#[derive(Debug)]
pub struct Pads(Vec<Pad>);

impl Default for Pads {
    fn default() -> Self {
        Self::new()
    }
}

impl Pads {
    /// No touchpad is known.
    pub const fn new() -> Self {
        Pads(Vec::new())
    }

    fn pad(&mut self, device: DeviceId) -> &mut Pad {
        let i = self.0.iter().position(|p| p.device == device);
        let i = i.unwrap_or_else(|| {
            self.0.push(Pad {
                device,
                last: None,
                button: false,
                edge: None,
                claims: false,
            });
            self.0.len() - 1
        });
        &mut self.0[i]
    }

    /// See [`claim`].
    pub fn claim(&mut self, devices: impl Iterator<Item = DeviceId>) {
        for p in &mut self.0 {
            p.claims = false;
        }
        for device in devices {
            self.pad(device).claims = true;
        }
    }

    /// See [`note_report`].
    pub fn note_report(&mut self, device: DeviceId, t: Micros, button: bool) {
        if !self.0.iter().any(|p| p.device == device) {
            // A touchpad that was plugged in again has a new id.
            self.0
                .retain(|p| p.last.is_none_or(|last| t.saturating_sub(last) < FORGET));
        }
        let p = self.pad(device);
        p.last = Some(t);
        if p.button != button {
            p.button = button;
            p.edge = Some(t);
        }
    }

    /// Whose button went down (or up) at `now`: the touchpad that just reported the change. When
    /// none did, because its report is still on the way, it can be any that reports at all. The
    /// click then counts as claimed only if it would be on every one of them: an extra click does
    /// less harm than one that is lost. With no recent report it is a mouse's.
    pub fn attribute(&mut self, now: Micros, down: bool) -> Origin {
        let recent =
            |t: Option<Micros>| t.is_some_and(|t| now.saturating_sub(t) <= TOUCHPAD_WINDOW);
        let changed = self
            .0
            .iter_mut()
            .filter(|p| p.button == down && recent(p.edge))
            .max_by_key(|p| p.edge);
        if let Some(p) = changed {
            p.edge = None;
            return Origin {
                device: Some(p.device),
                claimed: p.claims,
            };
        }
        let mut touched = self.0.iter().filter(|p| recent(p.last));
        let first = touched.next();
        let others = touched.next().is_some();
        Origin {
            device: first.filter(|_| !others).map(|p| p.device),
            claimed: first.is_some() && self.0.iter().all(|p| p.claims || !recent(p.last)),
        }
    }
}

#[derive(Debug)]
struct Press {
    device: Option<DeviceId>,
    index: u8,
    swallowed: bool,
}

/// The buttons that are down, and whether their press was swallowed: the release goes where its
/// press went, so an app never sees half a click.
#[derive(Debug, Default)]
pub struct ClickGate(Vec<Press>);

impl ClickGate {
    /// Nothing is down.
    pub const fn new() -> Self {
        ClickGate(Vec::new())
    }

    /// Whether to swallow button `index` going down or up. A release follows its press, whatever
    /// is claimed by then.
    pub fn swallows(&mut self, index: u8, down: bool, from: Origin) -> bool {
        let same = |p: &Press| p.index == index && p.device == from.device;
        if down {
            // Pressed anew without a release: that one was lost.
            self.0.retain(|p| !same(p));
            if self.0.len() == MAX_PRESSES {
                self.0.remove(0);
            }
            self.0.push(Press {
                device: from.device,
                index,
                swallowed: from.claimed,
            });
            return from.claimed;
        }
        let i = self.0.iter().rposition(same).or_else(|| {
            // The press or the release could not be put down to a touchpad.
            self.0
                .iter()
                .rposition(|p| p.index == index && (p.device.is_none() || from.device.is_none()))
        });
        i.is_some_and(|i| self.0.remove(i).swallowed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: DeviceId = DeviceId(1);
    const B: DeviceId = DeviceId(2);
    const MS: u64 = 1_000;

    fn at(ms: u64) -> Micros {
        Micros(ms * MS)
    }

    fn from(device: Option<DeviceId>, claimed: bool) -> Origin {
        Origin { device, claimed }
    }

    /// Three fingers rest on pad A while pad B is clicked: B's click is its own.
    #[test]
    fn a_gesture_on_one_touchpad_does_not_take_the_click_of_another() {
        let (mut pads, mut gate) = (Pads::new(), ClickGate::new());
        let mut event =
            |pads: &mut Pads, ms, down| gate.swallows(0, down, pads.attribute(at(ms), down));
        pads.note_report(A, at(100), false);
        pads.note_report(B, at(101), false);
        pads.claim([A].into_iter());
        pads.note_report(B, at(108), true);
        pads.note_report(A, at(109), false);
        assert!(!event(&mut pads, 110, true), "B's press reaches the app");
        // A is pressed too, and let go first.
        pads.note_report(A, at(116), true);
        assert!(event(&mut pads, 117, true), "A's press is the gesture's");
        pads.note_report(A, at(124), false);
        assert!(event(&mut pads, 125, false), "and so is its release");
        pads.note_report(B, at(132), false);
        assert!(!event(&mut pads, 133, false));
    }

    /// The click can come before the report that says whose it is.
    #[test]
    fn a_click_that_could_be_either_touchpads_is_not_swallowed() {
        let mut pads = Pads::new();
        pads.note_report(A, at(100), false);
        pads.claim([A].into_iter());
        assert_eq!(pads.attribute(at(101), true), from(Some(A), true));
        pads.note_report(B, at(102), false);
        assert_eq!(pads.attribute(at(103), true), from(None, false));
        pads.claim([A, B].into_iter());
        assert_eq!(pads.attribute(at(104), true), from(None, true));
        // B is let go: long after its last report only A is left.
        pads.claim([A].into_iter());
        pads.note_report(A, at(140), false);
        assert_eq!(pads.attribute(at(141), true), from(Some(A), true));
        assert_eq!(pads.attribute(at(200), true), from(None, false), "a mouse");
    }

    /// One press answers for one click: the next one is not A's again.
    #[test]
    fn a_reported_press_counts_once() {
        let mut pads = Pads::new();
        pads.claim([A].into_iter());
        pads.note_report(A, at(100), true);
        pads.note_report(B, at(101), false);
        assert_eq!(pads.attribute(at(102), true), from(Some(A), true));
        assert_eq!(pads.attribute(at(104), true), from(None, false));
    }

    #[test]
    fn touchpads_that_are_gone_are_forgotten() {
        let mut pads = Pads::new();
        for i in 0..100 {
            pads.note_report(DeviceId(i), at(i * 20_000), true);
        }
        assert_eq!(pads.0.len(), 1);
    }

    #[test]
    fn a_release_goes_where_its_press_went() {
        let mut g = ClickGate::new();
        for device in [Some(A), None] {
            assert!(g.swallows(0, true, from(device, true)));
            assert!(
                g.swallows(0, false, from(None, false)),
                "the claim ended in between"
            );
            assert!(!g.swallows(0, true, from(device, false)));
            assert!(
                !g.swallows(0, false, from(None, true)),
                "the claim began in between"
            );
        }
    }

    #[test]
    fn buttons_do_not_mix_and_a_lost_release_is_forgotten() {
        let mut g = ClickGate::new();
        let (claimed, own) = (from(Some(A), true), from(Some(A), false));
        assert!(g.swallows(0, true, claimed));
        assert!(!g.swallows(1, true, own));
        assert!(!g.swallows(1, false, own));
        assert!(!g.swallows(0, true, own), "pressed anew without a release");
        assert!(!g.swallows(0, false, own));
        for i in 0..100 {
            g.swallows(0, true, from(Some(DeviceId(i)), true));
        }
        assert_eq!(g.0.len(), MAX_PRESSES);
    }
}
