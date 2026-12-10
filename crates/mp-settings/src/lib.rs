//! Settings mode of `macpadify.exe` (`--settings`): Slint UI, thin client of the agent
//! (UI_DESIGN.md §7). The process exits when the window closes, so it costs no memory otherwise.

mod ipc_client;
mod previews;
mod vm;

use std::cell::RefCell;
use std::rc::Rc;

use crossbeam_channel::Sender;
use mp_config::{Settings, Warning};
use mp_ipc::{AgentToUi, UiToAgent};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use ipc_client::Incoming;

slint::include_modules!();

/// UI-thread state (in `STATE`). The agent's reply is authoritative: every `SettingsApplied` replaces it.
#[derive(Default)]
struct State {
    settings: Settings,
    warnings: Vec<Warning>,
    devices: Vec<mp_core::DeviceInfo>,
    /// Bound once to the Bridge and updated in place (no new model per frame).
    live_contacts: Rc<VecModel<LiveContact>>,
    gesture_log: Rc<VecModel<LogRow>>,
}

const GESTURE_LOG_LEN: usize = 20;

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
    STATE.with(|s| vm::write(&bridge, &s.borrow().settings));
    bridge.set_preview("".into());

    let weak = ui.as_weak();
    let tx: Sender<UiToAgent> = ipc_client::start(move |incoming| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                STATE.with(|s| on_incoming(&ui, &mut s.borrow_mut(), incoming));
            }
        });
    });

    {
        let tx = tx.clone();
        let weak = ui.as_weak();
        bridge.on_edited(move || {
            let Some(ui) = weak.upgrade() else { return };
            let settings =
                STATE.with(|s| vm::read(&ui.global::<Bridge<'_>>(), &s.borrow().settings));
            let _ = tx.send(UiToAgent::SetSettings {
                settings: Box::new(settings),
            });
        });
    }
    {
        let tx = tx.clone();
        bridge.on_set_binding(move |key, index| {
            let Some(action) = vm::action_from_index(index) else {
                log::info!("custom action editor not implemented yet [P3]");
                return;
            };
            let settings = STATE.with(|s| {
                let mut st = s.borrow().settings.clone();
                if let Some(slot) = vm::binding_mut(&mut st.bindings, &key) {
                    *slot = action;
                }
                st
            });
            let _ = tx.send(UiToAgent::SetSettings {
                settings: Box::new(settings),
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

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn on_incoming(ui: &AppWindow, st: &mut State, incoming: Incoming) {
    let b = ui.global::<Bridge<'_>>();
    match incoming {
        Incoming::Connected => b.set_connected(true),
        Incoming::Disconnected => b.set_connected(false),
        Incoming::Message(msg) => match msg {
            AgentToUi::Welcome { state, .. } => {
                st.settings = state.settings;
                st.warnings = state.warnings;
                st.devices = state.devices;
                b.set_cap_haptics(state.capabilities.haptics);
                b.set_cap_click_force(state.capabilities.click_force);
                apply_status(&b, &state.status);
                refresh(&b, st);
            }
            AgentToUi::SettingsApplied { settings, warnings } => {
                st.settings = *settings;
                st.warnings = warnings;
                refresh(&b, st);
            }
            AgentToUi::Status { status } => apply_status(&b, &status),
            AgentToUi::Devices { devices } => {
                st.devices = devices;
                refresh(&b, st);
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
                b.set_status_text(format!("{message_id}: {detail}").into());
            }
            AgentToUi::Activate => {
                // TODO [P3]: restore if minimised and SetForegroundWindow (winit `focus_window`).
                let _ = ui.window().show();
            }
        },
    }
}

fn refresh(b: &Bridge<'_>, st: &State) {
    vm::write(b, &st.settings);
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
    b.set_warnings_serial(b.get_warnings_serial().wrapping_add(1));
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
