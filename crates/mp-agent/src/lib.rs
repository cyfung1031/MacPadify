//! Agent mode of `macpadify.exe` — ARCHITECTURE.md §2. Entry points are called by
//! `crates/macpadify/src/main.rs`, which parses the command line.

#![warn(missing_docs)]

mod activate;
mod app;
mod autostart;
mod elevate;
mod engine_thread;
mod handover;
mod ipc_server;
mod msg;
mod ownership;
mod recorder;
mod session;
mod system;

use std::time::{Duration, Instant};

use mp_config::{LogLevel, Paths, SecondaryClick, Settings};
use mp_i18n::{t, tf, Lang};
use mp_ipc::{write_message, UiToAgent};
use mp_platform::mock::MockOptions;
use mp_platform::sid::UserSid;
use mp_platform::{Autostart, AutostartMode, InstanceRole, SuppressPolicy, SystemTouchpad};

use autostart::Registration;

/// How `run` starts the agent.
pub struct AgentOptions {
    /// Mock platform options (`--mock`, `--script`, `--loop`).
    pub mock: MockOptions,
    /// Open the settings window once running (plain double-click start); autostart passes false.
    pub open_settings: bool,
    /// Restarted after a crash: wait for the dying instance to release the mutex.
    pub wait_for_previous: bool,
}

/// Run the agent until Quit / sign-out. Returns the process exit code.
pub fn run(opts: AgentOptions, paths: Paths) -> i32 {
    mp_platform::perf::init_process();
    if opts.mock.force_mock {
        mp_platform::ipc::use_mock_endpoint();
    }
    log::info!(
        "MacPadify {} data folder {} (portable: {})",
        env!("CARGO_PKG_VERSION"),
        paths.root.display(),
        paths.portable
    );
    let mut platform = mp_platform::current(&opts.mock);
    let wait = if opts.wait_for_previous {
        Duration::from_secs(5)
    } else {
        Duration::ZERO
    };
    match claim(platform.instance.as_mut(), wait) {
        Ok(InstanceRole::Primary) => {}
        Ok(InstanceRole::Secondary) => {
            // WINDOWS_INTEGRATION.md §7: the running agent shows its window instead.
            if opts.open_settings {
                // This launch is what the user just started, so it may hand the foreground on
                // to the window the agent focuses or starts.
                mp_platform::allow_foreground_handoff();
                send_to_running_agent(UiToAgent::OpenSettings);
            }
            return 0;
        }
        Err(e) => {
            log::error!("{e}");
            return 1;
        }
    }
    let mock = opts.mock.force_mock || ALWAYS_MOCK;
    if !mock {
        start_guard();
    }
    let recovery = recovery_paths(&paths, mock);
    match app::App::start(platform, paths, &recovery) {
        Ok((mut app, rx)) => {
            if opts.open_settings {
                app.open_settings();
            }
            app.run(rx);
            0
        }
        Err(e) => {
            log::error!("agent failed to start: {e}");
            1
        }
    }
}

/// Starts the process that steps in when this one is killed ([`guard`]).
fn start_guard() {
    let started = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .arg(format!("--guard={}", std::process::id()))
            .spawn()
    });
    if let Err(e) = started {
        log::error!(
            "no guard: if MacPadify is killed, Windows' touchpad settings stay changed: {e}"
        );
    }
}

/// How long an agent that crashed has to come back before its guard steps in.
const GUARD_WAIT: Duration = Duration::from_secs(2);

/// `macpadify --guard`: waits for the agent `pid`. One that was killed, or crashed for good, leaves
/// scrolling or clicks that nobody does, so Windows gets its touchpad settings back. The next start
/// takes them over again.
pub fn guard(pid: u32, paths: &Paths) -> Result<(), String> {
    let mut platform = mp_platform::current(&MockOptions::default());
    guard_with(
        || mp_platform::wait_for_process(pid),
        platform.instance.as_mut(),
        platform.system_touchpad.as_mut(),
        paths,
        GUARD_WAIT,
    )
}

