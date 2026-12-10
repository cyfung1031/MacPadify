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
                window: true,
            },
        )
        .unwrap();
        assert_eq!(
            server.join().unwrap(),
            Some(UiToAgent::Hello {
                protocol: PROTOCOL_VERSION,
                window: true,
            })
        );
        let _ = std::fs::remove_file(&name);
    }

    /// Review IPC-04 on a live socket: a client that connects and sends nothing is cut off by the
    /// handshake watchdog, whose `shutdown` unblocks the server's blocking read.
    #[test]
    fn handshake_watchdog_unblocks_a_silent_connection() {
        use mp_ipc::{read_loop, Reason, Watchdog};
        use std::time::{Duration, Instant};

        let name = std::env::temp_dir().join(format!("mp-ipc-wd-{}.sock", std::process::id()));
        let name = name.to_string_lossy().into_owned();
        let listener = Listener::bind(&name).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            let shutter = s.try_clone_box().unwrap();
            let start = Instant::now();
            let watchdog = Watchdog::arm(Duration::from_millis(100), move || {
                let _ = shutter.shutdown();
            })
            .unwrap();
            let mut got = 0;
            let reason = read_loop::<UiToAgent>(
                &mut s,
                |_| {
                    got += 1;
                    true
                },
                || watchdog.disarm(),
                |_, _| {},
            );
            (reason, got, start.elapsed())
        });
        // Connected, silent, and kept open well past the deadline.
        let c = connect(&name).unwrap();
        let (reason, got, took) = server.join().unwrap();
        drop(c);
        assert_eq!(reason, Reason::Closed, "shutdown reads as a closed stream");
        assert_eq!(got, 0);
        assert!(took >= Duration::from_millis(100), "{took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
        let _ = std::fs::remove_file(&name);
    }

    /// A client that completes the handshake in time keeps its connection past the deadline.
    #[test]
    fn handshake_watchdog_is_disarmed_by_a_valid_hello() {
        use mp_ipc::{read_loop, Reason, Watchdog};
        use std::time::Duration;

        let name = std::env::temp_dir().join(format!("mp-ipc-wd2-{}.sock", std::process::id()));
        let name = name.to_string_lossy().into_owned();
        let listener = Listener::bind(&name).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            let shutter = s.try_clone_box().unwrap();
            let watchdog = Watchdog::arm(Duration::from_millis(50), move || {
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
                || watchdog.disarm(),
                |_, _| {},
            );
            (reason, got)
        });
        let mut c = connect(&name).unwrap();
        write_message(
            &mut c,
            &UiToAgent::Hello {
                protocol: PROTOCOL_VERSION,
                window: true,
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        write_message(&mut c, &UiToAgent::SetPaused { paused: true }).unwrap();
        drop(c);
        let (reason, got) = server.join().unwrap();
        assert_eq!(reason, Reason::Closed);
        assert_eq!(
            got.len(),
            2,
            "the message after the deadline still arrived: {got:?}"
        );
    }
}
