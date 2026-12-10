//! Local byte stream between the agent and the settings UI (protocol: `mp-ipc`).
//! Windows: per-session named pipe (`windows/pipe.rs`). Unix (macOS dev loop): Unix socket.

use std::io;

/// Bidirectional byte stream; clone the handle to read and write from different threads.
pub trait Stream: io::Read + io::Write + Send {
    fn try_clone_box(&self) -> io::Result<Box<dyn Stream>>;

    /// Ends the connection in both directions, from any clone: a read or write blocked on
    /// another clone returns (EOF or an error). Used to enforce the handshake deadline and to
    /// close the reader and writer together (review IPC-04).
    fn shutdown(&self) -> io::Result<()>;
}

#[cfg(windows)]
pub use crate::windows::pipe::{connect, endpoint_name, Listener};
#[cfg(unix)]
pub use unix::{connect, endpoint_name, Listener};

#[cfg(unix)]
mod unix {
    use std::io;
    use std::os::unix::net::{UnixListener, UnixStream};

    use super::Stream;

    /// One endpoint per user (the dev loop has no sessions to separate).
    pub fn endpoint_name() -> String {
        let user = std::env::var("USER").unwrap_or_else(|_| "default".into());
        std::env::temp_dir()
            .join(format!("macpadify-{user}.sock"))
            .to_string_lossy()
            .into_owned()
    }

    impl Stream for UnixStream {
        fn try_clone_box(&self) -> io::Result<Box<dyn Stream>> {
            Ok(Box::new(self.try_clone()?))
        }

        fn shutdown(&self) -> io::Result<()> {
            UnixStream::shutdown(self, std::net::Shutdown::Both)
        }
    }

    pub struct Listener(UnixListener);

    impl Listener {
        pub fn bind(name: &str) -> io::Result<Self> {
            let _ = std::fs::remove_file(name);
            Ok(Listener(UnixListener::bind(name)?))
        }

        pub fn accept(&self) -> io::Result<Box<dyn Stream>> {
            Ok(Box::new(self.0.accept()?.0))
        }
    }

