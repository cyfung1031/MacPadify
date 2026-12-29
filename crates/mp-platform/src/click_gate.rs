//! Which touchpad clicks the mouse hook swallows. The engine thread says after every report whether
//! the next press belongs to a gesture ([`claim`]); the hook asks for each button event
//! ([`ClickGate::swallows`]). docs/WINDOWS_INTEGRATION.md §3.

use std::sync::atomic::{AtomicBool, Ordering};

static CLAIMED: AtomicBool = AtomicBool::new(false);

/// Says whether a press of the touchpad now is MacPadify's.
pub fn claim(on: bool) {
    CLAIMED.store(on, Ordering::Relaxed);
}

/// What [`claim`] said last.
pub fn claimed() -> bool {
    CLAIMED.load(Ordering::Relaxed)
}

/// The buttons whose press was swallowed, so that their release is too, and only then: an app
/// never sees half a click.
#[derive(Debug, Default)]
pub struct ClickGate {
    swallowed: u8,
}

impl ClickGate {
    /// Nothing swallowed yet.
    pub const fn new() -> Self {
        ClickGate { swallowed: 0 }
    }

    /// Whether to swallow button `index` (below 8) going down or up. `claimed`: the press comes
    /// from the touchpad and is a gesture's. A release follows its press, whatever `claimed` says.
    pub fn swallows(&mut self, index: u8, down: bool, claimed: bool) -> bool {
        let bit = 1u8.checked_shl(index.into()).unwrap_or(0);
        if down {
            if claimed {
                self.swallowed |= bit;
            } else {
                self.swallowed &= !bit;
            }
            claimed && bit != 0
        } else {
            let was = self.swallowed & bit != 0;
            self.swallowed &= !bit;
            was
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ClickGate;

    #[test]
    fn a_release_goes_where_its_press_went() {
        let mut g = ClickGate::new();
        assert!(g.swallows(0, true, true));
        assert!(g.swallows(0, false, false), "the claim ended in between");
        assert!(!g.swallows(0, true, false));
        assert!(!g.swallows(0, false, true), "the claim began in between");
    }

    #[test]
    fn buttons_do_not_mix_and_a_lost_release_is_forgotten() {
        let mut g = ClickGate::new();
        assert!(g.swallows(0, true, true));
        assert!(!g.swallows(1, true, false));
        assert!(!g.swallows(1, false, false));
        assert!(
            !g.swallows(0, true, false),
            "pressed anew without a release"
        );
        assert!(!g.swallows(0, false, false));
        assert!(!g.swallows(9, true, true) && !g.swallows(9, false, true));
    }
}
