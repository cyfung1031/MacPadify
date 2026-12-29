//! Which Raw Input devices are touchpads, remembered per device handle. Portable: the query is
//! passed in, so the retry rules are tested on every platform.
//!
//! A definite "not a touchpad" is remembered, so mice and keyboards are not queried again for
//! each report. A query that *failed* is not an answer: it is retried with a growing delay, driven
//! by the device's own reports, and at once when Windows announces the device again.

use std::collections::HashMap;
use std::time::Duration;

use mp_core::Micros;

/// The answer to one device query.
pub enum Probe<L> {
    /// A touchpad, with what is needed to read its reports.
    Touchpad(L),
    /// Certainly not a touchpad.
    NotATouchpad,
    /// The query failed; the device may still be a touchpad.
    Failed(&'static str),
}

enum Entry<L> {
    Touchpad(L),
    NotATouchpad,
    Retry { at: Micros, delay: Duration },
}

/// What changed when a device was looked at.
#[derive(Debug, PartialEq, Eq)]
pub enum Seen {
    /// Nothing new.
    Known,
    /// It just turned out to be a touchpad; its entry is readable with [`DeviceTable::get_mut`].
    Added,
    /// Its first query failed: a touchpad may be connected that cannot be read yet.
    Unavailable(&'static str),
}

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(30);

/// Every device handle seen so far.
pub struct DeviceTable<L>(HashMap<isize, Entry<L>>);

impl<L> Default for DeviceTable<L> {
    fn default() -> Self {
        DeviceTable(HashMap::new())
    }
}

impl<L> DeviceTable<L> {
    /// Looks at `handle`: queries it when it is new, when a failed query is due again, or when
    /// `announced` (an arrival message) says its state may have changed. A known touchpad is
    /// never queried again.
    pub fn see(
        &mut self,
        handle: isize,
        now: Micros,
        announced: bool,
        query: impl FnOnce() -> Probe<L>,
    ) -> Seen {
        let delay = match self.0.get(&handle) {
            Some(Entry::Touchpad(_)) => return Seen::Known,
            Some(Entry::NotATouchpad) if !announced => return Seen::Known,
            Some(Entry::Retry { at, .. }) if !announced && now < *at => return Seen::Known,
            Some(Entry::Retry { delay, .. }) => Some(*delay),
            Some(Entry::NotATouchpad) | None => None,
        };
        match query() {
            Probe::Touchpad(l) => {
                self.0.insert(handle, Entry::Touchpad(l));
                Seen::Added
            }
            Probe::NotATouchpad => {
                self.0.insert(handle, Entry::NotATouchpad);
                Seen::Known
            }
            Probe::Failed(why) => {
                let next = delay.map_or(FIRST_RETRY, |d| (d * 2).min(MAX_RETRY));
                let at = Micros(now.0.saturating_add(next.as_micros() as u64));
                self.0.insert(handle, Entry::Retry { at, delay: next });
                if delay.is_none() {
                    Seen::Unavailable(why)
                } else {
                    Seen::Known
                }
            }
        }
    }

    /// Whether a device that may be a touchpad still cannot be read.
    pub fn any_unreadable(&self) -> bool {
        self.0.values().any(|e| matches!(e, Entry::Retry { .. }))
    }

    /// The touchpad behind `handle`, if it is one.
    pub fn get_mut(&mut self, handle: isize) -> Option<&mut L> {
        match self.0.get_mut(&handle) {
            Some(Entry::Touchpad(l)) => Some(l),
            _ => None,
        }
    }

    /// Forgets `handle`. Returns its touchpad, if it was one.
    pub fn remove(&mut self, handle: isize) -> Option<L> {
        match self.0.remove(&handle) {
            Some(Entry::Touchpad(l)) => Some(l),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000;

    /// MP-16: a transient failure is retried, and the pad appears exactly once.
    #[test]
    fn a_failed_query_is_retried_and_the_pad_is_added_once() {
        let mut t = DeviceTable::default();
        let first = t.see(7, Micros(0), false, || Probe::Failed("caps"));
        assert_eq!(first, Seen::Unavailable("caps"));
        assert!(t.get_mut(7).is_none());
        let early = t.see(7, Micros(100 * MS), false, || panic!("not due yet"));
        assert_eq!(early, Seen::Known);
        let due = t.see(7, Micros(250 * MS), false, || Probe::Touchpad("pad"));
        assert_eq!(due, Seen::Added);
        let again = t.see(7, Micros(260 * MS), true, || panic!("known"));
        assert_eq!(again, Seen::Known);
        assert_eq!(t.get_mut(7), Some(&mut "pad"));
    }

    #[test]
    fn a_persistent_failure_is_queried_a_bounded_number_of_times() {
        let mut t = DeviceTable::<()>::default();
        let mut queries = 0;
        // Ten minutes of reports, 8 ms apart.
        for i in 0..75_000u64 {
            t.see(7, Micros(i * 8 * MS), false, || {
                queries += 1;
                Probe::Failed("caps")
            });
        }
        assert!((8..40).contains(&queries), "{queries}");
    }

    #[test]
    fn an_arrival_asks_again_at_once_and_a_non_pad_is_left_alone() {
        let mut t = DeviceTable::default();
        t.see(7, Micros(0), false, || Probe::Failed("caps"));
        let seen = t.see(7, Micros(1), true, || Probe::Touchpad(()));
        assert_eq!(seen, Seen::Added);

        t.see(8, Micros(0), false, || Probe::NotATouchpad);
        for i in 0..1_000 {
            t.see(8, Micros(i * 1_000 * MS), false, || panic!("confirmed"));
        }
        assert!(!t.any_unreadable());
        t.see(9, Micros(0), false, || Probe::Failed("caps"));
        assert!(t.any_unreadable());
        t.remove(9);
        assert!(!t.any_unreadable(), "unplugged");
        assert_eq!(t.remove(7), Some(()));
        assert_eq!(t.remove(8), None);
    }
}
