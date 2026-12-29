//! Connection to the agent. Reconnects every 2 s; incoming messages are applied on the UI thread.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, Sender};
use mp_ipc::protocol::ERR_SETTINGS_UNRESPONSIVE;
use mp_ipc::{
    read_loop, write_message, AgentToUi, UiToAgent, Watchdog, HANDSHAKE_DEADLINE, PROTOCOL_VERSION,
};
use mp_platform::ipc::{connect, endpoint_name, Stream};

/// Value of the link while no connection is open. Connections are numbered from 1.
pub const NO_LINK: u64 = 0;

/// Whether an agent message ends this window. The agent drops a window that did not answer
/// `Activate` and sends `ERR_SETTINGS_UNRESPONSIVE` first (UI_DESIGN.md §7 "Frozen window").
pub fn ends_the_window(msg: &AgentToUi) -> bool {
    matches!(msg, AgentToUi::Error { message_id, .. } if message_id == ERR_SETTINGS_UNRESPONSIVE)
}

// Wraps `AgentToUi` unboxed: frames arrive per frame and boxing would allocate on every one.
#[allow(clippy::large_enum_variant)]
pub enum Incoming {
    /// A connection opened; the number identifies it for as long as the link stays up.
    Connected(u64),
    Disconnected,
    Message(AgentToUi),
}

/// A message for the agent and the connection it was meant for. The window stamps it with the
/// connection it knows; the writer sends it only on that one. So a message made from an old
/// connection's state never reaches a new one, however long it takes to get here.
pub type Outgoing = (u64, UiToAgent);

