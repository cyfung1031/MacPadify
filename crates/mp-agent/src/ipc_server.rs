//! IPC server thread: one reader + one writer thread per settings-UI client, plus the
//! handshake watchdog and frame-deadline helper threads that bound how long a client can stall.
//!
//! Capacity: a client holds one of [`MAX_CLIENTS`] slots until every handle to its connection is
//! closed, and the next client is accepted only once a slot is free. On Windows the slots are also
//! the pipe's instances, so accepting earlier could only fail.
//!
//! End of a connection: when the agent lets go of a client ([`Closer::finish`]), the writer sends
//! what is queued, and the client gets [`LINGER`], counted from that moment, to read it and hang up.
//! Then the connection is cut, also under a write in progress. (A Windows pipe discards unread data
//! when the server disconnects.) A client that is evicted because it does not read is cut at once
//! ([`Closer::close`]).

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, Sender, TryRecvError};
use mp_ipc::{
    read_loop, write_message, AgentToUi, FrameDeadline, UiToAgent, Watchdog, FRAME_DEADLINE,
    HANDSHAKE_DEADLINE,
};
use mp_platform::ipc::{endpoint_name, Listener, Stream};

use crate::app::CLIENT_QUEUE;
use crate::msg::{AgentMsg, ClientId};

/// A settings window plus a few one-shot launchers; the next one waits for a free slot.
const MAX_CLIENTS: usize = 4;
/// How long a client may take, from its removal, to read what is queued and hang up.
pub const LINGER: Duration = Duration::from_secs(2);
/// Pause after a failed accept, doubled per failure in a row up to the maximum.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(5);

/// Ends a client's connection, from any thread and whatever its own threads are doing. Dropping it
/// cuts the connection too, so none can be forgotten.
pub struct Closer {
    cut: Box<dyn Fn() + Send>,
    /// Disconnected once the client has hung up.
    hung_up: Receiver<()>,
}

impl Closer {
    /// A closer that runs `cut`. `hung_up` is disconnected when the client has gone.
    pub fn new(cut: impl Fn() + Send + 'static, hung_up: Receiver<()>) -> Self {
        Closer {
            cut: Box::new(cut),
            hung_up,
        }
    }

    /// Ends the connection in both directions now.
    pub fn close(self) {}

    /// Ends the connection once the client has hung up, and after `limit` in any case. Never
    /// blocks. The caller drops the client's queue, so nothing more is sent.
    pub fn finish(self, limit: Duration) {
        if self.hung_up.try_recv() == Err(TryRecvError::Disconnected) {
            return;
        }
        // Without a thread to wait, the closure and this closer in it are dropped: cut at once.
        let waiting = std::thread::Builder::new()
            .name("ipc-linger".into())
            .spawn(move || {
                let _ = self.hung_up.recv_timeout(limit);
                drop(self);
            });
        if let Err(e) = waiting {
            log::warn!("cannot wait for an ipc client to hang up: {e}");
        }
    }
}

impl Drop for Closer {
    fn drop(&mut self) {
        (self.cut)()
    }
}

/// One of the [`MAX_CLIENTS`] slots; free again when dropped.
struct Slot(Sender<()>);

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = self.0.try_send(());
    }
}

/// A handle to a client's connection. The slot is dropped after the stream (field order), so it
/// is free only once the last handle has really closed.
struct Handle {
    stream: Box<dyn Stream>,
    slot: Arc<Slot>,
}

impl Handle {
    fn try_clone(&self) -> io::Result<Handle> {
        Ok(Handle {
            stream: self.stream.try_clone_box()?,
            slot: self.slot.clone(),
        })
    }

    fn shutdown(&self) {
        let _ = self.stream.shutdown();
    }
}

impl Read for Handle {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buf)
    }
}

