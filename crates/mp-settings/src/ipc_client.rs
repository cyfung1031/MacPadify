//! Connection to the agent. Reconnects every 2 s; incoming messages are applied on the UI thread.

use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, Sender};
use mp_ipc::{
    read_message, write_message, AgentToUi, DecodeErrorPolicy, ReadAction, UiToAgent,
    PROTOCOL_VERSION,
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

fn session(stream: Box<dyn Stream>, rx: &Receiver<UiToAgent>, on_incoming: &impl Fn(Incoming)) {
    let mut writer = match stream.try_clone_box() {
        Ok(w) => w,
        Err(e) => {
            log::warn!("ipc clone failed: {e}");
            return;
        }
    };
    let mut reader = stream;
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
    // Writer: drain outgoing messages until the reader below sees the connection close.
    let rx = rx.clone();
    let (stop_tx, stop_rx) = unbounded::<()>();
    let writer_thread = std::thread::spawn(move || loop {
        crossbeam_channel::select! {
            recv(rx) -> msg => match msg {
                Ok(msg) => if write_message(&mut writer, &msg).is_err() { break },
                Err(_) => break,
            },
            recv(stop_rx) -> _ => break,
        }
    });
    let mut decode_errors = DecodeErrorPolicy::default();
    loop {
        match read_message::<AgentToUi>(&mut reader) {
            Ok(Some(msg)) => on_incoming(Incoming::Message(msg)),
            Ok(None) => break,
            Err(e) => match decode_errors.on_error(&e) {
                ReadAction::Continue(Some(n)) => {
                    log::warn!(
                        "ipc read skipped an invalid message ({e}); occurrence {n} of its kind"
                    );
                }
                ReadAction::Continue(None) => {}
                ReadAction::Stop => {
                    log::warn!("ipc read failed: {e}");
                    break;
                }
            },
        }
    }
    let _ = stop_tx.send(());
    let _ = writer_thread.join();
}