/// Returns the outgoing sender and the link. The link holds the number of the open connection, or
/// [`NO_LINK`]. The IPC thread changes it the moment the agent connection opens or drops, before
/// the window hears about it, so the window can refuse an edit that would go to a connection it
/// has not been welcomed on. `on_incoming` runs on the IPC thread; it must hop to the UI thread
/// itself (main.rs uses `slint::invoke_from_event_loop`).
pub fn start(
    on_incoming: impl Fn(Incoming) + Send + 'static,
) -> (Sender<Outgoing>, Arc<AtomicU64>) {
    let (tx, rx) = unbounded::<Outgoing>();
    let link = Arc::new(AtomicU64::new(NO_LINK));
    let thread_link = link.clone();
    std::thread::Builder::new()
        .name("ipc-client".into())
        .spawn(move || {
            let mut connections = 0u64;
            loop {
                match connect(&endpoint_name()) {
                    Ok(stream) => {
                        connections += 1;
                        connection(
                            &rx,
                            &thread_link,
                            connections,
                            stream,
                            &on_incoming,
                            session,
                        );
                    }
                    Err(e) => log::debug!("agent not reachable: {e}"),
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .expect("spawn ipc client");
    (tx, link)
}

/// One connection from open to close. Edits queued before it opened are dropped first, so they
/// are never replayed, and the window hears `Connected` only after that. The link is cleared
/// before `Disconnected`, so no edit is sent into a dead session once the window knows.
fn connection<S>(
    rx: &Receiver<Outgoing>,
    link: &AtomicU64,
    id: u64,
    stream: S,
    on_incoming: &dyn Fn(Incoming),
    session: impl FnOnce(S, &Receiver<Outgoing>, &AtomicU64, &dyn Fn(Incoming)),
) {
    discard_queued(rx);
    link.store(id, Ordering::SeqCst);
    on_incoming(Incoming::Connected(id));
    session(stream, rx, link, on_incoming);
    link.store(NO_LINK, Ordering::SeqCst);
    on_incoming(Incoming::Disconnected);
}

/// Drops messages queued before this connection opened. The window showed itself offline while
/// they were queued, so replaying them would apply edits the user could not make on screen and
/// could overwrite the agent's settings file with stale values (UI_DESIGN.md §7).
fn discard_queued<T>(rx: &Receiver<T>) -> usize {
    rx.try_iter().count()
}

/// Writes `msg` when it was meant for connection `id`; anything else is dropped. Returns whether
/// the connection still works.
fn send_on(id: u64, (meant_for, msg): Outgoing, writer: &mut impl std::io::Write) -> bool {
    if meant_for != id {
        log::warn!("a message for an earlier agent connection was dropped");
        return true;
    }
    write_message(writer, &msg).is_ok()
}

fn session(
    stream: Box<dyn Stream>,
    rx: &Receiver<Outgoing>,
    link: &AtomicU64,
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
            window: true,
        },
    )
    .is_err()
    {
        return;
    }
    // Writer: drain outgoing messages until the reader below sees the connection close. A failed
    // write shuts the stream down, so the reader ends too.
    let rx = rx.clone();
    let id = link.load(Ordering::SeqCst);
    let (stop_tx, stop_rx) = unbounded::<()>();
    let writer_thread = std::thread::spawn(move || {
        loop {
            crossbeam_channel::select! {
                recv(rx) -> msg => match msg {
                    Ok(msg) => if !send_on(id, msg, &mut writer) { break },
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
            if ends_the_window(&msg) {
                // Exit here on the IPC thread: the UI thread may be the frozen one. The log is
                // flushed first, because `process::exit` skips the normal shutdown.
                log::error!("the agent dropped this settings window as unresponsive; exiting");
                log::logger().flush();
                std::process::exit(3);
            }
            on_incoming(Incoming::Message(msg));
            true
        },
        || watchdog.disarm(),
        |e, n| log::warn!("ipc read skipped an invalid message ({e}); occurrence {n} of its kind"),
    );
    // The drop itself: from here no edit may be sent on this connection.
    link.store(NO_LINK, Ordering::SeqCst);
    log::debug!("agent connection ended: {reason:?}");
    let _ = reader.shutdown();
    let _ = stop_tx.send(());
    let _ = writer_thread.join();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_agents_unresponsive_error_ends_the_window() {
        let error = |id: &str| AgentToUi::Error {
            message_id: id.into(),
            detail: String::new(),
        };
        assert!(ends_the_window(&error(ERR_SETTINGS_UNRESPONSIVE)));
        assert!(!ends_the_window(&error("err-settings-open")));
        assert!(!ends_the_window(&AgentToUi::Activate { token: 1 }));
    }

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

    /// MP-22: an edit that was checked against connection 7 but queued only after connection 8 had
    /// opened and drained the queue. It must not be written; an edit made on 8 must.
    #[test]
    fn an_edit_for_an_earlier_connection_is_never_written() {
        let edit = |seq| UiToAgent::SetSettings {
            settings: Box::default(),
            seq: Some(seq),
        };
        let mut wire = Vec::new();
        assert!(send_on(8, (7, edit(1)), &mut wire));
        assert!(wire.is_empty(), "zero bytes reach the new session");
        assert!(send_on(8, (8, edit(2)), &mut wire));
        let sent = mp_ipc::read_message::<UiToAgent>(&mut wire.as_slice()).unwrap();
        assert_eq!(sent, Some(edit(2)));
    }

    #[test]
    fn a_connection_drops_edits_queued_before_it_and_reports_in_order() {
        use std::cell::RefCell;

        let (tx, rx) = unbounded::<Outgoing>();
        let link = AtomicU64::new(NO_LINK);
        // Queued while the agent was away: must not be replayed on this connection.
        tx.send((6, UiToAgent::SetPaused { paused: true })).unwrap();
        let events = RefCell::new(Vec::new());
        connection(
            &rx,
            &link,
            7,
            (),
            &|e| {
                events.borrow_mut().push(match e {
                    Incoming::Connected(7) => "connected",
                    Incoming::Connected(_) => "connected-other",
                    Incoming::Disconnected => "disconnected",
                    Incoming::Message(_) => "message",
                })
            },
            |(), rx, link, _| {
                assert!(
                    rx.is_empty(),
                    "stale edits must be dropped before the session"
                );
                assert_eq!(
                    link.load(Ordering::SeqCst),
                    7,
                    "the link names this connection during the session"
                );
                events.borrow_mut().push("session");
            },
        );
        assert_eq!(*events.borrow(), ["connected", "session", "disconnected"]);
        assert_eq!(
            link.load(Ordering::SeqCst),
            NO_LINK,
            "the link is down once the window hears Disconnected"
        );
    }
}
