//! Start at sign-in: which entries exist and how to reach the wanted mode. Portable: the Windows
//! part (`windows/autostart.rs`) supplies the `Run` value and the logon task.
//!
//! Exactly one entry may start MacPadify. Every change is verified by reading back, and a query
//! that fails is never taken for "no entry": then the change is reported as incomplete.

use crate::{AutostartMode, Error, Result};

/// What is known about the elevated logon task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    /// There certainly is no task.
    Absent,
    /// The task exists; `true` when it starts this executable.
    Present {
        /// It starts this executable, not one that was moved or another copy.
        ours: bool,
    },
    /// The query failed or its answer could not be read.
    Unknown(String),
}

/// The two places an entry can be.
pub trait StartupEntries {
    /// The logon task.
    fn task(&self) -> TaskState;
    /// Creates or replaces the logon task for this executable (needs elevation).
    fn create_task(&mut self) -> Result<()>;
    /// Deletes the logon task (needs elevation).
    fn delete_task(&mut self) -> Result<()>;
    /// The `Run` value: `None` when absent, else whether it starts this executable.
    fn run_value(&self) -> Result<Option<bool>>;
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
        TaskState::Present { ours: true } => return Ok(AutostartMode::Elevated),
        TaskState::Unknown(why) => return Err(incomplete(why)),
        TaskState::Absent | TaskState::Present { ours: false } => {}
    }
    Ok(match e.run_value()? {
        Some(true) => AutostartMode::User,
        _ => AutostartMode::Off,
    })
}

/// Makes `mode` the only way MacPadify starts, changing nothing that is right already. An error
/// means an entry may be left behind; calling again finishes the job. A step that fails does not
/// stop the steps that do not depend on it.
pub fn set_mode(e: &mut impl StartupEntries, mode: AutostartMode) -> Result<()> {
    match mode {
        AutostartMode::Off => {
            let run = remove_run(e);
            let task = remove_task(e);
            run.and(task)
        }
        AutostartMode::User => {
            if e.run_value()? != Some(true) {
                e.write_run()?;
                if e.run_value()? != Some(true) {
                    return Err(incomplete("the Run entry was not written"));
                }
            }
            remove_task(e)
        }
        AutostartMode::Elevated => {
            if e.task() != (TaskState::Present { ours: true }) {
                e.create_task()?;
                match e.task() {
                    TaskState::Present { ours: true } => {}
                    TaskState::Unknown(why) => return Err(incomplete(why)),
                    _ => return Err(incomplete("the logon task was not created")),
                }
            }
            remove_run(e)
        }
    }
}

fn remove_run(e: &mut impl StartupEntries) -> Result<()> {
    if e.run_value()?.is_none() {
        return Ok(());
    }
    e.delete_run()?;
    match e.run_value()? {
        None => Ok(()),
        Some(_) => Err(incomplete("the Run entry is still there")),
    }
}

/// Only a verified absence is success. A task that cannot be queried is still asked to go, since
/// deleting may be allowed where reading is not.
fn remove_task(e: &mut impl StartupEntries) -> Result<()> {
    if e.task() == TaskState::Absent {
        return Ok(());
    }
    let deleted = e.delete_task();
    match e.task() {
        TaskState::Absent => Ok(()),
        TaskState::Present { .. } => Err(deleted
            .err()
            .unwrap_or_else(|| incomplete("the logon task is still there"))),
        TaskState::Unknown(why) => Err(deleted.err().unwrap_or_else(|| incomplete(why))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        task: TaskState,
        run: Option<bool>,
        deny_delete: bool,
        writes: u32,
    }

    impl Fake {
        fn new(task: TaskState, run: Option<bool>) -> Self {
            Fake {
                task,
                run,
                deny_delete: false,
                writes: 0,
            }
        }
    }

    const OURS: TaskState = TaskState::Present { ours: true };
    const OTHER: TaskState = TaskState::Present { ours: false };

    impl StartupEntries for Fake {
        fn task(&self) -> TaskState {
            self.task.clone()
        }
        fn create_task(&mut self) -> Result<()> {
            self.writes += 1;
            self.task = OURS;
            Ok(())
        }
        fn delete_task(&mut self) -> Result<()> {
            self.writes += 1;
            if self.deny_delete {
                return Err(incomplete("access denied"));
            }
            self.task = TaskState::Absent;
            Ok(())
        }
        fn run_value(&self) -> Result<Option<bool>> {
            Ok(self.run)
        }
        fn write_run(&mut self) -> Result<()> {
            self.writes += 1;
            self.run = Some(true);
            Ok(())
        }
        fn delete_run(&mut self) -> Result<()> {
            self.writes += 1;
            self.run = None;
            Ok(())
        }
    }

    /// MP-09: only a verified absence counts as removed.
    #[test]
    fn off_succeeds_only_when_both_entries_are_verified_gone() {
        for task in [TaskState::Absent, OURS, OTHER] {
            let mut e = Fake::new(task, Some(true));
            set_mode(&mut e, AutostartMode::Off).unwrap();
            assert_eq!((e.task, e.run), (TaskState::Absent, None));
        }

        let mut denied = Fake::new(OURS, Some(true));
        denied.deny_delete = true;
        let err = set_mode(&mut denied, AutostartMode::Off).unwrap_err();
        assert!(err.to_string().contains("access denied"));
        assert_eq!(denied.run, None, "the Run entry still goes");

        let mut unreadable = Fake::new(TaskState::Unknown("malformed XML".into()), None);
        unreadable.deny_delete = true;
        assert!(set_mode(&mut unreadable, AutostartMode::Off).is_err());
        assert!(mode(&unreadable).is_err(), "unknown is not Off");
    }

    #[test]
    fn user_mode_leaves_exactly_one_entry_or_says_so() {
        let mut e = Fake::new(OTHER, Some(false));
        set_mode(&mut e, AutostartMode::User).unwrap();
        assert_eq!((&e.task, e.run), (&TaskState::Absent, Some(true)));
        assert_eq!(mode(&e).unwrap(), AutostartMode::User);

        let mut stuck = Fake::new(OURS, None);
        stuck.deny_delete = true;
        assert!(set_mode(&mut stuck, AutostartMode::User).is_err());
        assert_eq!(stuck.run, Some(true), "MacPadify still starts");
    }

    #[test]
    fn the_right_state_is_left_alone() {
        for (task, run, want) in [
            (TaskState::Absent, None, AutostartMode::Off),
            (TaskState::Absent, Some(true), AutostartMode::User),
            (OURS, None, AutostartMode::Elevated),
        ] {
            let mut e = Fake::new(task, run);
            set_mode(&mut e, want).unwrap();
            assert_eq!(e.writes, 0, "{want:?}");
        }
        let mut both = Fake::new(OURS, Some(true));
        set_mode(&mut both, AutostartMode::Elevated).unwrap();
        assert_eq!(both.run, None);
    }
}