    pub fn connect(name: &str) -> io::Result<Box<dyn Stream>> {
        Ok(Box::new(UnixStream::connect(name)?))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use mp_ipc::{read_message, write_message, UiToAgent, PROTOCOL_VERSION};

    #[test]
    fn unix_socket_roundtrip() {
        let name = std::env::temp_dir().join(format!("mp-ipc-test-{}.sock", std::process::id()));
        let name = name.to_string_lossy().into_owned();
        let listener = Listener::bind(&name).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            read_message::<UiToAgent>(&mut s).unwrap()
        });
        let mut c = connect(&name).unwrap();
        write_message(
            &mut c,
            &UiToAgent::Hello {
                protocol: PROTOCOL_VERSION,
            },
        )
        .unwrap();
        assert_eq!(
            server.join().unwrap(),
            Some(UiToAgent::Hello {
                protocol: PROTOCOL_VERSION
            })
        );
        let _ = std::fs::remove_file(&name);
    }

    use mp_ipc::{read_loop, Reason, Watchdog};
    use std::time::{Duration, Instant};

    const LONG: Duration = Duration::from_secs(60);

    type Server = std::thread::JoinHandle<(Reason, Vec<UiToAgent>, Duration)>;

    /// Accepts one connection on a fresh socket named after `tag` and runs the agent's read loop
    /// on it with the given deadlines. Returns the client end and the server thread, whose result
    /// is the reason, the delivered messages and how long the connection lasted.
    fn serve(tag: &str, handshake: Duration, frame: Duration) -> (Box<dyn Stream>, Server) {
        let name = std::env::temp_dir().join(format!("mp-ipc-{tag}-{}.sock", std::process::id()));
        let name = name.to_string_lossy().into_owned();
        let listener = Listener::bind(&name).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            let shutter = s.try_clone_box().unwrap();
            let start = Instant::now();
            let watchdog = Watchdog::start(handshake, frame, move |_| {
                let _ = shutter.shutdown();
            })
            .unwrap();
            let mut got = Vec::new();
            let reason = read_loop::<UiToAgent>(
                &mut s,
                |m| {
                    got.push(m);
                    true
                },
                &watchdog,
                |_, _| {},
            );
            (reason, got, start.elapsed())
        });
        let c = connect(&name).unwrap();
        let _ = std::fs::remove_file(&name);
        (c, server)
    }

    fn hello() -> UiToAgent {
        UiToAgent::Hello {
            protocol: PROTOCOL_VERSION,
        }
    }

    /// Review IPC-04 on a live socket: a client that connects and sends nothing is cut off by the
    /// handshake watchdog, whose `shutdown` unblocks the server's blocking read.
    #[test]
    fn handshake_watchdog_unblocks_a_silent_connection() {
        let (c, server) = serve("wd", Duration::from_millis(100), LONG);
        // Connected, silent, and kept open well past the deadline.
        let (reason, got, took) = server.join().unwrap();
        drop(c);
        assert_eq!(reason, Reason::HandshakeDeadline);
        assert!(got.is_empty());
        assert!(took >= Duration::from_millis(100), "{took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    /// A client that completes the handshake in time keeps its connection past the deadline.
    #[test]
    fn handshake_watchdog_is_disarmed_by_a_valid_hello() {
        let (mut c, server) = serve("wd2", Duration::from_millis(50), LONG);
        write_message(&mut c, &hello()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        write_message(&mut c, &UiToAgent::SetPaused { paused: true }).unwrap();
        drop(c);
        let (reason, got, _) = server.join().unwrap();
        assert_eq!(reason, Reason::Closed);
        assert_eq!(
            got.len(),
            2,
            "the message after the deadline still arrived: {got:?}"
        );
    }

    /// Regression (IPC-04 residual): after the handshake, a client that sends a frame header and
    /// part of the body, then goes silent while keeping the socket open, used to block the reader
    /// (and hold a client slot) forever. The frame deadline now ends the connection.
    #[test]
    fn a_partial_frame_followed_by_silence_ends_the_connection_within_a_bound() {
        let frame = Duration::from_millis(150);
        for (tag, cut) in [("pf-body", 7), ("pf-header", 2)] {
            let (mut c, server) = serve(tag, LONG, frame);
            write_message(&mut c, &hello()).unwrap();
            // Idle between frames for longer than the frame deadline: that is allowed.
            std::thread::sleep(frame * 2);
            let mut partial = Vec::new();
            write_message(&mut partial, &UiToAgent::SetPaused { paused: true }).unwrap();
            let sent = Instant::now();
            c.write_all(&partial[..cut]).unwrap();
            c.flush().unwrap();
            // Keep the connection open and silent; the server must not wait for us.
            let (reason, got, _) = server.join().unwrap();
            let took = sent.elapsed();
            drop(c);
            assert_eq!(reason, Reason::FrameDeadline, "{tag}");
            assert_eq!(got, vec![hello()], "{tag}");
            assert!(took >= frame, "{tag}: {took:?}");
            assert!(took < frame + Duration::from_secs(3), "{tag}: {took:?}");
        }
    }

    /// The frame deadline does not cut off an established client that is merely idle.
    #[test]
    fn an_idle_established_connection_outlives_the_frame_deadline() {
        let frame = Duration::from_millis(30);
        let (mut c, server) = serve("idle", Duration::from_millis(50), frame);
        write_message(&mut c, &hello()).unwrap();
        for _ in 0..3 {
            std::thread::sleep(frame * 4);
            write_message(&mut c, &UiToAgent::SetPaused { paused: true }).unwrap();
        }
        drop(c);
        let (reason, got, _) = server.join().unwrap();
        assert_eq!(reason, Reason::Closed);
        assert_eq!(got.len(), 4, "{got:?}");
    }
}
