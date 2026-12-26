//! Start at sign-in: which entries exist, whose they are, and how to reach the wanted mode.
//! Portable: the Windows part (`windows/autostart.rs`) supplies the `Run` value and the logon task.
//!
//! Exactly one entry may start MacPadify. Every change is verified by reading back, and a query
//! that fails is never taken for "no entry": then the change is reported as incomplete.
//!
//! Both entries have fixed names, so an entry found there may be someone else's: another copy of
//! MacPadify, or another program. An entry is changed only when it is known to be this
//! installation's: it starts this executable, or one this installation has registered before (a
//! portable app that was moved, [`Ownership::previous`]), or the user confirmed that it may be
//! replaced ([`Ownership::claim`]). The file name of an executable proves nothing. An entry that
//! cannot be read is never changed.

use crate::{AutostartMode, Error, Result};

/// What is known about one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// There certainly is none.
    Absent,
    /// It starts this executable, for this user.
    Current,
    /// It starts another executable: that one, or the whole command when it names none.
    Other(String),
    /// It starts something for another Windows user, so it does not concern this one. The name of
    /// the logon task is shared by all users.
    OtherUser(String),
    /// The query failed or its answer could not be read.
    Unknown(String),
}

/// What tells this installation's entries from others.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ownership {
    /// Executables this installation has registered before, from its own data folder.
    pub previous: Vec<String>,
    /// The user confirmed that entries of others may be replaced or removed.
    pub claim: bool,
}

impl Ownership {
    /// Whether `entry` may be changed. An error says why not.
    fn check(&self, what: &str, entry: &Entry) -> Result<()> {
        match entry {
            Entry::Absent | Entry::Current => Ok(()),
            Entry::Other(_) if self.claim => Ok(()),
            Entry::Other(exe) if self.previous.iter().any(|p| same_path(p, exe)) => Ok(()),
            Entry::Other(exe) => Err(Error::AutostartConflict(format!("{what}: {exe}"))),
            Entry::OtherUser(exe) => Err(Error::AutostartConflict(format!(
                "{what} of another Windows user: {exe}"
            ))),
            Entry::Unknown(why) => Err(incomplete(why)),
        }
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

const RUN: &str = "Run entry";
const TASK: &str = "logon task";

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

/// Makes `mode` the only way MacPadify starts, changing nothing that is right already, and nothing
/// that is not known to be this installation's. An error means an entry may be left behind;
/// calling again finishes the job, except for [`Error::AutostartConflict`], which needs the user. A
/// step that fails does not stop the steps that do not depend on it.
pub fn set_mode(
    e: &mut impl StartupEntries,
    mode: AutostartMode,
    ownership: &Ownership,
) -> Result<()> {
    // Both are read before anything changes.
    let (run, task) = (e.run_value(), e.task());
    match mode {
        AutostartMode::Off => {
            let run = remove_run(e, &run, ownership);
            let task = remove_task(e, &task, ownership);
            worst(run, task)
        }
        AutostartMode::User => {
            if run != Entry::Current {
                ownership.check(RUN, &run)?;
                e.write_run()?;
                if e.run_value() != Entry::Current {
                    return Err(incomplete("the Run entry was not written"));
                }
            }
            remove_task(e, &task, ownership)
        }
        AutostartMode::Elevated => {
            if task != Entry::Current {
                ownership.check(TASK, &task)?;
                e.create_task()?;
                match e.task() {
                    Entry::Current => {}
                    Entry::Unknown(why) => return Err(incomplete(why)),
                    _ => return Err(incomplete("the logon task was not created")),
                }
            }
            remove_run(e, &run, ownership)
        }
    }
}

/// Both results as one. A failure that can be tried again is not hidden by a conflict.
fn worst(a: Result<()>, b: Result<()>) -> Result<()> {
    match (a, b) {
        (Err(Error::AutostartConflict(_)), Err(b)) => Err(b),
        (a, b) => a.and(b),
    }
}

fn remove_run(e: &mut impl StartupEntries, run: &Entry, ownership: &Ownership) -> Result<()> {
    ownership.check(RUN, run)?;
    if *run == Entry::Absent {
        return Ok(());
    }
    e.delete_run()?;
    match e.run_value() {
        Entry::Absent => Ok(()),
        _ => Err(incomplete("the Run entry is still there")),
    }
}

/// Only a verified absence is success. Another user's task does not start MacPadify for this one, so
/// it is as good as none.
fn remove_task(e: &mut impl StartupEntries, task: &Entry, ownership: &Ownership) -> Result<()> {
    if matches!(task, Entry::OtherUser(_)) {
        return Ok(());
    }
    ownership.check(TASK, task)?;
    if *task == Entry::Absent {
        return Ok(());
    }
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

    fn at(exe: &str) -> Entry {
        Entry::Other(exe.into())
    }

    /// Knows that it was registered as `OLD` before.
    fn moved() -> Ownership {
        Ownership {
            previous: vec![OLD.to_uppercase()],
            claim: false,
        }
    }

    fn is_conflict(r: Result<()>) -> bool {
        matches!(r, Err(Error::AutostartConflict(_)))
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

    /// MP-09: a failed query is not permission to delete or replace, even with the user's consent
    /// and although the write would work.
    #[test]
    fn an_unreadable_entry_is_never_changed() {
        let unknown = Entry::Unknown("invalid XML".into());
        for claim in [false, true] {
            let ownership = Ownership { claim, ..moved() };
            for mode in MODES {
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
        let theirs = Entry::OtherUser(OLD.into());
        for want in MODES {
            let mut e = Fake::new(theirs.clone(), Entry::Absent);
            let claim = Ownership {
                claim: true,
                ..moved()
            };
            let done = set_mode(&mut e, want, &claim);
            assert_eq!(e.task, theirs);
            assert_eq!(is_conflict(done), want == AutostartMode::Elevated);
        }
    }

    #[test]
    fn the_user_can_hand_an_entry_over() {
        let claim = Ownership {
            claim: true,
            ..Ownership::default()
        };
        for want in MODES {
            let mut e = Fake::new(at("a.exe"), at("b.exe"));
            set_mode(&mut e, want, &claim).unwrap();
            assert_eq!(mode(&e).unwrap(), want);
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
