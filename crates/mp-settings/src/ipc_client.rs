//! Connection to the agent. Reconnects every 2 s; incoming messages are applied on the UI thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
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

/// Returns the outgoing sender and the link flag, which is `true` while a session is open. The
/// IPC thread clears the flag the moment the agent is gone, before the window hears about it, so
/// the window can refuse an edit that would go nowhere. `on_incoming` runs on the IPC thread; it
/// must hop to the UI thread itself (main.rs uses `slint::invoke_from_event_loop`).
pub fn start(
    on_incoming: impl Fn(Incoming) + Send + 'static,
) -> (Sender<UiToAgent>, Arc<AtomicBool>) {
    let (tx, rx) = unbounded::<UiToAgent>();
    let link_up = Arc::new(AtomicBool::new(false));
    let thread_link = link_up.clone();
    std::thread::Builder::new()
        .name("ipc-client".into())
        .spawn(move || loop {
            match connect(&endpoint_name()) {
                Ok(stream) => connection(&rx, &thread_link, stream, &on_incoming, session),
                Err(e) => log::debug!("agent not reachable: {e}"),
            }
            std::thread::sleep(Duration::from_secs(2));
        })
        .expect("spawn ipc client");
    (tx, link_up)
}

/// One connection from open to close. Edits queued before it opened are dropped first, so they
/// are never replayed, and the window hears `Connected` only after that. The link flag is
/// cleared before `Disconnected`, so no edit is sent into a dead session once the window knows.
fn connection<S>(
    rx: &Receiver<UiToAgent>,
    link_up: &AtomicBool,
    stream: S,
    on_incoming: &dyn Fn(Incoming),
    session: impl FnOnce(S, &Receiver<UiToAgent>, &AtomicBool, &dyn Fn(Incoming)),
) {
    discard_queued(rx);
    link_up.store(true, Ordering::SeqCst);
    on_incoming(Incoming::Connected);
    session(stream, rx, link_up, on_incoming);
    link_up.store(false, Ordering::SeqCst);
    on_incoming(Incoming::Disconnected);
}

/// Drops messages queued before this connection opened. The window showed itself offline while
/// they were queued, so replaying them would apply edits the user could not make on screen and
/// could overwrite the agent's settings file with stale values (UI_DESIGN.md §7).
fn discard_queued<T>(rx: &Receiver<T>) -> usize {
    rx.try_iter().count()
}

fn session(
    stream: Box<dyn Stream>,
    rx: &Receiver<UiToAgent>,
    link_up: &AtomicBool,
    on_incoming: &dyn Fn(Incoming),
) {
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
    // The drop itself: from here no edit may be counted as sent to this agent.
    link_up.store(false, Ordering::SeqCst);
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

    #[test]
    fn a_connection_drops_edits_queued_before_it_and_reports_in_order() {
        use std::cell::RefCell;

        let (tx, rx) = unbounded::<UiToAgent>();
        let link_up = AtomicBool::new(false);
        // Queued while the agent was away: must not be replayed on this connection.
        tx.send(UiToAgent::SetPaused { paused: true }).unwrap();
        let events = RefCell::new(Vec::new());
        connection(
            &rx,
            &link_up,
            (),
            &|e| {
                events.borrow_mut().push(match e {
                    Incoming::Connected => "connected",
                    Incoming::Disconnected => "disconnected",
                    Incoming::Message(_) => "message",
                })
            },
            |(), rx, link, _| {
                assert!(
                    rx.is_empty(),
                    "stale edits must be dropped before the session"
                );
                assert!(
                    link.load(Ordering::SeqCst),
                    "the link is up during the session"
                );
                events.borrow_mut().push("session");
            },
        );
        assert_eq!(*events.borrow(), ["connected", "session", "disconnected"]);
        assert!(
            !link_up.load(Ordering::SeqCst),
            "the link is down once the window hears Disconnected"
        );
    }
}
