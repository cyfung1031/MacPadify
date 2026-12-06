//! IPC server thread: one reader + one writer thread per settings-UI client.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use crossbeam_channel::{bounded, Sender};
use mp_ipc::{read_message, write_message, AgentToUi, DecodeErrorPolicy, ReadAction, UiToAgent};
use mp_platform::ipc::{endpoint_name, Listener};

use crate::app::CLIENT_QUEUE;
use crate::msg::AgentMsg;

/// A settings window plus a few one-shot launchers; anything beyond is refused.
const MAX_CLIENTS: usize = 4;

pub fn spawn(agent: Sender<AgentMsg>) -> std::io::Result<()> {
    let name = endpoint_name();
    let listener = Listener::bind(&name)?;
    log::info!("ipc listening on {name}");
    std::thread::Builder::new()
        .name("ipc-accept".into())
        .spawn(move || {
            static NEXT_ID: AtomicU64 = AtomicU64::new(1);
            let live = Arc::new(AtomicUsize::new(0));
            loop {
                let stream = match listener.accept() {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("ipc accept failed: {e}");
                        continue;
                    }
                };
                if live.load(Ordering::Acquire) >= MAX_CLIENTS {
                    log::warn!("ipc: refusing client, {MAX_CLIENTS} already connected");
                    continue;
                }
                let client = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                let mut reader = stream;
                let mut writer = match reader.try_clone_box() {
                    Ok(w) => w,
                    Err(e) => {
                        log::warn!("ipc clone failed: {e}");
                        continue;
                    }
                };
                let (tx, rx) = bounded::<AgentToUi>(CLIENT_QUEUE);
                if agent
                    .send(AgentMsg::ClientConnected { client, tx })
                    .is_err()
                {
                    return;
                }
                live.fetch_add(1, Ordering::AcqRel);
                let live = live.clone();
                std::thread::spawn(move || {
                    for msg in rx {
                        if let Err(e) = write_message(&mut writer, &msg) {
                            log::debug!("ipc client {client} write ended: {e}");
                            break;
                        }
                    }
                });
                let agent = agent.clone();
                std::thread::spawn(move || {
                    let mut decode_errors = DecodeErrorPolicy::default();
                    loop {
                        match read_message::<UiToAgent>(&mut reader) {
                            Ok(Some(msg)) => {
                                if agent.send(AgentMsg::Ui { client, msg }).is_err() {
                                    break;
                                }
                            }
                            Ok(None) => break,
                            Err(e) => match decode_errors.on_error(&e) {
                                ReadAction::Continue(Some(n)) => log::warn!(
                                    "ipc client {client} sent an invalid message ({e}); occurrence {n} of its kind"
                                ),
                                ReadAction::Continue(None) => {}
                                ReadAction::Stop => {
                                    log::warn!("ipc client {client} stream failed: {e}");
                                    break;
                                }
                            },
                        }
                    }
                    live.fetch_sub(1, Ordering::AcqRel);
                    let _ = agent.send(AgentMsg::ClientGone { client });
                });
            }
        })?;
    Ok(())
}
