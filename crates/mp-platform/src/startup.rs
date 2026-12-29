//! Start at sign-in: which entries exist, whose they are, and how to reach the wanted mode.
//! Portable: the Windows part (`windows/autostart.rs`) supplies the `Run` value and the logon task.
//!
//! Exactly one entry may start MacPadify. Every change is verified by reading back, and a query
//! that fails is never taken for "no entry": then the change is reported as incomplete.
//!
//! Both entries have fixed names, so an entry found there may be someone else's: another copy of
//! MacPadify, or another program. An entry is changed only when it is known to be this
//! installation's: it starts this executable, or one this installation has registered before (a
//! portable app that was moved, [`Ownership::previous`]), or the user approved exactly this change
//! of exactly this entry ([`Ownership::approved`]). The file name of an executable proves nothing. An
//! entry that cannot be read is never changed. Each entry is read right before it is changed, so
//! nothing is decided on what was there earlier.

use crate::{AutostartMode, Error, Result};

/// An entry that is not this executable's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Foreign {
    /// The executable it starts, or the whole command when it names none.
    pub exe: String,
    /// The whole command, for the user.
    pub command: String,
    /// Everything the entry consists of. Any change makes it another entry.
    pub definition: String,
}

/// What is known about one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// There certainly is none.
    Absent,
    /// It starts this executable, for this user.
    Current,
    /// It starts something else.
    Other(Foreign),
    /// It starts something for another Windows user, so it does not concern this one. The name of
    /// the logon task is shared by all users.
    OtherUser(Foreign),
    /// The query failed or its answer could not be read.
    Unknown(String),
}

/// The two places an entry can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// The `Run` value.
    Run,
    /// The logon task.
    Task,
}

/// One entry of someone else that is in the way of one change. It is also what the user approves:
/// this change of this entry, and nothing more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// Where the entry is.
    pub slot: Slot,
    /// The entry.
    pub entry: Foreign,
    /// It belongs to another Windows user, so this user cannot approve the change.
    pub other_user: bool,
    /// The mode that was asked for.
    pub mode: AutostartMode,
}

impl Conflict {
    /// Whether the entry would be removed; otherwise it is replaced by MacPadify's own.
    pub fn removes(&self) -> bool {
        !matches!(
            (self.slot, self.mode),
            (Slot::Run, AutostartMode::User) | (Slot::Task, AutostartMode::Elevated)
        )
    }
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let slot = match self.slot {
            Slot::Run => "Run entry",
            Slot::Task => "logon task",
        };
        let owner = if self.other_user {
            " of another Windows user"
        } else {
            ""
        };
        write!(f, "{slot}{owner}: {}", self.entry.command)
    }
}

/// What tells this installation's entries from others.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ownership {
    /// Executables this installation has registered before, from its own data folder.
    pub previous: Vec<String>,
    /// The one conflict the user saw and resolved in favour of MacPadify.
    pub approved: Option<Conflict>,
}

impl Ownership {
    /// Whether `entry` may be changed to reach `mode`. An error says why not.
    fn check(&self, slot: Slot, entry: Entry, mode: AutostartMode) -> Result<()> {
        let (entry, other_user) = match entry {
            Entry::Absent | Entry::Current => return Ok(()),
            Entry::Other(f) if self.previous.iter().any(|p| same_path(p, &f.exe)) => return Ok(()),
            Entry::Other(f) => (f, false),
            Entry::OtherUser(f) => (f, true),
            Entry::Unknown(why) => return Err(incomplete(why)),
        };
        let conflict = Conflict {
            slot,
            entry,
            other_user,
            mode,
        };
        if !other_user && self.approved.as_ref() == Some(&conflict) {
            return Ok(());
        }
        Err(Error::AutostartConflict(Box::new(conflict)))
    }
}

