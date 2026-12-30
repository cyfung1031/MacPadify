//! Changing the administrator mode (`macpadify --apply-elevation`, WINDOWS_INTEGRATION.md §6).
//!
//! The helper runs elevated. It stops the agent, switches autostart, saves the setting, starts
//! the agent again and checks that the new agent really has the wanted rights. The setting is
//! saved only when autostart was switched.
//!
//! Before the first change the helper notes how MacPadify starts now. When that cannot be read,
//! nothing is changed: the agent is started again and the user is told. What the settings ask for is
//! no substitute, because the two can differ. After a later failure:
//!
//! - turning the mode on: the setting, the autostart entry and the rights the agent had are put back
//!   as they were noted. An agent whose rights could not be read comes back without administrator
//!   rights, and the error says so;
//! - turning it off: once the change is saved it stays, and a normal start is tried again. The agent
//!   is never started with administrator rights here, because the user asked to drop them.
//!
//! An agent that is started counts only once it answered and its rights were read. When none can be
//! started, or its rights are not the wanted ones, the error says what the user can do; `main` shows
//! it.
//!
//! The UAC prompt can be answered with another administrator's account. The helper then runs as that
//! user, for whom the agent, the settings file and the logon task are all different ones, so
//! [`check_user`] refuses before any of the above.
//!
//! With "Launch at login" off there is no logon task: the mode then holds for the agent
//! started here. A later start by hand is a normal one, and the settings window says so.

use std::time::{Duration, Instant};

use mp_config::{Paths, SettingsStore};
use mp_i18n::{t, tf};
use mp_ipc::{read_message, write_message, AgentToUi, Watchdog};
use mp_platform::sid::UserSid;
use mp_platform::{AutostartMode, Platform};

use crate::autostart::Registration;

/// How long the new agent may take to start and answer.
const START_WAIT: Duration = Duration::from_secs(15);
/// How often a start without administrator rights is tried.
const NORMAL_STARTS: u32 = 2;

/// What the switch needs from the system.
pub trait Host {
    /// Whether the agent that runs now is elevated; `None` when none answers.
    fn running_elevated(&mut self) -> Option<bool>;
    /// Asks the running agent to quit and takes its role, so the settings file has one writer.
    fn stop_agent(&mut self) -> Result<(), String>;
    /// How MacPadify starts at sign-in now.
    fn autostart(&mut self) -> Result<AutostartMode, String>;
    /// Makes `mode` the only way MacPadify starts at sign-in.
    fn set_autostart(&mut self, mode: AutostartMode) -> Result<(), String>;
    /// Gives the role back and starts an agent.
    fn start_agent(&mut self, elevated: bool) -> Result<(), String>;
    /// Whether the agent that was just started is elevated; an error when none answers in time.
    fn agent_is_elevated(&mut self) -> Result<bool, String>;
}

/// Exit code of a helper that `check_user` refused, so the agent can tell it from other failures.
pub const EXIT_REFUSED: i32 = 3;

/// Why the helper changed nothing or not everything, from its exit code, for the settings window;
/// `None` when it succeeded. The helper itself has shown the details.
pub fn helper_failure(code: u32) -> Option<String> {
    match i32::try_from(code) {
        Ok(0) => None,
        Ok(EXIT_REFUSED) => Some(
            t("the Windows prompt was not approved with your own Windows account, or Windows did not \
               say with which. Nothing was changed")
            .into(),
        ),
        _ => Some(tf(
            "the helper failed (exit code {})",
            &[&code.to_string()],
        )),
    }
}

/// Whether a maintenance command (`--restore-windows`, `--uninstall`), running as `own`, works on
/// the data of the user at the desktop, `session`. "Run as administrator" with another account does
/// not: the agent, the registry and the entry at sign-in are that account's, while a portable data
/// folder is shared, so the saved Windows originals would go to the wrong account and be deleted.
/// Only a known difference is refused here; the way back to the original settings must not depend on a
/// lookup. When it fails, `system::check_owner` still protects originals that may be another
/// account's. The error is for the user.
pub fn check_session_user(
    own: mp_platform::Result<UserSid>,
    session: mp_platform::Result<UserSid>,
) -> Result<(), String> {
    match (own, session) {
        // A Microsoft account's own name has an alias SID (S-1-11-…), which no token has.
        (Ok(own), Ok(session)) if own != session && !session.is_microsoft_account_alias() => Err(
            t("This command was started with another Windows account than the one that is signed in, \
               so it would work on the wrong settings. Nothing was changed. Run it from your own \
               account; if your account is not an administrator, without \u{201c}Run as \
               administrator\u{201d}.")
            .into(),
        ),
        _ => Ok(()),
    }
}