impl Write for Handle {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

pub fn spawn(agent: Sender<AgentMsg>) -> io::Result<()> {
    let name = endpoint_name();
    let listener = Listener::bind(&name)?;
    log::info!("ipc listening on {name}");
    std::thread::Builder::new()
        .name("ipc-accept".into())
        .spawn(move || serve(|| listener.accept(), &agent))?;
    Ok(())
}

/// Accepts clients until the agent is gone.
fn serve(accept: impl Fn() -> io::Result<Box<dyn Stream>>, agent: &Sender<AgentMsg>) {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let (free_tx, free) = bounded(MAX_CLIENTS);
    for _ in 0..MAX_CLIENTS {
        let _ = free_tx.send(());
    }
    let mut failures = 0u32;
    // `free_tx` lives as long as this loop, so waiting for a slot never fails.
    while free.recv().is_ok() {
        let slot = Arc::new(Slot(free_tx.clone()));
        let stream = match accept() {
            Ok(s) => s,
            Err(e) => {
                failures = failures.saturating_add(1);
                if failures.is_power_of_two() {
                    log::warn!("ipc accept failed ({failures} in a row): {e}");
                }
                let pause = ACCEPT_BACKOFF.saturating_mul(1 << (failures - 1).min(7));
                std::thread::sleep(pause.min(ACCEPT_BACKOFF_MAX));
                continue;
            }
        };
        failures = 0;
        let client = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        match start_client(client, Handle { stream, slot }, agent) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => log::warn!("ipc client {client}: cannot be served: {e}"),
        }
    }
}

/// Starts the threads of one client. `Ok(false)` when the agent is gone.
fn start_client(client: ClientId, reader: Handle, agent: &Sender<AgentMsg>) -> io::Result<bool> {
    let writer = reader.try_clone()?;
    // A client that does not complete the handshake in time is cut off, so a silent connection
    // cannot hold one of the MAX_CLIENTS slots (review IPC-04).
    let shutter = reader.try_clone()?;
    let watchdog = Watchdog::arm(HANDSHAKE_DEADLINE, move || {
        log::warn!("ipc client {client}: no Hello within the deadline; disconnecting");
        shutter.shutdown();
    })?;
    let closer = reader.try_clone()?;
    // After the handshake, a client that stops halfway through a frame is cut off too, for the
    // same reason.
    let shutter = reader.try_clone()?;
    let mut reader = FrameDeadline::new(reader, FRAME_DEADLINE, move || {
        log::warn!("ipc client {client}: frame not finished within the deadline; disconnecting");
        shutter.shutdown();
    })?;
    let (tx, rx) = bounded::<AgentToUi>(CLIENT_QUEUE);
    let (connected, hung_up) = bounded::<()>(0);
    let closer = Closer::new(move || closer.shutdown(), hung_up);
    if agent
        .send(AgentMsg::ClientConnected { client, tx, closer })
        .is_err()
    {
        return Ok(false);
    }
    std::thread::spawn(move || write_loop(client, writer, &rx));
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
        reader.get_mut().shutdown();
        // First, so the agent sees that nobody is left to wait for.
        drop(connected);
        let _ = agent.send(AgentMsg::ClientGone { client });
    });
    Ok(true)
}