fn guard_with(
    ended: impl FnOnce() -> mp_platform::Result<u32>,
    instance: &mut dyn mp_platform::SingleInstance,
    touchpad: &mut dyn SystemTouchpad,
    paths: &Paths,
    wait: Duration,
) -> Result<(), String> {
    match ended() {
        Ok(0) => return Ok(()),
        Ok(code) => log::warn!("MacPadify ended with exit code {code:#x}"),
        // Gone already, or not to be watched: whether an agent runs decides.
        Err(e) => log::warn!("cannot watch MacPadify: {e}"),
    }
    std::thread::sleep(wait);
    match instance.claim() {
        Ok(InstanceRole::Primary) => {}
        Ok(InstanceRole::Secondary) => return Ok(()),
        Err(e) => return Err(e.to_string()),
    }
    check_originals_owner(paths)?;
    let mut originals = system::Originals::load(&recovery_paths(paths, ALWAYS_MOCK));
    let restored = originals.restore(touchpad);
    restored.map_err(|e| restore_failure_message(&e, originals.restore_retry_hint()))?;
    log::info!("Windows' touchpad settings are back");
    Ok(())
}

/// Without Windows there is only the mock platform, with or without `--mock`.
const ALWAYS_MOCK: bool = cfg!(not(windows));

/// Where the original Windows settings are saved. A mock run changes and restores a touchpad that
/// exists only in memory, so it gets a folder of its own: in the shared one it would delete the
/// real originals after "restoring" them, or leave invented ones for the next real run.
fn recovery_paths(paths: &Paths, mock: bool) -> Paths {
    let mut recovery = paths.clone();
    if mock {
        recovery.root.push("mock");
    }
    recovery
}

/// Claim the agent role, retrying for up to `wait` while another instance holds it.
fn claim(
    instance: &mut dyn mp_platform::SingleInstance,
    wait: Duration,
) -> mp_platform::Result<InstanceRole> {
    let deadline = Instant::now() + wait;
    loop {
        match instance.claim()? {
            InstanceRole::Secondary if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200))
            }
            role => return Ok(role),
        }
    }
}

/// Why a maintenance command could not take the agent role. The log has the details.
fn not_stopped() -> String {
    t("the running MacPadify could not be stopped; quit it and try again").into()
}

/// Sets the language of the messages: the one in the settings, or without `paths`, the one Windows
/// uses. The agent does this itself.
pub fn use_language(paths: Option<&Paths>) {
    let setting = paths.and_then(|p| mp_config::SettingsStore::new(p.settings()).peek_language());
    let setting = setting.as_deref().unwrap_or("system");
    mp_i18n::set_language(Lang::resolve(setting, &mp_platform::ui_language()));
}

/// `macpadify --restore-windows`: stop a running agent, put Windows touchpad settings back. An
/// error is the text for the user, also for the functions below.
pub fn restore_windows(paths: &Paths) -> Result<(), String> {
    let mut platform = take_over().ok_or_else(not_stopped)?;
    let mut originals = system::Originals::load(&recovery_paths(paths, ALWAYS_MOCK));
    let restored = originals.restore(platform.system_touchpad.as_mut());
    restored.map_err(|e| restore_failure_message(&e, originals.restore_retry_hint()))
}

/// `macpadify --uninstall`: the portable app's uninstaller. Removes autostart and the elevated
/// logon task and restores Windows settings; the user then deletes the exe (and data folder).
pub fn uninstall(paths: &Paths) -> Result<(), String> {
    let mut platform = take_over().ok_or_else(not_stopped)?;
    let recovery = recovery_paths(paths, ALWAYS_MOCK);
    // Asked now: the agent that was just stopped may have restored them.
    let access = originals_access(&recovery);
    remove_from_account(
        platform.system_touchpad.as_mut(),
        platform.autostart.as_mut(),
        &recovery,
        access,
    )
}