/// Whether the helper, running as `own`, may work for the agent of the user `agent`. An unknown
/// user is refused too. The error is for the user.
pub fn check_user(agent: &UserSid, own: mp_platform::Result<UserSid>) -> Result<(), String> {
    match own {
        Ok(own) if own == *agent => Ok(()),
        Ok(_) => Err(
            t("the Windows prompt was approved with another Windows account than the one that runs \
               MacPadify. Nothing was changed. This setting works only when Windows elevates your own \
               account: it must be an administrator, and Windows' Administrator protection must be off")
            .into(),
        ),
        Err(e) => Err(tf(
            "Windows did not say which account approved the prompt ({}). Nothing was changed",
            &[&e.to_string()],
        )),
    }
}

fn autostart_for(launch_at_login: bool, admin: bool) -> AutostartMode {
    match (launch_at_login, admin) {
        (false, _) => AutostartMode::Off,
        (true, false) => AutostartMode::User,
        (true, true) => AutostartMode::Elevated,
    }
}

/// Switches to `on`. See the module docs for what is in place after an error.
pub fn switch(host: &mut impl Host, store: &SettingsStore, on: bool) -> Result<(), String> {
    let rights = host.running_elevated();
    host.stop_agent()?;
    let loaded = store.load_checked();
    if !loaded.health.intent_known() {
        // Settings that could not be read are never written over.
        let cause = t("the settings file could not be used").to_owned();
        return Err(run_again(host, on, rights, cause));
    }
    let general = &loaded.settings.general;
    let launch = general.launch_at_login;
    let before = match host.autostart() {
        Ok(mode) => (general.work_with_admin_apps, mode),
        Err(e) => {
            let cause = tf(
                "nothing was changed, because Windows did not say how MacPadify starts at sign-in \
                 ({})",
                &[&e],
            );
            return Err(run_again(host, on, rights, cause));
        }
    };
    let mut cause = match configure(host, store, on, autostart_for(launch, on)) {
        Ok(()) if on => match start(host, true) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // The role was given back to start the agent.
                host.stop_agent()
                    .map_err(|stop| tf("{}, and it does not stop: {}", &[&e, &stop]))?;
                e
            }
        },
        Ok(()) => return start_normal(host),
        Err(e) => e,
    };
    if let Err(e) = configure(host, store, before.0, before.1) {
        log::error!("putting the previous administrator mode back failed: {e}");
        cause = tf(
            "{}. The previous mode could not be put back: {}",
            &[&cause, &e],
        );
    }
    Err(run_again(host, on, rights, cause))
}

/// Starts the agent and checks its rights.
fn start(host: &mut impl Host, elevated: bool) -> Result<(), String> {
    host.start_agent(elevated)?;
    if host.agent_is_elevated()? == elevated {
        return Ok(());
    }
    Err(if elevated {
        t("MacPadify runs without administrator rights")
    } else {
        t("MacPadify runs still with administrator rights")
    }
    .into())
}

/// Starts the agent without administrator rights, more than once if need be. At most one agent runs
/// afterwards: each new try first stops what the one before may have started.
fn start_normal(host: &mut impl Host) -> Result<(), String> {
    let mut result = start(host, false);
    for _ in 1..NORMAL_STARTS {
        let Err(e) = &result else { break };
        log::warn!("starting the agent without administrator rights: {e}; trying again");
        host.stop_agent()?;
        result = start(host, false);
    }
    result.map_err(|e| {
        tf(
            "{}. Quit MacPadify if it runs, then start it again yourself",
            &[&e],
        )
    })
}

/// After the failure `cause`: brings an agent back with the `rights` it had, but never with
/// administrator rights when the user asked to drop them (`on` is false). Returns the message for the
/// user.
fn run_again(host: &mut impl Host, on: bool, rights: Option<bool>, mut cause: String) -> String {
    if on && rights.is_none() {
        cause = tf(
            "{}. The rights MacPadify had are not known, so it starts without administrator rights",
            &[&cause],
        );
    }
    if on && rights == Some(true) {
        match start(host, true) {
            Ok(()) => return cause,
            Err(e) => log::warn!("starting the agent as it was: {e}"),
        }
        if let Err(e) = host.stop_agent() {
            return format!("{cause}. {e}");
        }
    }
    match start_normal(host) {
        Ok(()) => cause,
        Err(e) => format!("{cause}. {e}"),
    }
}

