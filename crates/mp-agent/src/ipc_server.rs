//! IPC server thread: one reader + one writer thread per settings-UI client, plus the
//! handshake watchdog and frame-deadline helper threads that bound how long a client can stall.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use crossbeam_channel::{bounded, Sender};
use mp_ipc::{
    read_loop, write_message, AgentToUi, FrameDeadline, UiToAgent, Watchdog, FRAME_DEADLINE,
    HANDSHAKE_DEADLINE,
};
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
                let reader = stream;
                let mut writer = match reader.try_clone_box() {
                    Ok(w) => w,
                    Err(e) => {
                        log::warn!("ipc clone failed: {e}");
                        continue;
                    }
                };
                let shutter = match reader.try_clone_box() {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("ipc clone failed: {e}");
                        continue;
                    }
                };
                // A client that does not complete the handshake in time is cut off, so a silent
                // connection cannot hold one of the MAX_CLIENTS slots (review IPC-04).
                let watchdog = match Watchdog::arm(HANDSHAKE_DEADLINE, move || {
                    log::warn!("ipc client {client}: no Hello within the deadline; disconnecting");
                    let _ = shutter.shutdown();
                }) {
                    Ok(w) => w,
                    Err(e) => {
                        log::warn!("ipc watchdog failed: {e}");
                        continue;
                    }
                };
                // After the handshake, a client that stops halfway through a frame is cut off
                // too, for the same reason.
                let frame_shutter = match reader.try_clone_box() {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("ipc clone failed: {e}");
                        continue;
                    }
                };
                let mut reader = match FrameDeadline::new(reader, FRAME_DEADLINE, move || {
                    log::warn!("ipc client {client}: frame not finished within the deadline; disconnecting");
                    let _ = frame_shutter.shutdown();
                }) {
                    Ok(r) => r,
                    Err(e) => {
                        log::warn!("ipc frame deadline failed: {e}");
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
                // Writer: ends when the agent drops the client (ClientGone, or it stopped reading)
                // or a write fails. Either way the stream is shut down, so the reader ends too.
                std::thread::spawn(move || {
                    for msg in rx {
                        if let Err(e) = write_message(&mut writer, &msg) {
                            log::debug!("ipc client {client} write ended: {e}");
                            break;
                        }
                    }
                    let _ = writer.shutdown();
                });
                let agent = agent.clone();
                std::thread::spawn(move || {
                    let reason = read_loop::<UiToAgent>(
                        &mut reader,
                        |msg| agent.send(AgentMsg::Ui { client, msg }).is_ok(),
                        || watchdog.disarm(),
                        |e, n| {
                            log::warn!(
                                "ipc client {client} sent an invalid message ({e}); occurrence {n} of its kind"
                            )
                        },
                    );
                    log::debug!("ipc client {client} disconnected: {reason:?}");
                    let _ = reader.get_mut().shutdown();
                    live.fetch_sub(1, Ordering::AcqRel);
                    let _ = agent.send(AgentMsg::ClientGone { client });
                });
            }
        })?;
    Ok(())
}
