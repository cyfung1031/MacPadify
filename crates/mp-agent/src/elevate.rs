//! Changing the administrator mode (`macpadify --apply-elevation`, WINDOWS_INTEGRATION.md §6).
//!
//! The helper runs elevated. It stops the agent, switches autostart, saves the setting, starts
//! the agent again and checks that the new agent really has the wanted rights. The setting is
//! saved only when autostart was switched, and everything is put back when a step fails, so the
//! settings window (which shows what the running agent says) never claims a mode that is not real.
//!
//! With "Launch at login" off there is no logon task: the mode then holds for the agent
//! started here. A later start by hand is a normal one, and the settings window says so.

use std::time::{Duration, Instant};

use mp_config::SettingsStore;
use mp_ipc::{read_message, write_message, AgentToUi, Watchdog};
use mp_platform::{AutostartMode, Platform};

/// How long the new agent may take to start and answer.
const START_WAIT: Duration = Duration::from_secs(15);

/// What the switch needs from the system.
pub trait Host {
    /// Asks the running agent to quit and takes its role, so the settings file has one writer.
    fn stop_agent(&mut self) -> Result<(), String>;
    /// Makes `mode` the only way MacPadify starts at sign-in.
    fn set_autostart(&mut self, mode: AutostartMode) -> Result<(), String>;
    /// Gives the role back and starts an agent.
    fn start_agent(&mut self, elevated: bool) -> Result<(), String>;
    /// Whether the agent that runs now is elevated; an error when none answers in time.
    fn agent_is_elevated(&mut self) -> Result<bool, String>;
}

fn autostart_for(launch_at_login: bool, admin: bool) -> AutostartMode {
    match (launch_at_login, admin) {
        (false, _) => AutostartMode::Off,
        (true, false) => AutostartMode::User,
        (true, true) => AutostartMode::Elevated,
    }
}

/// Switches to `on`. After an error the previous mode is in place and an agent was started again,
/// unless the running one would not stop (then nothing changed).
pub fn switch(host: &mut impl Host, store: &SettingsStore, on: bool) -> Result<(), String> {
    host.stop_agent()?;
    let before = store.load_checked().settings.general.work_with_admin_apps;
    if let Err(e) = configure(host, store, on) {
        undo(host, store, before);
        host.start_agent(before)
            .unwrap_or_else(|e| log::error!("starting the agent again failed: {e}"));
        return Err(e);
    }
    let verified = host
        .start_agent(on)
        .and_then(|()| match host.agent_is_elevated()? {
            now if now == on => Ok(()),
            _ => Err(format!(
                "the new agent runs {} administrator rights",
                if on { "without" } else { "with" }
            )),
        });
    let Err(e) = verified else {
        return Ok(());
    };
    // Turning the mode off is safe to keep; a mode that was asked for but is not real is not.
    if on {
        match host.stop_agent() {
            Ok(()) => {
                undo(host, store, false);
                host.start_agent(false)
                    .unwrap_or_else(|e| log::error!("starting the agent again failed: {e}"));
            }
            Err(stop) => log::error!("the new agent did not stop: {stop}"),
        }
    }
    Err(e)
}

fn undo(host: &mut impl Host, store: &SettingsStore, admin: bool) {
    if let Err(e) = configure(host, store, admin) {
        log::error!("putting the previous administrator mode back failed: {e}");
    }
}

/// Autostart, then the setting. Settings that could not be read are never written over.
fn configure(host: &mut impl Host, store: &SettingsStore, admin: bool) -> Result<(), String> {
    let loaded = store.load_checked();
    if !loaded.health.intent_known() {
        return Err("the settings file could not be used".into());
    }
    let mut settings = loaded.settings;
    host.set_autostart(autostart_for(settings.general.launch_at_login, admin))?;
    settings.general.work_with_admin_apps = admin;
    store.save(&settings).map_err(|e| e.to_string())
}

/// The real system.
#[derive(Default)]
pub struct RealHost {
    /// Held while this process has the agent role.
    platform: Option<Platform>,
}

impl Host for RealHost {
    fn stop_agent(&mut self) -> Result<(), String> {
        self.platform = crate::take_over();
        match self.platform {
            Some(_) => Ok(()),
            None => Err("the running agent did not stop".into()),
        }
    }

    fn set_autostart(&mut self, mode: AutostartMode) -> Result<(), String> {
        let platform = self.platform.as_mut().ok_or("the agent role is not held")?;
        platform.autostart.set_mode(mode).map_err(|e| e.to_string())
    }

    fn start_agent(&mut self, elevated: bool) -> Result<(), String> {
        // The new agent claims the role, so it must be free.
        self.platform = None;
        mp_platform::launch_agent(elevated).map_err(|e| e.to_string())
    }