/// Autostart, then the setting.
fn configure(
    host: &mut impl Host,
    store: &SettingsStore,
    admin: bool,
    autostart: AutostartMode,
) -> Result<(), String> {
    host.set_autostart(autostart)?;
    let loaded = store.load_checked();
    if !loaded.health.intent_known() {
        return Err(t("the settings file could not be read").into());
    }
    let mut settings = loaded.settings;
    settings.general.work_with_admin_apps = admin;
    store.save(&settings).map_err(|e| e.to_string())
}

/// The real system.
pub struct RealHost {
    /// Held while this process has the agent role.
    platform: Option<Platform>,
    registration: Registration,
}

impl RealHost {
    /// The system, for the installation with this data folder.
    pub fn new(paths: &Paths) -> Self {
        RealHost {
            platform: None,
            registration: Registration::new(paths),
        }
    }

    fn platform(&mut self) -> Result<&mut Platform, String> {
        self.platform
            .as_mut()
            .ok_or_else(|| "the agent role is not held".into())
    }
}

impl Host for RealHost {
    fn running_elevated(&mut self) -> Option<bool> {
        ask_agent().ok()
    }

    fn stop_agent(&mut self) -> Result<(), String> {
        self.platform = crate::take_over();
        match self.platform {
            Some(_) => Ok(()),
            None => Err(t(
                "the running MacPadify did not stop in time. If MacPadify is not running, start it \
                   again yourself",
            )
            .into()),
        }
    }

    fn autostart(&mut self) -> Result<AutostartMode, String> {
        self.platform()?.autostart.mode().map_err(|e| e.to_string())
    }

    fn set_autostart(&mut self, mode: AutostartMode) -> Result<(), String> {
        let platform = self.platform.as_mut().ok_or("the agent role is not held")?;
        let autostart = platform.autostart.as_mut();
        match self.registration.set_mode(autostart, mode, None) {
            // Someone else's entry that does not keep ours from being right. The agent reports it.
            Err(mp_platform::Error::AutostartConflict(_))
                if autostart.mode().is_ok_and(|now| now == mode) =>
            {
                Ok(())
            }
            result => result.map_err(|e| e.to_string()),
        }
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
                    return Err(tf("the new MacPadify does not answer: {}", &[&e]))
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
    use std::collections::VecDeque;

    /// What becomes of one started agent.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Start {
        /// The process cannot be started.
        Fails,
        /// It starts and never answers.
        Silent,
        /// It runs with these rights, whatever was asked for.
        Gets(bool),
    }
    use Start::*;

    /// Records what happens. `script` decides about the next starts; after it, agents get the
    /// rights they were started with.
    #[derive(Default)]
    struct Fake {
        /// The rights of the running agent.
        running: Option<bool>,
        silent: bool,
        /// `None`: it cannot be read.
        autostart: Option<AutostartMode>,
        /// How many more reads fail.
        unreadable: u32,
        refuse_autostart: Option<AutostartMode>,
        script: VecDeque<Start>,
        starts: Vec<bool>,
        calls: Vec<&'static str>,
    }

