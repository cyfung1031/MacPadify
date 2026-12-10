//! Connection to the agent. Reconnects every 2 s; incoming messages are applied on the UI thread.

use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, Sender};
use mp_ipc::{
    read_loop, write_message, AgentToUi, UiToAgent, Watchdog, HANDSHAKE_DEADLINE, PROTOCOL_VERSION,
};
use mp_platform::ipc::{connect, endpoint_name, Stream};

// Wraps `AgentToUi` unboxed: frames arrive per frame and boxing would allocate on every one.
#[allow(clippy::large_enum_variant)]
pub enum Incoming {
    Connected,
    Disconnected,
    Message(AgentToUi),
}

/// Returns the outgoing sender. `on_incoming` runs on the IPC thread; it must hop to the UI
/// thread itself (main.rs uses `slint::invoke_from_event_loop`).
pub fn start(on_incoming: impl Fn(Incoming) + Send + 'static) -> Sender<UiToAgent> {
    let (tx, rx) = unbounded::<UiToAgent>();
    std::thread::Builder::new()
        .name("ipc-client".into())
        .spawn(move || loop {
            match connect(&endpoint_name()) {
                Ok(stream) => {
                    discard_queued(&rx);
                    on_incoming(Incoming::Connected);
                    session(stream, &rx, &on_incoming);
                    on_incoming(Incoming::Disconnected);
                }
                Err(e) => log::debug!("agent not reachable: {e}"),
            }
            std::thread::sleep(Duration::from_secs(2));
        })
        .expect("spawn ipc client");
    tx
}

/// Drops messages queued before this connection opened. The window showed itself offline while
/// they were queued, so replaying them would apply edits the user could not make on screen and
/// could overwrite the agent's settings file with stale values (UI_DESIGN.md §7).
fn discard_queued<T>(rx: &Receiver<T>) -> usize {
    rx.try_iter().count()
}

fn session(stream: Box<dyn Stream>, rx: &Receiver<UiToAgent>, on_incoming: &impl Fn(Incoming)) {
    let mut writer = match stream.try_clone_box() {
        Ok(w) => w,
        Err(e) => {
            log::warn!("ipc clone failed: {e}");
            return;
        }
    };
    let mut reader = stream;
    // An agent that does not answer the Hello in time is treated as gone (review IPC-04).
    let watchdog = match reader.try_clone_box().and_then(|shutter| {
        Watchdog::arm(HANDSHAKE_DEADLINE, move || {
            log::warn!("agent did not answer the Hello within the deadline");
            let _ = shutter.shutdown();
        })
    }) {
        Ok(w) => w,
        Err(e) => {
            log::warn!("ipc watchdog failed: {e}");
            return;
        }
    };
    if write_message(
        &mut writer,
        &UiToAgent::Hello {
            protocol: PROTOCOL_VERSION,
        },
    )
    .is_err()
    {
        return;
    }
    // Writer: drain outgoing messages until the reader below sees the connection close. A failed
    // write shuts the stream down, so the reader ends too.
    let rx = rx.clone();
    let (stop_tx, stop_rx) = unbounded::<()>();
    let writer_thread = std::thread::spawn(move || {
        loop {
            crossbeam_channel::select! {
                recv(rx) -> msg => match msg {
                    Ok(msg) => if write_message(&mut writer, &msg).is_err() { break },
                    Err(_) => break,
                },
                recv(stop_rx) -> _ => break,
            }
        }
        let _ = writer.shutdown();
    });
    let reason = read_loop::<AgentToUi>(
        &mut reader,
        |msg| {
            on_incoming(Incoming::Message(msg));
            true
        },
        || watchdog.disarm(),
        |e, n| log::warn!("ipc read skipped an invalid message ({e}); occurrence {n} of its kind"),
    );
    log::debug!("agent connection ended: {reason:?}");
    let _ = reader.shutdown();
    let _ = stop_tx.send(());
    let _ = writer_thread.join();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_queued_while_offline_are_discarded_and_later_ones_kept() {
        let (tx, rx) = unbounded::<u32>();
        tx.send(1).unwrap();
        tx.send(2).unwrap();
        assert_eq!(discard_queued(&rx), 2);

        tx.send(3).unwrap();
        assert_eq!(rx.try_recv(), Ok(3));
        assert!(rx.try_recv().is_err());
    }
}