    fn agent_is_elevated(&mut self) -> Result<bool, String> {
        let deadline = Instant::now() + START_WAIT;
        loop {
            match ask_agent() {
                Ok(elevated) => return Ok(elevated),
                Err(e) if Instant::now() >= deadline => {
                    return Err(format!("the new agent does not answer: {e}"))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(250)),
            }
        }
    }
}

/// Reads the `Welcome` of the running agent.
fn ask_agent() -> Result<bool, String> {
    let name = mp_platform::ipc::endpoint_name();
    let mut stream = mp_platform::ipc::connect(&name).map_err(|e| e.to_string())?;
    let shutter = stream.try_clone_box().map_err(|e| e.to_string())?;
    let _watchdog = Watchdog::arm(Duration::from_secs(3), move || {
        let _ = shutter.shutdown();
    })
    .map_err(|e| e.to_string())?;
    write_message(&mut stream, &crate::launcher_hello()).map_err(|e| e.to_string())?;
    match read_message::<AgentToUi>(&mut stream) {
        Ok(Some(AgentToUi::Welcome { state, .. })) => Ok(state.status.elevated),
        Ok(other) => Err(format!("unexpected answer {other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::scratch_paths;
    use mp_config::{LoadHealth, Settings};

    /// Records what happens; `rights` decides what the next started agents get.
    #[derive(Default)]
    struct Fake {
        running: Option<bool>,
        autostart: Option<AutostartMode>,
        refuse_autostart: Option<AutostartMode>,
        /// Started agents never get administrator rights.
        no_rights: bool,
        starts: Vec<bool>,
    }

    impl Host for Fake {
        fn stop_agent(&mut self) -> Result<(), String> {
            self.running = None;
            Ok(())
        }
        fn set_autostart(&mut self, mode: AutostartMode) -> Result<(), String> {
            assert_eq!(self.running, None, "one writer at a time");
            if self.refuse_autostart == Some(mode) {
                return Err("denied".into());
            }
            self.autostart = Some(mode);
            Ok(())
        }
        fn start_agent(&mut self, elevated: bool) -> Result<(), String> {
            assert_eq!(self.running, None, "a single agent");
            self.running = Some(elevated && !self.no_rights);
            self.starts.push(elevated);
            Ok(())
        }
        fn agent_is_elevated(&mut self) -> Result<bool, String> {
            self.running.ok_or_else(|| "no agent".into())
        }
    }

    fn store(name: &str, launch: bool, admin: bool) -> SettingsStore {
        let store = SettingsStore::new(scratch_paths(name).settings());
        let mut s = Settings::default();
        s.general.launch_at_login = launch;
        s.general.work_with_admin_apps = admin;
        store.save(&s).unwrap();
        store
    }

    fn saved(store: &SettingsStore) -> bool {
        store.load().0.general.work_with_admin_apps
    }

    /// MP-08: on and off, with and without launch at login.
    #[test]
    fn the_mode_is_saved_and_the_new_agent_has_the_rights() {
        for (launch, on, autostart) in [
            (true, true, AutostartMode::Elevated),
            (true, false, AutostartMode::User),
            (false, true, AutostartMode::Off),
            (false, false, AutostartMode::Off),
        ] {
            let store = store("elevate", launch, !on);
            let mut host = Fake {
                running: Some(!on),
                ..Fake::default()
            };
            switch(&mut host, &store, on).unwrap();
            assert_eq!(saved(&store), on);
            assert_eq!(host.autostart, Some(autostart));
            assert_eq!((host.running, host.starts), (Some(on), vec![on]));
        }
    }

    #[test]
    fn a_refused_task_leaves_the_old_mode_and_a_running_agent() {
        let store = store("elevate-refused", true, false);
        let mut host = Fake {
            running: Some(false),
            refuse_autostart: Some(AutostartMode::Elevated),
            ..Fake::default()
        };
        assert!(switch(&mut host, &store, true).is_err());
        assert!(!saved(&store));
        assert_eq!(host.running, Some(false));
        assert_eq!(host.autostart, Some(AutostartMode::User));
    }

    #[test]
    fn an_agent_without_the_rights_rolls_the_mode_back() {
        let store = store("elevate-norights", true, false);
        let mut host = Fake {
            running: Some(false),
            no_rights: true,
            ..Fake::default()
        };
        assert!(switch(&mut host, &store, true).is_err());
        assert!(!saved(&store), "the setting tells the truth");
        assert_eq!(host.autostart, Some(AutostartMode::User));
        assert_eq!(
            (host.running, host.starts),
            (Some(false), vec![true, false])
        );
    }

    #[test]
    fn unreadable_settings_are_not_replaced() {
        let store = store("elevate-newer", true, false);
        std::fs::write(store.path(), "version = 99\n").unwrap();
        let mut host = Fake::default();
        assert!(switch(&mut host, &store, true).is_err());
        assert_eq!(store.load_checked().health, LoadHealth::Newer);
        assert_eq!(host.autostart, None);
        assert_eq!(host.running, Some(false));
    }
}