    impl Host for Fake {
        fn running_elevated(&mut self) -> Option<bool> {
            self.running
        }
        fn stop_agent(&mut self) -> Result<(), String> {
            self.calls.push("stop");
            self.running = None;
            Ok(())
        }
        fn autostart(&mut self) -> Result<AutostartMode, String> {
            if self.unreadable > 0 {
                self.unreadable -= 1;
                return Err("busy".into());
            }
            self.autostart.ok_or_else(|| "busy".into())
        }
        fn set_autostart(&mut self, mode: AutostartMode) -> Result<(), String> {
            assert_eq!(self.running, None, "one writer at a time");
            self.calls.push("autostart");
            if self.refuse_autostart == Some(mode) {
                return Err("denied".into());
            }
            self.autostart = Some(mode);
            Ok(())
        }
        fn start_agent(&mut self, elevated: bool) -> Result<(), String> {
            assert_eq!(self.running, None, "a single agent");
            self.calls.push("start");
            self.starts.push(elevated);
            let start = self.script.pop_front().unwrap_or(Gets(elevated));
            self.silent = start == Silent;
            self.running = match start {
                Fails => return Err("cannot be started".into()),
                Silent => Some(elevated),
                Gets(rights) => Some(rights),
            };
            Ok(())
        }
        fn agent_is_elevated(&mut self) -> Result<bool, String> {
            self.calls.push("verify");
            self.running
                .filter(|_| !self.silent)
                .ok_or_else(|| "no answer".into())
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

    /// A host whose agent runs with the rights `admin` and the matching autostart entry.
    fn host(launch: bool, admin: bool, script: &[Start]) -> Fake {
        Fake {
            running: Some(admin),
            autostart: Some(autostart_for(launch, admin)),
            script: script.iter().copied().collect(),
            ..Fake::default()
        }
    }

    #[test]
    fn only_the_agents_own_user_may_switch() {
        let sid = |s| UserSid::parse(s).unwrap();
        let agent = sid("S-1-5-21-1-2-3-1001");
        assert_eq!(check_user(&agent, Ok(agent.clone())), Ok(()));

        // Another account of the same machine, also when one SID starts with the other.
        for other in ["S-1-5-21-1-2-3-500", "S-1-5-21-1-2-3-10011", "S-1-5-18"] {
            let e = check_user(&agent, Ok(sid(other))).unwrap_err();
            assert!(e.contains("another Windows account"), "{e}");
            assert!(e.contains("Nothing was changed"), "{e}");
        }
        let unknown = Err(mp_platform::Error::Unsupported("user SID"));
        let e = check_user(&agent, unknown).unwrap_err();
        assert!(e.contains("Nothing was changed"), "{e}");
    }

    #[test]
    fn a_refusal_is_told_from_other_failures() {
        assert_eq!(helper_failure(0), None);
        let refused = helper_failure(EXIT_REFUSED as u32).unwrap();
        assert!(refused.contains("your own Windows account"), "{refused}");
        // A crash code does not fit an i32.
        for code in [1, 2, 70, 0xC000_0005] {
            let e = helper_failure(code).unwrap();
            assert!(e.contains(&code.to_string()), "{e}");
        }
    }

    #[test]
    fn maintenance_is_refused_only_for_a_known_other_user() {
        let sid = |s| Ok(UserSid::parse(s).unwrap());
        let unknown = || Err(mp_platform::Error::Unsupported("user SID"));
        let (me, admin) = ("S-1-5-21-1-2-3-1001", "S-1-5-21-1-2-3-500");
        assert_eq!(check_session_user(sid(me), sid(me)), Ok(()));
        let e = check_session_user(sid(admin), sid(me)).unwrap_err();
        assert!(e.contains("Nothing was changed"), "{e}");

        assert_eq!(check_session_user(unknown(), sid(me)), Ok(()));
        assert_eq!(check_session_user(sid(me), unknown()), Ok(()));
        let alias = "S-1-11-96-3623454863-58364-18864-1-2-3-4";
        assert_eq!(check_session_user(sid(me), sid(alias)), Ok(()));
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
            let mut host = host(launch, !on, &[]);
            switch(&mut host, &store, on).unwrap();
            assert_eq!(saved(&store), on);
            assert_eq!(host.autostart, Some(autostart));
            assert_eq!((host.running, host.starts), (Some(on), vec![on]));
            assert_eq!(host.calls, ["stop", "autostart", "start", "verify"]);
        }
    }

    /// MP-08: turning the mode off survives one failed start, of any kind, and never starts an
    /// agent with administrator rights.
    #[test]
    fn a_failed_normal_start_is_tried_again() {
        for launch in [true, false] {
            for failure in [Fails, Silent, Gets(true)] {
                let store = store("elevate-off-retry", launch, true);
                let mut host = host(launch, true, &[failure]);
                switch(&mut host, &store, false).unwrap();
                assert!(!saved(&store));
                assert_eq!(host.autostart, Some(autostart_for(launch, false)));
                assert_eq!((host.running, host.silent), (Some(false), false));
                assert_eq!(host.starts, [false, false], "{failure:?}");
            }
        }
    }