/// What `--uninstall` undoes for this account. Originals it may not use stay as they are.
fn remove_from_account(
    touchpad: &mut dyn SystemTouchpad,
    autostart: &mut dyn Autostart,
    recovery: &Paths,
    access: system::Access,
) -> Result<(), String> {
    // Autostart goes even when the restore fails, so the agent does not re-apply its settings
    // at the next sign-in. A kept originals file stays for `--restore-windows`.
    let not_restored = match access {
        system::Access::Allowed => {
            let mut originals = system::Originals::load(recovery);
            let restored = originals.restore(touchpad);
            restored
                .err()
                .map(|e| restore_failure_message(&e, originals.restore_retry_hint()))
        }
        system::Access::OtherAccount(why) => {
            log::info!("nothing to restore for this account: {why}");
            None
        }
        system::Access::Unverified(why) => Some(tf(
            "The Windows touchpad settings were not put back: {}.",
            &[&why],
        )),
    };
    let autostart = Registration::new(recovery).set_mode(autostart, AutostartMode::Off, None);
    let problems: Vec<String> = [
        not_restored,
        autostart.err().map(|e| autostart_failure_message(&e)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n\n"))
    }
}

/// The text for an uninstall that left an entry at sign-in.
fn autostart_failure_message(e: &mp_platform::Error) -> String {
    match e {
        mp_platform::Error::AutostartConflict(what) => tf(
            "An entry at sign-in was left alone, because it does not start this MacPadify ({}). \
             If nothing needs it, remove it yourself",
            &[&what.to_string()],
        ),
        e => tf(
            "MacPadify could not remove its entry at sign-in: {}",
            &[&e.to_string()],
        ),
    }
}

/// The text for a failed restore. `hint` says what happens to the originals file when it is
/// kept; a damaged file is instead named by the error itself, with the step the user must take.
fn restore_failure_message(e: &mp_platform::Error, hint: Option<&str>) -> String {
    let failed = tf(
        "MacPadify could not put the Windows touchpad settings back: {}.",
        &[&e.to_string()],
    );
    match hint {
        Some(hint) => format!("{failed} {hint}"),
        None => failed,
    }
}

/// Exit code of `--apply-elevation` when [`check_elevation_user`] refused it.
pub use elevate::EXIT_REFUSED as EXIT_ELEVATION_REFUSED;

/// Whether `--restore-windows` or `--uninstall` may go on: not when it runs as another user than
/// the one at the desktop. Call this before the log is opened, as for [`check_elevation_user`]. The
/// error is for the user.
pub fn check_maintenance_user() -> Result<(), String> {
    elevate::check_session_user(mp_platform::user_sid(), mp_platform::session_user_sid())
}

/// Whether `--restore-windows` may go on: not when the saved Windows originals in `paths` are, or may
/// be, another account's. It only reads; call it after [`check_maintenance_user`]. The error is for the
/// user. `--uninstall` has more to do than restoring, so it goes on without them.
pub fn check_originals_owner(paths: &Paths) -> Result<(), String> {
    match originals_access(paths) {
        system::Access::Allowed => Ok(()),
        system::Access::OtherAccount(why) | system::Access::Unverified(why) => {
            Err(tf("Nothing was changed: {}.", &[&why]))
        }
    }
}

fn originals_access(paths: &Paths) -> system::Access {
    if ALWAYS_MOCK {
        // Without Windows there are no accounts to mix up.
        return system::Access::Allowed;
    }
    let me = mp_platform::user_sid().ok();
    let at_desktop = me.is_some() && me == mp_platform::session_user_sid().ok();
    system::check_owner(paths, me.as_ref(), at_desktop)
}

/// Whether `--apply-elevation` may go on: it must run as `user`, the user of the agent that started
/// it. Call this before anything else, also before the log is opened: for another user the data
/// folder is the wrong one. The error is for the user.
pub fn check_elevation_user(user: &UserSid) -> Result<(), String> {
    elevate::check_user(user, mp_platform::user_sid()).map_err(|e| elevation_failure(&e))
}

/// `macpadify --apply-elevation=on|off`, started elevated through UAC by the agent. Restarts the
/// agent in the other mode (`elevate.rs`). [`check_elevation_user`] comes first.
pub fn apply_elevation(on: bool, paths: &Paths) -> Result<(), String> {
    let store = mp_config::SettingsStore::new(paths.settings());
    let mut host = elevate::RealHost::new(&recovery_paths(paths, ALWAYS_MOCK));
    elevate::switch(&mut host, &store, on).map_err(|e| elevation_failure(&e))
}

fn elevation_failure(e: &str) -> String {
    tf(
        "Changing \u{201c}Work with administrator apps\u{201d} failed: {}.",
        &[e],
    )
}

/// Ask a running agent to quit and wait until this process can claim the agent role.
fn take_over() -> Option<mp_platform::Platform> {
    let mut platform = mp_platform::current(&MockOptions::default());
    match platform.instance.claim() {
        Ok(InstanceRole::Primary) => return Some(platform),
        Ok(InstanceRole::Secondary) => send_to_running_agent(UiToAgent::Quit),
        Err(e) => {
            log::error!("{e}");
            return None;
        }
    }
    // An agent that shuts down saves, releases buttons (up to 3 s) and restores Windows settings,
    // which is slow while other windows hang. Shorter than the agent's `ADMIN_SWITCH_WAIT`.
    match claim(platform.instance.as_mut(), Duration::from_secs(15)) {
        Ok(InstanceRole::Primary) => Some(platform),
        Ok(InstanceRole::Secondary) => {
            log::error!("the running MacPadify agent did not quit");
            None
        }
        Err(e) => {
            log::error!("{e}");
            None
        }
    }
}

/// One-shot message to the running agent. `OpenSettings` goes alone (the launcher exception);
/// anything else needs a session, so a `Hello` is sent first.
fn send_to_running_agent(msg: UiToAgent) {
    let name = mp_platform::ipc::endpoint_name();
    match mp_platform::ipc::connect(&name) {
        Ok(mut s) => {
            let hello = launcher_hello();
            let sent = if msg == UiToAgent::OpenSettings {
                write_message(&mut s, &msg)
            } else {
                write_message(&mut s, &hello).and_then(|()| write_message(&mut s, &msg))
            };
            if let Err(e) = sent {
                log::warn!("cannot reach the running agent: {e}");
            }
        }
        Err(e) => log::warn!("cannot reach the running agent: {e}"),
    }
}

/// The `Hello` a one-shot launcher (`--uninstall`, `--restore-windows`, `--open-settings`) sends
/// first. `window` is `false`: a launcher is never the settings window, so it may take over while
/// one is open (UI_DESIGN.md §7).
fn launcher_hello() -> UiToAgent {
    UiToAgent::Hello {
        protocol: mp_ipc::PROTOCOL_VERSION,
        window: false,
    }
}

/// Start the settings window: this same executable with `--settings`.
pub fn launch_settings_ui() {
    match std::env::current_exe() {
        Ok(exe) => {
            let mut command = std::process::Command::new(&exe);
            command.arg("--settings");
            if mp_platform::ipc::is_mock() {
                // The window of a mock agent must find that agent, not the real one.
                command.env(mp_platform::ipc::MOCK_ENV, "1");
            }
            if let Err(e) = command.spawn() {
                log::error!("cannot start {} --settings: {e}", exe.display());
            }
        }
        Err(e) => log::error!("cannot locate own executable: {e}"),
    }
}

/// The `log` filter for the settings' log level (`general.log_level`).
pub fn level_filter(level: LogLevel) -> log::LevelFilter {
    match level {
        LogLevel::Off => log::LevelFilter::Off,
        LogLevel::Error => log::LevelFilter::Error,
        LogLevel::Warn => log::LevelFilter::Warn,
        LogLevel::Info => log::LevelFilter::Info,
        LogLevel::Debug => log::LevelFilter::Debug,
        LogLevel::Trace => log::LevelFilter::Trace,
    }
}

/// Which OS mouse events must be swallowed for the current settings (SETTINGS_SPEC.md §9).
pub fn suppress_policy(s: &Settings) -> SuppressPolicy {
    if !s.general.enabled {
        return SuppressPolicy::default();
    }
    let s = &s.in_effect();
    SuppressPolicy {
        pointer_motion: mp_config::runs_macpadify_pointer(s),
        wheel: mp_config::runs_macpadify_scroll(s),
        pass_zoom: mp_config::runs_macpadify_scroll(s) && mp_config::windows_takes_pinch(s),
        clicks: s.point_click.secondary_click == SecondaryClick::BottomLeft
            || s.dragging.style == mp_config::DragStyle::DoubleTapLock
            || mp_config::binding_in_use(s, "click_three", &s.bindings.click_three),
    }
}

/// The settings the engine and the Windows plan go by: `s` without the groups of features that are
/// off (`Settings::in_effect`). With `hook_failed` there is no mouse hook, so Windows' own pointer
/// motion, scrolling and clicks cannot be held back: Windows keeps doing these, and MacPadify must
/// not do them as well (SETTINGS_SPEC.md §9 rule 5). `handover` does the same where the plan failed.
pub fn effective_settings(s: &Settings, hook_failed: bool) -> Settings {
    use mp_config::{DragStyle, Engine};
    let mut s = s.in_effect();
    if hook_failed {
        s.point_click.pointer_engine = Engine::Windows;
        if s.point_click.secondary_click == SecondaryClick::BottomLeft {
            s.point_click.secondary_click = SecondaryClick::TwoFinger;
        }
        if s.dragging.style == DragStyle::DoubleTapLock {
            s.dragging.style = DragStyle::DoubleTap;
        }
        // Windows' left click would come with every middle click.
        s.bindings.click_three = mp_config::Action::None;
        for rule in &mut s.app_rules {
            rule.bindings.remove("click_three");
        }
        s.scroll_zoom.scroll_engine = Engine::Windows;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_config::{SystemPlan, SystemTouchpadKey as K};
    use mp_platform::mock::MemorySystemTouchpad;

    /// The hook holds back exactly what the engine does itself, and nothing needs it otherwise.
    #[test]
    fn windows_input_is_held_back_exactly_where_macpadify_replaces_it() {
        use mp_config::{Action, DragStyle, Engine};
        let mut s = Settings::default();
        s.bindings.click_three = Action::None;
        assert!(suppress_policy(&s).is_empty());
        let with = |f: fn(&mut Settings)| {
            let mut s = s.clone();
            f(&mut s);
            suppress_policy(&s)
        };
        let none = SuppressPolicy::default();
        // The three-finger drag alone, for one, does without the mouse hook.
        let mut drag = Settings::default();
        assert!(!suppress_policy(&drag).is_empty());
        drag.point_click.pointer_engine = Engine::Macpadify;
        drag.scroll_zoom.scroll_engine = Engine::Macpadify;
        drag.point_click.enabled = false;
        drag.scroll_zoom.enabled = false;
        drag.gestures.enabled = false;
        assert!(suppress_policy(&drag).is_empty());
        assert_eq!(
            with(|s| s.point_click.pointer_engine = Engine::Macpadify),
            SuppressPolicy {
                pointer_motion: true,
                ..none
            }
        );
        assert_eq!(
            with(|s| s.scroll_zoom.scroll_engine = Engine::Macpadify),
            SuppressPolicy {
                wheel: true,
                pass_zoom: true,
                ..none
            }
        );
        let both = with(|s| {
            s.scroll_zoom.scroll_engine = Engine::Macpadify;
            s.scroll_zoom.pinch_engine = Engine::Macpadify;
        });
        assert!(both.wheel && !both.pass_zoom);
        assert!(with(|s| s.scroll_zoom.pinch_engine = Engine::Macpadify).is_empty());
        let clicks = SuppressPolicy {
            clicks: true,
            ..none
        };
        assert_eq!(
            with(|s| s.point_click.secondary_click = SecondaryClick::BottomLeft),
            clicks
        );
        assert_eq!(
            with(|s| s.dragging.style = DragStyle::DoubleTapLock),
            clicks
        );
        assert_eq!(
            suppress_policy(&Settings::default()),
            clicks,
            "middle click"
        );
        assert!(with(|s| {
            s.point_click.pointer_engine = Engine::Macpadify;
            s.general.enabled = false;
        })
        .is_empty());
    }

    /// SETTINGS_SPEC.md §9 rule 5: what cannot be taken from Windows is left to it altogether.
    #[test]
    fn without_the_hook_nothing_is_done_twice() {
        use mp_config::{DragStyle, Engine};
        let mut s = Settings::default();
        s.point_click.pointer_engine = Engine::Macpadify;
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        s.point_click.secondary_click = SecondaryClick::BottomLeft;
        s.dragging.style = DragStyle::DoubleTapLock;
        assert_eq!(effective_settings(&s, false), s);
        let e = effective_settings(&s, true);
        assert!(suppress_policy(&e).is_empty(), "{e:?}");
        let plan = SystemPlan::from_settings(&e).0;
        assert_eq!(plan[&K::PanEnabled], 1);
        assert_eq!(plan[&K::ZoomEnabled], 1);
        assert_eq!(plan[&K::TapAndDragEnabled], 1);
    }

    struct Role(InstanceRole);
    impl mp_platform::SingleInstance for Role {
        fn claim(&mut self) -> mp_platform::Result<InstanceRole> {
            Ok(match self.0 {
                InstanceRole::Primary => InstanceRole::Primary,
                InstanceRole::Secondary => InstanceRole::Secondary,
            })
        }
    }

    /// Killed, MacPadify leaves nobody without scrolling. An orderly end or a restart is left alone.
    #[test]
    fn the_guard_steps_in_only_when_the_agent_is_gone_for_good() {
        let gone = || Err(mp_platform::Error::Unsupported("gone"));
        for (ended, role, restores) in [
            (Ok(1), InstanceRole::Primary, true),
            (gone(), InstanceRole::Primary, true),
            (Ok(0), InstanceRole::Primary, false),
            (Ok(70), InstanceRole::Secondary, false),
        ] {
            let paths = system::scratch_paths("guard");
            let mut touchpad = MemorySystemTouchpad::default();
            let state = touchpad.shared();
            state.lock().unwrap().values.insert(K::PanEnabled, 1);
            let mut s = Settings::default();
            s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
            let mut originals = system::Originals::load(&recovery_paths(&paths, ALWAYS_MOCK));
            originals
                .apply_plan(&mut touchpad, &SystemPlan::from_settings(&s), true)
                .unwrap();
            drop(originals);
            assert_eq!(state.lock().unwrap().values[&K::PanEnabled], 0);
            let case = format!("{ended:?}");
            guard_with(
                || ended,
                &mut Role(role),
                &mut touchpad,
                &paths,
                Duration::ZERO,
            )
            .unwrap();
            let pan = state.lock().unwrap().values[&K::PanEnabled];
            assert_eq!(pan, u32::from(restores), "{case}");
        }
    }

    /// MP-01: a whole mock run on a data folder with a real recovery file leaves the file alone.
    #[test]
    fn a_mock_run_leaves_the_real_recovery_file_alone() {
        let paths = system::scratch_paths("mock-run");
        std::fs::create_dir_all(&paths.root).unwrap();
        let real = "version = 3\nabsent = [\"three_finger_slide_enabled\"]\n[registry]\n\
                    tap_enabled = 0\n[live]\n[unknown]\n";
        std::fs::write(paths.windows_originals(), real).unwrap();

        let recovery = recovery_paths(&paths, true);
        assert_ne!(recovery.windows_originals(), paths.windows_originals());
        assert_eq!(recovery_paths(&paths, false), paths);
        let mut originals = system::Originals::load(&recovery);
        let mut touchpad = MemorySystemTouchpad::default();
        let plan = SystemPlan::from_settings(&Settings::default());
        originals.apply_plan(&mut touchpad, &plan, true).unwrap();
        assert!(recovery.windows_originals().exists());
        originals.restore(&mut touchpad).unwrap();

        assert!(!recovery.windows_originals().exists());
        let after = std::fs::read_to_string(paths.windows_originals()).unwrap();
        assert_eq!(after, real, "byte for byte");
    }

    /// A shared portable folder holds another account's originals, or nobody knows whose.
    #[test]
    fn uninstall_cleans_up_its_own_account_and_leaves_foreign_originals() {
        use system::Access;
        let why = || "whose".to_owned();
        for (access, message) in [
            (Access::OtherAccount(why()), None),
            (Access::Unverified(why()), Some("were not put back: whose.")),
        ] {
            let paths = system::scratch_paths("uninstall-shared");
            std::fs::create_dir_all(&paths.root).unwrap();
            std::fs::write(paths.windows_originals(), "tap_enabled = 0\n").unwrap();
            let mut touchpad = MemorySystemTouchpad::default();
            let state = touchpad.shared();
            state.lock().unwrap().values.insert(K::TapEnabled, 1);
            let mut autostart = mp_platform::mock::platform(&MockOptions::default()).autostart;
            autostart
                .set_mode(AutostartMode::User, &Default::default())
                .unwrap();

            let result = remove_from_account(&mut touchpad, autostart.as_mut(), &paths, access);

            assert_eq!(result.is_err(), message.is_some());
            if let (Err(e), Some(message)) = (result, message) {
                assert!(e.contains(message), "{e}");
            }
            assert_eq!(autostart.mode().unwrap(), AutostartMode::Off);
            assert_eq!(state.lock().unwrap().values.get(&K::TapEnabled), Some(&1));
            let kept = std::fs::read_to_string(paths.windows_originals()).unwrap();
            assert_eq!(kept, "tap_enabled = 0\n");
        }
    }

    #[test]
    fn an_entry_that_uninstall_leaves_is_named() {
        let path = r"D:\x.exe".to_owned();
        let e = mp_platform::Error::AutostartConflict(Box::new(mp_platform::startup::Conflict {
            slot: mp_platform::startup::Slot::Run,
            entry: mp_platform::startup::Foreign {
                exe: path.clone(),
                command: path.clone(),
                definition: path,
            },
            other_user: false,
            mode: AutostartMode::Off,
        }));
        let message = autostart_failure_message(&e);
        assert!(message.contains(r"D:\x.exe") && message.contains("remove it yourself"));
    }

    #[test]
    fn every_log_level_maps_to_its_filter() {
        assert_eq!(level_filter(LogLevel::Off), log::LevelFilter::Off);
        assert_eq!(level_filter(LogLevel::Warn), log::LevelFilter::Warn);
        assert_eq!(level_filter(LogLevel::Debug), log::LevelFilter::Debug);
        assert_eq!(level_filter(LogLevel::default()), log::LevelFilter::Info);
    }

    #[test]
    fn damaged_file_message_names_the_quarantine_and_the_manual_step() {
        let paths = system::scratch_paths("damaged-restore-message");
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.windows_originals(), "TapEnabled = [ broken").unwrap();
        let mut originals = system::Originals::load(&paths);
        let mut touchpad = MemorySystemTouchpad::default();

        let e = originals.restore(&mut touchpad).unwrap_err();
        let message = restore_failure_message(&e, originals.restore_retry_hint());

        let quarantine = paths.root.join("windows-originals.corrupt.toml");
        assert!(
            message.contains(&quarantine.display().to_string()),
            "{message}"
        );
        assert!(message.contains("then delete"), "{message}");
        assert!(!message.contains("kept"), "{message}");
    }

    #[test]
    fn failed_write_message_says_the_file_is_kept() {
        let paths = system::scratch_paths("failed-restore-message");
        let mut touchpad = MemorySystemTouchpad::default();
        let state = touchpad.shared();
        state.lock().unwrap().values.insert(K::TapEnabled, 1);
        let mut originals = system::Originals::load(&paths);
        let plan = SystemPlan([(K::TapEnabled, 0)].into_iter().collect());
        originals.apply_plan(&mut touchpad, &plan, true).unwrap();
        state.lock().unwrap().fail_applies = 1;

        let e = originals.restore(&mut touchpad).unwrap_err();
        let message = restore_failure_message(&e, originals.restore_retry_hint());

        assert!(
            message.contains("windows-originals.toml is kept"),
            "{message}"
        );
        assert!(paths.windows_originals().exists());
    }

    #[test]
    fn the_launcher_hello_is_a_session_opener_that_is_not_a_settings_window() {
        match launcher_hello() {
            UiToAgent::Hello { protocol, window } => {
                assert_eq!(protocol, mp_ipc::PROTOCOL_VERSION);
                assert!(!window, "a launcher must not count as the settings window");
            }
            other => panic!("the launcher sent {other:?} instead of a Hello"),
        }
    }
}
