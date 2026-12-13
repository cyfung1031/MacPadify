//! Settings mode of `macpadify.exe` (`--settings`): Slint UI, thin client of the agent
//! (UI_DESIGN.md §7). The process exits when the window closes, so it costs no memory otherwise.

mod edit_gate;
mod ipc_client;
mod previews;
mod vm;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crossbeam_channel::Sender;
use edit_gate::{EditGate, Reply};
use mp_config::{Settings, Warning};
use mp_ipc::{AgentToUi, UiToAgent};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use ipc_client::Incoming;

slint::include_modules!();

/// UI-thread state (in `STATE`).
#[derive(Default)]
struct State {
    /// What the window shows and edits from: the agent's last reply, plus the window's own edits
    /// sent since. Edits are refused until `gate` has loaded the agent's settings, so this never
    /// holds the built-in defaults when it is used as the base of an edit.
    settings: Settings,
    gate: EditGate,
    /// Set by the IPC thread; `false` as soon as the agent connection is gone.
    link: Arc<AtomicU64>,
    /// Number of the connection the window last heard `Connected` for; `NO_LINK` when none.
    connection: u64,
    /// The connection the agent's settings were loaded on (`Welcome`); `NO_LINK` when none. An
    /// edit is sent only while the live link is this same connection.
    loaded_on: u64,
    /// Sends to the agent; set once the IPC client is started. `Activate` is answered through it.
    to_agent: Option<Sender<UiToAgent>>,
    warnings: Vec<Warning>,
    devices: Vec<mp_core::DeviceInfo>,
    /// Bound once to the Bridge and updated in place (no new model per frame).
    live_contacts: Rc<VecModel<LiveContact>>,
    gesture_log: Rc<VecModel<LogRow>>,
}

const GESTURE_LOG_LEN: usize = 20;
/// `message_id` the agent sends when a second settings window is refused (mp-agent `app.rs`).
const SETTINGS_OPEN_ERROR: &str = "err-settings-open";

/// Show the window until it is closed. Returns the process exit code.
pub fn run() -> i32 {
    match run_window() {
        Ok(()) => 0,
        Err(e) => {
            log::error!("settings window failed: {e}");
            1
        }
    }
}