    /// MP-08: the mode stays off when no start works; the error says what is wrong and what to do.
    #[test]
    fn when_every_normal_start_fails_the_user_is_told() {
        for (failure, running, words) in [
            (Fails, None, "cannot be started"),
            (Gets(true), Some(true), "still with administrator rights"),
        ] {
            let store = store("elevate-off-fail", true, true);
            let mut host = host(true, true, &[failure; 9]);
            let e = switch(&mut host, &store, false).unwrap_err();
            assert!(
                e.contains(words) && e.contains("start it again yourself"),
                "{e}"
            );
            assert!(!saved(&store));
            assert_eq!(host.running, running, "at most one agent");
            assert_eq!(host.starts, [false, false], "bounded, and never elevated");
        }
    }

    /// MP-08: a failed change to "on" puts back what was there, not what "off" would be: here a
    /// second try after the mode was saved but never in effect.
    #[test]
    fn turning_on_rolls_back_to_the_actual_state() {
        for failure in [Fails, Silent, Gets(false)] {
            for (admin, autostart, rights) in [
                (false, AutostartMode::User, false),
                (true, AutostartMode::User, false),
                (true, AutostartMode::Elevated, false),
                (false, AutostartMode::User, true),
            ] {
                let store = store("elevate-rollback", true, admin);
                let mut host = Fake {
                    running: Some(rights),
                    autostart: Some(autostart),
                    script: [failure].into(),
                    ..Fake::default()
                };
                assert!(switch(&mut host, &store, true).is_err());
                assert_eq!(saved(&store), admin);
                assert_eq!(host.autostart, Some(autostart));
                assert_eq!((host.running, host.silent), (Some(rights), false));
                assert_eq!(host.starts, [true, rights]);
            }
        }
    }

    /// MP-08: how MacPadify starts cannot be read, for good or once. The saved preference says
    /// something else than what is there, so it must not stand in: nothing is changed, and the agent
    /// comes back.
    #[test]
    fn an_unknown_startup_mode_is_not_an_undo_snapshot() {
        for on in [true, false] {
            for actual in [None, Some(AutostartMode::Off)] {
                let store = store("unknown-startup", true, !on);
                let before = std::fs::read(store.path()).unwrap();
                let mut h = host(true, !on, &[]);
                h.autostart = actual;
                h.unreadable = 1;
                let e = switch(&mut h, &store, on).unwrap_err();
                assert!(
                    e.contains("nothing was changed") && e.contains("busy"),
                    "{e}"
                );
                assert_eq!(h.autostart, actual);
                assert!(!h.calls.contains(&"autostart"), "no write");
                assert_eq!(std::fs::read(store.path()).unwrap(), before);
                assert_eq!(
                    (h.running, h.starts.as_slice()),
                    (Some(false), &[false][..])
                );

                // Asked again, with an answer and a failed launch: back to what was really there.
                if let (true, Some(actual)) = (on, actual) {
                    h.script = [Fails].into();
                    h.starts = Vec::new();
                    assert!(switch(&mut h, &store, on).is_err());
                    assert_eq!(h.autostart, Some(actual), "not what the setting implies");
                    assert_eq!(h.starts, [true, false]);
                }
            }
        }
    }

    /// MP-08: rights that could not be read are not claimed to be restored.
    #[test]
    fn unknown_rights_come_back_as_a_normal_start_and_are_mentioned() {
        let store = store("unknown-rights", true, false);
        let mut h = host(true, false, &[Fails]);
        h.running = None;
        let e = switch(&mut h, &store, true).unwrap_err();
        assert!(e.contains("rights MacPadify had are not known"), "{e}");
        assert_eq!((h.running, h.starts), (Some(false), vec![true, false]));
    }

    #[test]
    fn a_refused_entry_leaves_the_old_mode_and_a_running_agent() {
        for on in [true, false] {
            let store = store("elevate-refused", true, !on);
            let mut host = host(true, !on, &[]);
            host.refuse_autostart = Some(autostart_for(true, on));
            let e = switch(&mut host, &store, on).unwrap_err();
            assert_eq!(e, "denied");
            assert_eq!(saved(&store), !on, "the setting tells the truth");
            assert_eq!(host.autostart, Some(autostart_for(true, !on)));
            // Without the rights the user wanted to drop; the window says that they are missing.
            assert_eq!((host.running, host.starts), (Some(false), vec![false]));
        }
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