/// Sends what the agent queues for a client. Ends when the agent lets go of the client (its
/// [`Closer`] then ends the connection) or a write fails, which ends the connection here.
fn write_loop(client: ClientId, mut writer: Handle, rx: &Receiver<AgentToUi>) {
    for msg in rx {
        if let Err(e) = write_message(&mut writer, &msg) {
            log::debug!("ipc client {client} write ended: {e}");
            writer.shutdown();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex};
    use std::time::Instant;

    /// One end of a connection whose reads and writes block until it is shut down, or until the
    /// test lets the peer "read" (`accept_writes`).
    #[derive(Clone, Default)]
    struct Stalled(Arc<(Mutex<StalledState>, Condvar)>);

    #[derive(Default)]
    struct StalledState {
        closed: bool,
        hung_up: bool,
        accept_writes: bool,
        written: usize,
        writing: bool,
        /// What the client sends before it goes quiet.
        incoming: Vec<u8>,
    }

    impl Stalled {
        fn update(&self, f: impl FnOnce(&mut StalledState)) {
            f(&mut self.0 .0.lock().unwrap());
            self.0 .1.notify_all();
        }
        fn wait(&self, what: &str, f: impl Fn(&StalledState) -> bool) {
            let state = self.0 .0.lock().unwrap();
            let (_state, t) = self
                .0
                 .1
                .wait_timeout_while(state, Duration::from_secs(5), |s| !f(s))
                .unwrap();
            assert!(!t.timed_out(), "{what}");
        }
    }

    impl Read for Stalled {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let state = self.0 .0.lock().unwrap();
            let mut state = self
                .0
                 .1
                .wait_while(state, |s| !s.closed && !s.hung_up && s.incoming.is_empty())
                .unwrap();
            let n = buf.len().min(state.incoming.len());
            buf[..n].copy_from_slice(&state.incoming[..n]);
            state.incoming.drain(..n);
            Ok(n)
        }
    }

    impl Write for Stalled {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.update(|s| s.writing = true);
            let state = self.0 .0.lock().unwrap();
            let mut state = self
                .0
                 .1
                .wait_while(state, |s| !s.closed && !s.accept_writes)
                .unwrap();
            if state.closed {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            state.written += buf.len();
            self.0 .1.notify_all();
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Stream for Stalled {
        fn try_clone_box(&self) -> io::Result<Box<dyn Stream>> {
            Ok(Box::new(self.clone()))
        }
        fn shutdown(&self) -> io::Result<()> {
            self.update(|s| s.closed = true);
            Ok(())
        }
    }

    /// Runs `serve` on streams handed over a channel; counts the accept calls.
    fn server() -> (Sender<Stalled>, Receiver<AgentMsg>, Arc<AtomicU64>) {
        let (streams, incoming) = bounded::<Stalled>(16);
        let (agent, messages) = bounded(64);
        let calls = Arc::new(AtomicU64::new(0));
        let counted = calls.clone();
        std::thread::spawn(move || {
            serve(
                || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    match incoming.recv() {
                        Ok(s) => Ok(Box::new(s) as Box<dyn Stream>),
                        Err(_) => Err(io::ErrorKind::Other.into()),
                    }
                },
                &agent,
            )
        });
        (streams, messages, calls)
    }

    type Connected = (ClientId, Sender<AgentToUi>, Closer);

    fn connected(messages: &Receiver<AgentMsg>, wait: Duration) -> Option<Connected> {
        let deadline = Instant::now() + wait;
        while let Ok(msg) = messages.recv_deadline(deadline) {
            if let AgentMsg::ClientConnected { client, tx, closer } = msg {
                return Some((client, tx, closer));
            }
        }
        None
    }

    fn error() -> AgentToUi {
        AgentToUi::Error {
            message_id: "err-settings-open".into(),
            detail: String::new(),
        }
    }

    const SOON: Duration = Duration::from_secs(5);

    /// MP-19: with every slot taken the listener is left alone, and a freed slot is used again.
    #[test]
    fn nothing_is_accepted_at_capacity_until_a_client_has_closed() {
        let (streams, messages, calls) = server();
        let mut clients = Vec::new();
        for _ in 0..=MAX_CLIENTS {
            let s = Stalled::default();
            streams.send(s.clone()).unwrap();
            clients.push(s);
        }
        let mut held: Vec<Connected> = (0..MAX_CLIENTS)
            .map(|_| connected(&messages, SOON).expect("a free slot"))
            .collect();
        assert!(connected(&messages, Duration::from_millis(200)).is_none());
        assert_eq!(calls.load(Ordering::SeqCst), MAX_CLIENTS as u64);

        clients[0].update(|s| s.hung_up = true);
        // The agent still holds a handle: the pipe instance is not free yet.
        assert!(connected(&messages, Duration::from_millis(200)).is_none());
        drop(held.remove(0));
        assert!(connected(&messages, SOON).is_some(), "the slot is reused");
    }

    #[test]
    fn a_failing_listener_is_not_polled_in_a_busy_loop() {
        let (streams, _messages, calls) = server();
        drop(streams);
        std::thread::sleep(Duration::from_millis(500));
        let n = calls.load(Ordering::SeqCst);
        assert!((1..=5).contains(&n), "{n} accepts in half a second");
    }

    /// MP-21: closing an evicted client ends a write in progress and frees everything.
    #[test]
    fn eviction_unblocks_a_stuck_writer_and_frees_the_slot() {
        let (streams, messages, _) = server();
        let mut evicted = Vec::new();
        for _ in 0..MAX_CLIENTS {
            let s = Stalled::default();
            streams.send(s.clone()).unwrap();
            let (_, tx, closer) = connected(&messages, SOON).unwrap();
            tx.send(error()).unwrap();
            s.wait("the writer is stuck in a write", |s| s.writing);
            evicted.push((tx, closer));
        }
        for (tx, closer) in evicted {
            drop(tx);
            closer.close();
        }
        for _ in 0..MAX_CLIENTS {
            streams.send(Stalled::default()).unwrap();
            let (_, _, closer) = connected(&messages, SOON).expect("the slot is free again");
            closer.close();
        }
    }

    /// MP-20 on the real transport (a named pipe on Windows, which discards unread data when the
    /// server disconnects): a client that is slow to read still gets the final error, then EOF.
    #[test]
    fn a_slow_client_reads_its_final_error_over_the_real_transport() {
        use mp_platform::ipc::connect;
        let name = format!("{}-final-{}", endpoint_name(), std::process::id());
        let listener = Listener::bind(&name).unwrap();
        let (agent, messages) = bounded(64);
        std::thread::spawn(move || serve(|| listener.accept(), &agent));
        let mut client = connect(&name).unwrap();
        let (_, tx, closer) = connected(&messages, SOON).unwrap();
        tx.send(error()).unwrap();
        drop(tx);
        closer.finish(LINGER);
        std::thread::sleep(Duration::from_millis(500));
        let got = mp_ipc::read_message::<AgentToUi>(&mut client).unwrap();
        assert_eq!(got, Some(error()));
        drop(client);
    }

    /// MP-20: after the last message the connection stays up until the client hangs up.
    #[test]
    fn the_last_message_can_be_read_before_the_connection_is_cut() {
        let (streams, messages, _) = server();
        let s = Stalled::default();
        s.update(|s| s.accept_writes = true);
        streams.send(s.clone()).unwrap();
        let (_, tx, closer) = connected(&messages, SOON).unwrap();
        tx.send(error()).unwrap();
        drop(tx);
        closer.finish(Duration::from_secs(60));
        s.wait("the message is sent", |s| s.written > 0);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!s.0 .0.lock().unwrap().closed, "still readable");
        s.update(|s| s.hung_up = true);
        s.wait("cut once it was read", |s| s.closed);
    }

    /// MP-20: a client that said hello stops reading in the middle of a message while its queue has
    /// room. Removing it ends the write, although nobody cuts the connection by hand, and the next
    /// client gets the slot; the other clients stay.
    #[test]
    fn a_removed_client_stuck_in_a_write_frees_its_slot_in_time() {
        let limit = Duration::from_millis(300);
        let (streams, messages, _) = server();
        let mut clients = Vec::new();
        for _ in 0..MAX_CLIENTS {
            let s = Stalled::default();
            let mut hello = Vec::new();
            write_message(&mut hello, &crate::launcher_hello()).unwrap();
            s.update(|s| s.incoming = hello);
            streams.send(s.clone()).unwrap();
            clients.push((s, connected(&messages, SOON).unwrap()));
            assert!(matches!(
                messages.recv_timeout(SOON),
                Ok(AgentMsg::Ui {
                    msg: UiToAgent::Hello { .. },
                    ..
                })
            ));
        }
        let (stuck, (_, tx, closer)) = clients.remove(0);
        tx.send(error()).unwrap();
        stuck.wait("the writer is stuck in a write", |s| s.writing);
        tx.send(error()).unwrap();

        streams.send(Stalled::default()).unwrap();
        let removed = Instant::now();
        drop(tx);
        closer.finish(limit);
        assert!(removed.elapsed() < limit, "the agent does not wait");
        assert!(connected(&messages, SOON).is_some(), "the slot is reused");
        let took = removed.elapsed();
        assert!(took >= limit && took < limit * 5, "{took:?}");
        for (s, _) in &clients {
            assert!(!s.0 .0.lock().unwrap().closed, "the others stay");
        }
    }
}