fn run_window() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    let bridge = ui.global::<Bridge<'_>>();
    vm::install_options(&bridge);
    STATE.with(|s| {
        let s = s.borrow();
        bridge.set_live_contacts(ModelRc::from(s.live_contacts.clone()));
        bridge.set_gesture_log(ModelRc::from(s.gesture_log.clone()));
    });
    // Placeholders until `Welcome`: `loaded` is false, so the controls show them disabled.
    STATE.with(|s| vm::write(&bridge, &s.borrow().settings));
    bridge.set_preview("".into());

    let weak = ui.as_weak();
    let (tx, link): (Sender<UiToAgent>, Arc<AtomicU64>) = ipc_client::start(move |incoming| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                STATE.with(|s| on_incoming(&ui, &mut s.borrow_mut(), incoming));
            }
        });
    });
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.link = link;
        s.to_agent = Some(tx.clone());
    });

    {
        let tx = tx.clone();
        let weak = ui.as_weak();
        bridge.on_edited(move || {
            let Some(ui) = weak.upgrade() else { return };
            STATE.with(|s| {
                let st = &mut *s.borrow_mut();
                let settings = vm::read(&ui.global::<Bridge<'_>>(), &st.settings);
                send_edit(&ui, &tx, st, settings);
            });
        });
    }
    {
        let tx = tx.clone();
        let weak = ui.as_weak();
        bridge.on_set_binding(move |key, index| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(action) = vm::action_from_index(index) else {
                log::info!("custom action editor not implemented yet [P3]");
                return;
            };
            STATE.with(|s| {
                let st = &mut *s.borrow_mut();
                // Read the window's values too: a slider moved just before the pick is not in
                // `st.settings` until the agent replies.
                let mut settings = vm::read(&ui.global::<Bridge<'_>>(), &st.settings);
                if let Some(slot) = vm::binding_mut(&mut settings.bindings, &key) {
                    *slot = action;
                }
                send_edit(&ui, &tx, st, settings);
            });
        });
    }
    bridge.on_warning_for(|key, _serial| {
        STATE.with(|s| {
            s.borrow()
                .warnings
                .iter()
                .find(|w| w.key == key.as_str())
                .map(|w| SharedString::from(vm::warning_text(&w.message_id)))
                .unwrap_or_default()
        })
    });
    bridge.on_preview_spec(|id| previews::spec(&id));
    {
        let tx = tx.clone();
        let weak = ui.as_weak();
        bridge.on_open_sandbox(move |open| {
            let Some(ui) = weak.upgrade() else { return };
            let b = ui.global::<Bridge<'_>>();
            b.set_sandbox_open(open);
            let _ = tx.send(UiToAgent::SetSandbox {
                enabled: open,
                perform_system_actions: b.get_sandbox_perform_system(),
            });
            let _ = tx.send(UiToAgent::SubscribeFrames { enabled: open });
            let _ = tx.send(UiToAgent::SubscribeGestures { enabled: open });
        });
    }
    {
        let tx = tx.clone();
        let weak = ui.as_weak();
        bridge.on_toggle_paused(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = tx.send(UiToAgent::SetPaused {
                    paused: !ui.global::<Bridge<'_>>().get_paused(),
                });
            }
        });
    }
    {
        let tx = tx.clone();
        bridge.on_open_logs(move || {
            let _ = tx.send(UiToAgent::OpenLogsFolder);
        });
    }
    {
        let tx = tx.clone();
        bridge.on_record(move |on| {
            let _ = tx.send(UiToAgent::Record {
                enabled: on,
                note: String::new(),
            });
        });
    }
    bridge.on_set_device(|i| log::info!("device {i} selected; per-device overrides are [P5]"));
    bridge.on_start_agent(start_agent);

    ui.run()
}

/// Whether an agent `Error` closes this window. The agent sends `SETTINGS_OPEN_ERROR` when it
/// refuses this process as a second settings window; the window already open is brought to the
/// front, so this process only exits (UI_DESIGN.md §7).
fn quits_on_agent_error(message_id: &str) -> bool {
    message_id == SETTINGS_OPEN_ERROR
}

/// Answers the agent's `Activate` with the same `token`. The agent matches the answer by token.
fn answer_activate(tx: &Sender<UiToAgent>, token: u64) {
    let _ = tx.send(UiToAgent::Activated { token });
}

