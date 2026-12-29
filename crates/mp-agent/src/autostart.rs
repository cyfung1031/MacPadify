//! Which entries at sign-in are this installation's (WINDOWS_INTEGRATION.md §6).
//!
//! The data folder keeps the executables that were registered from it (`autostart.toml`). It moves
//! with a portable app, so a copy that was moved recognizes, and repairs, the entry of its old
//! place, while the entry of anything else is left alone (`mp_platform::startup`).

use std::path::PathBuf;

use mp_config::{atomic_write, Paths};
use mp_platform::startup::{same_path, Conflict, Ownership};
use mp_platform::{Autostart, AutostartMode};
use toml::{Table, Value};

/// The version of `autostart.toml`, which holds `version` and `executables`.
const VERSION: i64 = 1;

/// The executables in the text of an `autostart.toml`. All or nothing.
fn parse(text: &str) -> Result<Vec<String>, String> {
    let table: Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    if table.get("version") != Some(&Value::Integer(VERSION)) {
        return Err("unknown version".into());
    }
    let list = table.get("executables").and_then(Value::as_array);
    list.and_then(|l| l.iter().map(|v| v.as_str().map(str::to_owned)).collect())
        .ok_or_else(|| "no list of executables".into())
}

/// Changes autostart and keeps the record of what was registered.
pub struct Registration {
    path: PathBuf,
    /// This executable; `None` when it cannot be told, and then nothing is recorded.
    exe: Option<String>,
}

impl Registration {
    /// The registration of the installation whose data folder is `paths`.
    pub fn new(paths: &Paths) -> Self {
        Registration {
            path: paths.autostart_record(),
            exe: std::env::current_exe()
                .ok()
                .map(|exe| exe.to_string_lossy().into_owned()),
        }
    }

    /// `Autostart::set_mode`, for this installation's entries only, and for the one entry of
    /// someone else that the user approved to change.
    pub fn set_mode(
        &self,
        autostart: &mut dyn Autostart,
        mode: AutostartMode,
        approved: Option<Conflict>,
    ) -> mp_platform::Result<()> {
        let previous = self.load();
        let wanted: Vec<String> = match (mode, &self.exe) {
            (AutostartMode::Off, _) | (_, None) => Vec::new(),
            (_, Some(exe)) => vec![exe.clone()],
        };
        // Recorded before it is registered, so no entry of ours is ever unknown to us.
        let new: Vec<_> = wanted
            .iter()
            .filter(|w| !previous.iter().any(|p| same_path(p, w)))
            .collect();
        if !new.is_empty() {
            self.save(previous.iter().chain(new).cloned().collect());
        }
        let ownership = Ownership { previous, approved };
        autostart.set_mode(mode, &ownership)?;
        // Every earlier entry is verified to be gone.
        if ownership.previous != wanted {
            self.save(wanted);
        }
        Ok(())
    }

    /// Whether a logon task of this installation is there, also one from before it was moved.
    pub fn owns_task(&self, autostart: &dyn Autostart) -> mp_platform::Result<bool> {
        autostart.owns_task(&Ownership {
            previous: self.load(),
            approved: None,
        })
    }

    /// A record that cannot be read proves nothing: entries of other executables then stay until
    /// the user decides.
    fn load(&self) -> Vec<String> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                log::warn!("{}: {e}", self.path.display());
                return Vec::new();
            }
        };
        parse(&text).unwrap_or_else(|e| {
            log::warn!("{}: {e}", self.path.display());
            Vec::new()
        })
    }

    /// Best effort: without a record MacPadify still starts, but a copy moved later has to ask.
    fn save(&self, executables: Vec<String>) {
        let result = if executables.is_empty() {
            match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            let mut table = Table::new();
            table.insert("version".into(), Value::Integer(VERSION));
            table.insert("executables".into(), executables.into());
            atomic_write(&self.path, table.to_string().as_bytes())
        };
        if let Err(e) = result {
            log::warn!("{}: {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_platform::startup::{Foreign, Slot};
    use mp_platform::Error;

    /// Records the ownership it is asked with, and fails the next call when told to.
    #[derive(Default)]
    struct Fake {
        asked: Vec<Ownership>,
        on_disk: Vec<Vec<String>>,
        record: PathBuf,
        conflict: bool,
    }

    impl Autostart for Fake {
        fn mode(&self) -> mp_platform::Result<AutostartMode> {
            Ok(AutostartMode::Off)
        }
        fn owns_task(&self, _: &Ownership) -> mp_platform::Result<bool> {
            Ok(false)
        }
        fn set_mode(&mut self, _: AutostartMode, o: &Ownership) -> mp_platform::Result<()> {
            self.asked.push(o.clone());
            let text = std::fs::read_to_string(&self.record).unwrap_or_default();
            self.on_disk.push(parse(&text).unwrap_or_default());
            if self.conflict {
                return Err(Error::AutostartConflict(Box::new(conflict())));
            }
            Ok(())
        }
    }

    fn conflict() -> Conflict {
        Conflict {
            slot: Slot::Run,
            entry: Foreign {
                exe: "x".into(),
                command: "x".into(),
                definition: "x".into(),
            },
            other_user: false,
            mode: AutostartMode::User,
        }
    }

    /// MP-09: the app is registered, moved with its data folder, registered again and removed.
    #[test]
    fn a_moved_installation_knows_its_old_entry() {
        let paths = crate::system::scratch_paths("autostart-record");
        let at = |exe: &str| Registration {
            exe: Some(exe.into()),
            ..Registration::new(&paths)
        };
        let mut fake = Fake {
            record: paths.autostart_record(),
            ..Fake::default()
        };
        at("A")
            .set_mode(&mut fake, AutostartMode::User, None)
            .unwrap();
        assert_eq!(fake.asked[0], Ownership::default(), "nothing is known yet");
        assert_eq!(fake.on_disk[0], ["A"], "recorded before it is registered");

        // Moved to B, and the first try fails: both places may have an entry.
        fake.conflict = true;
        assert!(at("B")
            .set_mode(&mut fake, AutostartMode::Elevated, None)
            .is_err());
        assert_eq!(fake.asked[1].previous, ["A"]);
        assert_eq!(at("B").load(), ["A", "B"]);
        fake.conflict = false;
        at("B")
            .set_mode(&mut fake, AutostartMode::User, Some(conflict()))
            .unwrap();
        assert_eq!(fake.asked[2].approved, Some(conflict()));
        assert_eq!(at("B").load(), ["B"], "A's entry is gone for certain");

        at("b")
            .set_mode(&mut fake, AutostartMode::Off, None)
            .unwrap();
        assert!(!paths.autostart_record().exists());
    }

    #[test]
    fn a_damaged_record_proves_nothing() {
        let paths = crate::system::scratch_paths("autostart-damaged");
        std::fs::create_dir_all(&paths.root).unwrap();
        for text in [
            "executables = [",
            "version = 9\nexecutables = [\"A\"]\n",
            "version = 1\nexecutables = [\"A\", 2]\n",
        ] {
            std::fs::write(paths.autostart_record(), text).unwrap();
            assert!(Registration::new(&paths).load().is_empty(), "{text:?}");
        }
    }
}