/// Windows paths compare case-insensitively.
pub fn same_path(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The two places an entry can be.
pub trait StartupEntries {
    /// The logon task.
    fn task(&self) -> Entry;
    /// Creates or replaces the logon task for this executable (needs elevation).
    fn create_task(&mut self) -> Result<()>;
    /// Deletes the logon task (needs elevation).
    fn delete_task(&mut self) -> Result<()>;
    /// The `Run` value.
    fn run_value(&self) -> Entry;
    /// Writes the `Run` value for this executable.
    fn write_run(&mut self) -> Result<()>;
    /// Deletes the `Run` value. Succeeds when there is none.
    fn delete_run(&mut self) -> Result<()>;
}

fn incomplete(detail: impl Into<String>) -> Error {
    Error::Os {
        api: "autostart",
        detail: detail.into(),
    }
}

/// How this executable starts at sign-in. An entry that starts another executable counts as none.
pub fn mode(e: &impl StartupEntries) -> Result<AutostartMode> {
    match e.task() {
        Entry::Current => return Ok(AutostartMode::Elevated),
        Entry::Unknown(why) => return Err(incomplete(why)),
        Entry::Absent | Entry::Other(_) | Entry::OtherUser(_) => {}
    }
    match e.run_value() {
        Entry::Current => Ok(AutostartMode::User),
        Entry::Unknown(why) => Err(incomplete(why)),
        Entry::Absent | Entry::Other(_) | Entry::OtherUser(_) => Ok(AutostartMode::Off),
    }
}

/// Whether a logon task of this installation is there: this executable's, or one it registered
/// before it was moved, which [`mode`] does not count. An error when that cannot be told.
pub fn owns_task(e: &impl StartupEntries, ownership: &Ownership) -> Result<bool> {
    match e.task() {
        Entry::Current => Ok(true),
        Entry::Other(f) => Ok(ownership.previous.iter().any(|p| same_path(p, &f.exe))),
        Entry::Absent | Entry::OtherUser(_) => Ok(false),
        Entry::Unknown(why) => Err(incomplete(why)),
    }
}

/// Makes `mode` the only way MacPadify starts, changing nothing that is right already, and nothing
/// that is not known to be this installation's. An error means an entry may be left behind;
/// calling again finishes the job, except for [`Error::AutostartConflict`], which needs the user. A
/// step that fails does not stop the steps that do not depend on it.
pub fn set_mode(
    e: &mut impl StartupEntries,
    mode: AutostartMode,
    ownership: &Ownership,
) -> Result<()> {
    match mode {
        AutostartMode::Off => {
            let run = remove_run(e, mode, ownership);
            let task = remove_task(e, mode, ownership);
            worst(run, task)
        }
        AutostartMode::User => {
            let run = e.run_value();
            if run != Entry::Current {
                ownership.check(Slot::Run, run, mode)?;
                e.write_run()?;
                if e.run_value() != Entry::Current {
                    return Err(incomplete("the Run entry was not written"));
                }
            }
            remove_task(e, mode, ownership)
        }
        AutostartMode::Elevated => {
            let task = e.task();
            if task != Entry::Current {
                ownership.check(Slot::Task, task, mode)?;
                e.create_task()?;
                match e.task() {
                    Entry::Current => {}
                    Entry::Unknown(why) => return Err(incomplete(why)),
                    _ => return Err(incomplete("the logon task was not created")),
                }
            }
            remove_run(e, mode, ownership)
        }
    }
}

/// Both results as one. A failure that can be tried again is not hidden by a conflict. Of two
/// conflicts the user hears one at a time: the other one is still there after the first is resolved.
fn worst(a: Result<()>, b: Result<()>) -> Result<()> {
    match (a, b) {
        (Err(Error::AutostartConflict(_)), Err(b)) if !matches!(b, Error::AutostartConflict(_)) => {
            Err(b)
        }
        (Err(a), Err(b)) => {
            log::warn!("autostart, besides \"{a}\": {b}");
            Err(a)
        }
        (a, b) => a.and(b),
    }
}

fn remove_run(
    e: &mut impl StartupEntries,
    mode: AutostartMode,
    ownership: &Ownership,
) -> Result<()> {
    let run = e.run_value();
    if run == Entry::Absent {
        return Ok(());
    }
    ownership.check(Slot::Run, run, mode)?;
    e.delete_run()?;
    match e.run_value() {
        Entry::Absent => Ok(()),
        _ => Err(incomplete("the Run entry is still there")),
    }
}

/// Only a verified absence is success. Another user's task does not start MacPadify for this one, so
/// it is as good as none.
fn remove_task(
    e: &mut impl StartupEntries,
    mode: AutostartMode,
    ownership: &Ownership,
) -> Result<()> {
    let task = e.task();
    if matches!(task, Entry::Absent | Entry::OtherUser(_)) {
        return Ok(());
    }
    ownership.check(Slot::Task, task, mode)?;
    let deleted = e.delete_task();
    let why = match e.task() {
        Entry::Absent => return Ok(()),
        Entry::Unknown(why) => why,
        _ => "the logon task is still there".into(),
    };
    Err(deleted.err().unwrap_or_else(|| incomplete(why)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every write works unless `deny_delete` is set, so a change that must not happen shows.
    #[derive(Clone)]
    struct Fake {
        task: Entry,
        run: Entry,
        deny_delete: bool,
        writes: u32,
    }

    impl Fake {
        fn new(task: Entry, run: Entry) -> Self {
            Fake {
                task,
                run,
                deny_delete: false,
                writes: 0,
            }
        }
    }

    const OLD: &str = r"C:\Old\macpadify.exe";
    const MODES: [AutostartMode; 3] = [
        AutostartMode::Off,
        AutostartMode::User,
        AutostartMode::Elevated,
    ];

    fn foreign(exe: &str) -> Foreign {
        Foreign {
            exe: exe.into(),
            command: format!("{exe} -x"),
            definition: format!("<{exe} -x>"),
        }
    }

    fn at(exe: &str) -> Entry {
        Entry::Other(foreign(exe))
    }

    /// Knows that it was registered as `OLD` before.
    fn moved() -> Ownership {
        Ownership {
            previous: vec![OLD.to_uppercase()],
            approved: None,
        }
    }

    fn conflict(r: Result<()>) -> Option<Conflict> {
        match r {
            Err(Error::AutostartConflict(c)) => Some(*c),
            _ => None,
        }
    }

    fn is_conflict(r: Result<()>) -> bool {
        conflict(r).is_some()
    }

    /// The user's yes to `conflict`, and nothing else known.
    fn approve(conflict: &Conflict) -> Ownership {
        Ownership {
            approved: Some(conflict.clone()),
            ..Ownership::default()
        }
    }

    impl StartupEntries for Fake {
        fn task(&self) -> Entry {
            self.task.clone()
        }
        fn create_task(&mut self) -> Result<()> {
            self.writes += 1;
            self.task = Entry::Current;
            Ok(())
        }
        fn delete_task(&mut self) -> Result<()> {
            self.writes += 1;
            if self.deny_delete {
                return Err(incomplete("access denied"));
            }
            self.task = Entry::Absent;
            Ok(())
        }
        fn run_value(&self) -> Entry {
            self.run.clone()
        }
        fn write_run(&mut self) -> Result<()> {
            self.writes += 1;
            self.run = Entry::Current;
            Ok(())
        }
        fn delete_run(&mut self) -> Result<()> {
            self.writes += 1;
            self.run = Entry::Absent;
            Ok(())
        }
    }

    /// MP-09: entries of a moved copy are repaired or removed, and only a verified absence counts
    /// as removed.
    #[test]
    fn off_succeeds_only_when_both_entries_are_verified_gone() {
        for task in [Entry::Absent, Entry::Current, at(OLD)] {
            for run in [Entry::Current, at(OLD)] {
                let mut e = Fake::new(task.clone(), run);
                set_mode(&mut e, AutostartMode::Off, &moved()).unwrap();
                assert_eq!((e.task, e.run), (Entry::Absent, Entry::Absent));
            }
        }

        let mut denied = Fake::new(Entry::Current, Entry::Current);
        denied.deny_delete = true;
        let err = set_mode(&mut denied, AutostartMode::Off, &moved()).unwrap_err();
        assert!(err.to_string().contains("access denied"));
        assert_eq!(denied.run, Entry::Absent, "the Run entry still goes");
        denied.deny_delete = false;
        set_mode(&mut denied, AutostartMode::Off, &moved()).unwrap();
        assert_eq!(denied.task, Entry::Absent, "the next try finishes it");
    }

    #[test]
    fn a_task_from_before_a_move_is_still_this_installations() {
        let owns = |task| owns_task(&Fake::new(task, Entry::Absent), &moved());
        assert!(owns(Entry::Current).unwrap());
        assert!(owns(at(OLD)).unwrap());
        assert!(!owns(at(r"D:\Tool\macpadify.exe")).unwrap());
        assert!(!owns(Entry::OtherUser(foreign(OLD))).unwrap());
        assert!(!owns(Entry::Absent).unwrap());
        assert!(owns(Entry::Unknown("denied".into())).is_err());
    }

    /// MP-09: whatever is wanted, an entry of another program or of another copy of MacPadify
    /// stays as it is, and the user is told what it starts.
    #[test]
    fn an_entry_of_someone_else_is_never_changed() {
        let other = at(r"D:\Tool\macpadify.exe");
        for mode in MODES {
            let mut run = Fake::new(Entry::Absent, other.clone());
            let r = set_mode(&mut run, mode, &moved());
            assert!(r.as_ref().unwrap_err().to_string().contains(r"D:\Tool"));
            assert!(is_conflict(r), "{mode:?}");
            assert_eq!(run.run, other, "{mode:?}");

            let mut task = Fake::new(other.clone(), Entry::Absent);
            assert!(is_conflict(set_mode(&mut task, mode, &moved())));
            assert_eq!(task.task, other, "{mode:?}");
        }
        // This installation's own entry is still cleaned up next to it.
        let mut e = Fake::new(at("x.exe"), Entry::Current);
        assert!(is_conflict(set_mode(&mut e, AutostartMode::Off, &moved())));
        assert_eq!((e.run, e.writes), (Entry::Absent, 1));
        // A failure that a retry can fix is reported before the conflict.
        let mut e = Fake::new(Entry::Current, at("x.exe"));
        e.deny_delete = true;
        assert!(!is_conflict(set_mode(&mut e, AutostartMode::Off, &moved())));
    }

    /// MP-09: a failed query is not permission to delete or replace, even right after the user
    /// approved the change of what was there before, and although the write would work.
    #[test]
    fn an_unreadable_entry_is_never_changed() {
        let unknown = Entry::Unknown("invalid XML".into());
        for mode in MODES {
            for seen in [None, Some(at("x.exe"))] {
                let mut task = Fake::new(seen.clone().unwrap_or(Entry::Absent), Entry::Absent);
                let approved = conflict(set_mode(&mut task, mode, &moved()));
                assert_eq!(approved.is_some(), seen.is_some());
                let ownership = Ownership {
                    approved,
                    ..moved()
                };
                let mut task = Fake::new(unknown.clone(), Entry::Absent);
                assert!(set_mode(&mut task, mode, &ownership).is_err());
                assert_eq!(task.task, unknown);
                let wrote_run = u32::from(mode == AutostartMode::User);
                assert_eq!(task.writes, wrote_run, "{mode:?}");

                let mut run = Fake::new(Entry::Absent, unknown.clone());
                assert!(set_mode(&mut run, mode, &ownership).is_err());
                assert_eq!(run.run, unknown);
            }
        }
        let unreadable = Fake::new(unknown, Entry::Current);
        assert!(mode(&unreadable).is_err(), "unknown is not Off");
    }

    /// The task name is machine-wide: another user's task is in nobody's way except where this user
    /// wants one too, and then it is not replaced, whoever asks.
    #[test]
    fn the_task_of_another_user_is_left_alone() {
        let theirs = Entry::OtherUser(foreign(OLD));
        for want in [AutostartMode::Off, AutostartMode::User] {
            let mut e = Fake::new(theirs.clone(), Entry::Absent);
            set_mode(&mut e, want, &moved()).unwrap();
            assert_eq!(e.task, theirs);
        }
        let mut e = Fake::new(theirs.clone(), Entry::Absent);
        let seen = conflict(set_mode(&mut e, AutostartMode::Elevated, &moved())).unwrap();
        assert!(seen.other_user && seen.to_string().contains("another Windows user"));
        let again = set_mode(&mut e, AutostartMode::Elevated, &approve(&seen));
        assert_eq!(conflict(again), Some(seen));
        assert_eq!((e.task, e.writes), (theirs, 0));
    }

    /// MP-09: two entries are in the way. Each needs its own approval, and the one that was not
    /// approved stays as it is and is the next one reported.
    #[test]
    fn an_approval_covers_only_the_entry_it_was_given_for() {
        for want in MODES {
            let (task, run) = (at("task.exe"), at("run.exe"));
            let mut e = Fake::new(task.clone(), run.clone());
            let first = conflict(set_mode(&mut e, want, &Ownership::default())).unwrap();
            assert_eq!(e.writes, 0, "{want:?}");
            let slots = [Slot::Run, Slot::Task];
            let (one, two) = match want {
                AutostartMode::Elevated => (slots[1], slots[0]),
                _ => (slots[0], slots[1]),
            };
            assert_eq!(first.slot, one);
            assert_eq!(first.removes(), want == AutostartMode::Off);

            let second = conflict(set_mode(&mut e, want, &approve(&first))).unwrap();
            assert_eq!((second.slot, second.removes()), (two, true), "{want:?}");
            assert_eq!(e.writes, 1, "one change for one approval");
            match two {
                Slot::Task => assert_eq!(e.task, task),
                Slot::Run => assert_eq!(e.run, run),
            }
            // The first approval is worth nothing for the second entry.
            assert!(is_conflict(set_mode(&mut e, want, &approve(&first))));
            assert_eq!(e.writes, 1);

            set_mode(&mut e, want, &approve(&second)).unwrap();
            assert_eq!(mode(&e).unwrap(), want);
        }
    }

    /// MP-09: the entry or the wanted mode changed between the question and the answer.
    #[test]
    fn an_approval_is_void_once_anything_changed() {
        let mut same_exe = foreign("run.exe");
        same_exe.definition.push_str(" --other");
        let changed = [at("new.exe"), Entry::Other(same_exe)];
        for want in MODES {
            for slot in [Slot::Run, Slot::Task] {
                let fake = |entry: Entry| match slot {
                    Slot::Run => Fake::new(Entry::Absent, entry),
                    Slot::Task => Fake::new(entry, Entry::Absent),
                };
                let mut e = fake(at("run.exe"));
                let seen = conflict(set_mode(&mut e, want, &Ownership::default())).unwrap();
                for new in &changed {
                    let mut e = fake(new.clone());
                    let again = conflict(set_mode(&mut e, want, &approve(&seen))).unwrap();
                    assert_ne!(again, seen, "a new question");
                    let now = match slot {
                        Slot::Run => e.run,
                        Slot::Task => e.task,
                    };
                    assert_eq!(now, *new, "{want:?} {slot:?}");
                }
                for other in MODES.into_iter().filter(|m| *m != want) {
                    let mut e = fake(at("run.exe"));
                    assert!(is_conflict(set_mode(&mut e, other, &approve(&seen))));
                }
            }
        }
    }

    #[test]
    fn user_mode_leaves_exactly_one_entry_or_says_so() {
        let mut e = Fake::new(at(OLD), at(OLD));
        set_mode(&mut e, AutostartMode::User, &moved()).unwrap();
        assert_eq!((&e.task, &e.run), (&Entry::Absent, &Entry::Current));
        assert_eq!(mode(&e).unwrap(), AutostartMode::User);

        let mut stuck = Fake::new(Entry::Current, Entry::Absent);
        stuck.deny_delete = true;
        assert!(set_mode(&mut stuck, AutostartMode::User, &moved()).is_err());
        assert_eq!(stuck.run, Entry::Current, "MacPadify still starts");
    }

    #[test]
    fn the_right_state_is_left_alone() {
        for (task, run, want) in [
            (Entry::Absent, Entry::Absent, AutostartMode::Off),
            (Entry::Absent, Entry::Current, AutostartMode::User),
            (Entry::Current, Entry::Absent, AutostartMode::Elevated),
        ] {
            let mut e = Fake::new(task, run);
            set_mode(&mut e, want, &Ownership::default()).unwrap();
            assert_eq!(e.writes, 0, "{want:?}");
        }
        let mut both = Fake::new(Entry::Current, Entry::Current);
        set_mode(&mut both, AutostartMode::Elevated, &moved()).unwrap();
        assert_eq!(both.run, Entry::Absent);
    }
}