/// The `Activate` handler: shows the window, then answers. The answer follows the show, so the
/// agent counts the window as answering only once it has been brought up.
fn handle_activate(show: impl FnOnce(), to_agent: Option<&Sender<UiToAgent>>, token: u64) {
    show();
    if let Some(tx) = to_agent {
        answer_activate(tx, token);
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Sends `settings` as the new state. Refused while the agent is not connected or its settings
/// are not loaded: the window then shows the agent's state again instead of an edit the agent
/// never saw.
fn send_edit(ui: &AppWindow, tx: &Sender<UiToAgent>, st: &mut State, settings: Settings) {
    let sent = try_send_edit(
        &mut st.gate,
        &st.link,
        st.loaded_on,
        &mut |msg| {
            let _ = tx.send(msg);
        },
        &mut st.settings,
        settings,
    );
    if !sent {
        log::warn!(
            "settings edit refused: the agent is not connected or its settings are not loaded"
        );
        refresh(&ui.global::<Bridge<'_>>(), st);
    }
}

/// The only place a `SetSettings` is built. Sends `settings` with a fresh `seq` and records it as
/// the window's state, unless the gate refuses or the live connection is not the one the settings
/// were loaded on; then nothing is sent and `current` is left alone. Returns whether it was sent.
fn try_send_edit(
    gate: &mut EditGate,
    link: &AtomicU64,
    loaded_on: u64,
    send: &mut impl FnMut(UiToAgent),
    current: &mut Settings,
    settings: Settings,
) -> bool {
    // Checked before the gate, so an edit refused for a dead or replaced connection never counts
    // as in flight. `loaded_on` is `NO_LINK` until `Welcome`, so it never matches an idle link.
    if loaded_on == ipc_client::NO_LINK || link.load(Ordering::SeqCst) != loaded_on {
        return false;
    }
    let Some(seq) = gate.begin_edit() else {
        return false;
    };
    *current = settings.clone();
    send(UiToAgent::SetSettings {
        settings: Box::new(settings),
        seq: Some(seq),
    });
    true
}

fn on_incoming(ui: &AppWindow, st: &mut State, incoming: Incoming) {
    let b = ui.global::<Bridge<'_>>();
    match incoming {
        Incoming::Connected(connection) => {
            st.gate.reset();
            st.connection = connection;
            st.loaded_on = ipc_client::NO_LINK;
            b.set_connected(true);
            b.set_loaded(false);
        }
        Incoming::Disconnected => {
            st.gate.reset();
            st.connection = ipc_client::NO_LINK;
            st.loaded_on = ipc_client::NO_LINK;
            b.set_connected(false);
            b.set_loaded(false);
        }
        Incoming::Message(msg) => match msg {
            AgentToUi::Welcome { state, .. } => {
                st.settings = state.settings;
                st.warnings = state.warnings;
                st.devices = state.devices;
                st.loaded_on = st.connection;
                st.gate.welcomed();
                b.set_loaded(st.gate.loaded());
                b.set_cap_haptics(state.capabilities.haptics);
                b.set_cap_click_force(state.capabilities.click_force);
                apply_status(&b, &state.status);
                refresh(&b, st);
            }
            AgentToUi::SettingsApplied {
                settings,
                warnings,
                reply_to,
            } => {
                // Replies are broadcast, so this may answer another window's edit. Showing it
                // would move this window's controls back under the user's hand (edit_gate.rs).
                if st.gate.replied(reply_to) == Reply::Show {
                    st.settings = *settings;
                    st.warnings = warnings;
                    refresh(&b, st);
                }
            }
            AgentToUi::Status { status } => apply_status(&b, &status),
            AgentToUi::Devices { devices } => {
                st.devices = devices;
                refresh_devices(&b, st);
            }
            AgentToUi::Frame { frame } => {
                let size = st
                    .devices
                    .iter()
                    .find(|d| d.id == frame.device)
                    .map(|d| d.size_mm())
                    .unwrap_or(mp_core::Vec2::new(100.0, 65.0));
                let contacts: Vec<LiveContact> = frame
                    .touching()
                    .map(|c| LiveContact {
                        x: c.pos.x / size.x,
                        y: c.pos.y / size.y,
                        size: c.size.map_or(0.3, |s| (s.length() / 20.0).min(1.0)),
                        kind: if c.confidence { 0 } else { 2 },
                    })
                    .collect();
                st.live_contacts.set_vec(contacts);
            }
            AgentToUi::Gesture { entry } => {
                st.gesture_log.insert(
                    0,
                    LogRow {
                        gesture: entry.gesture.into(),
                        action: entry.action.unwrap_or_default().into(),
                        skipped: entry.skipped_in_sandbox,
                    },
                );
                if st.gesture_log.row_count() > GESTURE_LOG_LEN {
                    st.gesture_log.remove(GESTURE_LOG_LEN);
                }
            }
            AgentToUi::RecordingSaved { path } => log::info!("recording saved to {path}"),
            AgentToUi::Error { message_id, detail } => {
                log::warn!("agent error {message_id}: {detail}");
                if quits_on_agent_error(&message_id) {
                    let _ = slint::quit_event_loop();
                } else {
                    b.set_status_text(vm::error_text(&message_id, &detail).into());
                }
            }
            AgentToUi::Activate { token } => {
                // TODO [P3]: restore if minimised and SetForegroundWindow (winit `focus_window`).
                // This runs on the UI thread, so a frozen window never gets here and the agent drops
                // it (UI_DESIGN.md §7 "Frozen window").
                handle_activate(
                    || {
                        let _ = ui.window().show();
                    },
                    st.to_agent.as_ref(),
                    token,
                );
            }
        },
    }
}

fn refresh(b: &Bridge<'_>, st: &State) {
    vm::write(b, &st.settings);
    refresh_devices(b, st);
    b.set_warnings_serial(b.get_warnings_serial().wrapping_add(1));
}

fn refresh_devices(b: &Bridge<'_>, st: &State) {
    let names: Vec<SharedString> = st
        .devices
        .iter()
        .map(|d| {
            st.settings
                .devices
                .get(&d.key)
                .and_then(|o| o.name.clone())
                .unwrap_or_else(|| d.display_name.clone())
                .into()
        })
        .collect();
    b.set_devices(ModelRc::new(VecModel::from(names)));
}

fn apply_status(b: &Bridge<'_>, s: &mp_ipc::AgentStatus) {
    b.set_paused(s.paused);
    b.set_touchpad_present(s.touchpad_present);
    b.set_elevated(s.elevated);
    let text = match (s.touchpad_present, s.paused) {
        (false, _) => "No precision touchpad found".to_string(),
        (true, true) => "Paused".to_string(),
        (true, false) => format!("Active · v{}", s.version),
    };
    b.set_status_text(text.into());
}

/// Start the agent: this same executable in background mode (UI_DESIGN.md §7 offline banner).
fn start_agent() {
    match std::env::current_exe() {
        Ok(exe) => {
            if let Err(e) = std::process::Command::new(&exe).arg("--background").spawn() {
                log::error!("cannot start {} --background: {e}", exe.display());
            }
        }
        Err(e) => log::error!("cannot locate own executable: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `try_send_edit` against a fake channel. Returns whether it sent, and what it sent.
    fn attempt(
        gate: &mut EditGate,
        link: &AtomicU64,
        loaded_on: u64,
        current: &mut Settings,
        settings: Settings,
    ) -> (bool, Vec<UiToAgent>) {
        let mut sent = Vec::new();
        let ok = try_send_edit(
            gate,
            link,
            loaded_on,
            &mut |m| sent.push(m),
            current,
            settings,
        );
        (ok, sent)
    }

    /// `Settings::default()` with one value changed, so an edit is visible in `current`.
    fn edited() -> Settings {
        let mut s = Settings::default();
        s.dragging.button = match s.dragging.button {
            mp_config::MouseButton::Left => mp_config::MouseButton::Right,
            _ => mp_config::MouseButton::Left,
        };
        s
    }

    #[test]
    fn a_welcomed_window_on_its_live_connection_sends_one_edit_with_a_seq_and_shows_it() {
        let mut gate = EditGate::default();
        gate.welcomed();
        let link = AtomicU64::new(7);
        let mut current = Settings::default();

        let (ok, sent) = attempt(&mut gate, &link, 7, &mut current, edited());

        assert!(ok);
        assert_eq!(sent.len(), 1);
        let UiToAgent::SetSettings { settings, seq } = &sent[0] else {
            panic!("expected SetSettings, got {:?}", sent[0]);
        };
        assert!(seq.is_some(), "every edit from the window carries its seq");
        assert_eq!(**settings, edited());
        assert_eq!(current, edited(), "the edit is the window's state");
    }

    #[test]
    fn nothing_is_sent_before_the_agent_settings_are_loaded() {
        let mut gate = EditGate::default();
        let link = AtomicU64::new(7);
        let mut current = Settings::default();

        // Connected, but no Welcome yet: `loaded_on` is still `NO_LINK`.
        let (ok, sent) = attempt(
            &mut gate,
            &link,
            ipc_client::NO_LINK,
            &mut current,
            edited(),
        );

        assert!(!ok);
        assert!(sent.is_empty(), "no edit is sent before Welcome");
        assert_eq!(
            current,
            Settings::default(),
            "state is left as the agent gave it"
        );
    }

    #[test]
    fn nothing_is_sent_on_a_link_that_is_down_even_when_loaded() {
        let mut gate = EditGate::default();
        gate.welcomed();
        let link = AtomicU64::new(ipc_client::NO_LINK);
        let mut current = Settings::default();

        let (ok, sent) = attempt(&mut gate, &link, 7, &mut current, edited());

        assert!(!ok);
        assert!(sent.is_empty(), "an edit into a dead session is never sent");
        assert_eq!(
            gate.replied(None),
            Reply::Show,
            "a refused edit is not counted as in flight"
        );
    }

    /// The reviewer's stale-snapshot case: the window was welcomed on connection 7, which has
    /// dropped, and connection 8 is up before the window has heard about either. An edit built
    /// from connection 7's settings must not go out on connection 8, which has not sent its own
    /// `Welcome` yet.
    #[test]
    fn nothing_is_sent_on_a_replaced_connection_before_its_welcome() {
        let mut gate = EditGate::default();
        gate.welcomed();
        let link = AtomicU64::new(8);
        let mut current = Settings::default();

        let (ok, sent) = attempt(&mut gate, &link, 7, &mut current, edited());

        assert!(!ok);
        assert!(
            sent.is_empty(),
            "a stale snapshot must not reach a new connection"
        );
        assert_eq!(current, Settings::default());
    }

    #[test]
    fn a_link_that_matches_but_was_never_welcomed_sends_nothing() {
        let mut gate = EditGate::default();
        gate.welcomed();
        // Link 0 and loaded_on 0 are equal, but 0 means "no connection".
        let link = AtomicU64::new(ipc_client::NO_LINK);
        let mut current = Settings::default();

        let (ok, sent) = attempt(
            &mut gate,
            &link,
            ipc_client::NO_LINK,
            &mut current,
            edited(),
        );

        assert!(!ok);
        assert!(sent.is_empty());
    }

    #[test]
    fn answer_activate_sends_exactly_the_activated_token() {
        let (tx, rx) = crossbeam_channel::unbounded::<UiToAgent>();
        answer_activate(&tx, 9);
        assert_eq!(rx.try_recv(), Ok(UiToAgent::Activated { token: 9 }));
        assert!(rx.try_recv().is_err(), "nothing else is sent");
    }

    #[test]
    fn activate_shows_the_window_before_it_answers() {
        let (tx, rx) = crossbeam_channel::unbounded::<UiToAgent>();
        let answered_before_show = std::cell::Cell::new(None);
        let shown = std::cell::Cell::new(false);
        handle_activate(
            || {
                answered_before_show.set(Some(!rx.is_empty()));
                shown.set(true);
            },
            Some(&tx),
            4,
        );
        assert!(shown.get());
        assert_eq!(
            answered_before_show.get(),
            Some(false),
            "no answer before the show"
        );
        assert_eq!(rx.try_recv(), Ok(UiToAgent::Activated { token: 4 }));
    }

    #[test]
    fn activate_without_a_connection_still_shows_and_sends_nothing() {
        let shown = std::cell::Cell::new(false);
        handle_activate(|| shown.set(true), None, 4);
        assert!(shown.get());
    }

    #[test]
    fn only_the_refused_second_window_error_closes_this_window() {
        assert!(quits_on_agent_error("err-settings-open"));
        // Any other agent error stays on screen as status text.
        assert!(!quits_on_agent_error("err-protocol-mismatch"));
        assert!(!quits_on_agent_error("err-settings-openx"));
        assert!(!quits_on_agent_error(""));
    }
}
