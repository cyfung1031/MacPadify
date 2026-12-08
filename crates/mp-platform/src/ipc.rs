//! Local byte stream between the agent and the settings UI (protocol: `mp-ipc`).
//! Windows: per-session named pipe (`windows/pipe.rs`). Unix (macOS dev loop): Unix socket.

use std::io;

/// Bidirectional byte stream; clone the handle to read and write from different threads.
pub trait Stream: io::Read + io::Write + Send {
    fn try_clone_box(&self) -> io::Result<Box<dyn Stream>>;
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
}
