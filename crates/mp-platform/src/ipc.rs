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
    use std::fs::{self, DirBuilder, OpenOptions};
    use std::io;
    use std::os::unix::fs::{
        DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt,
    };
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use super::Stream;

    /// Socket file name inside the per-user endpoint directory.
    const SOCKET_FILE: &str = "macpadify.sock";

    /// How long one write to the peer may block. A peer that stops reading would otherwise hold
    /// its writer thread in `write` forever. Once that write fails, the writer shuts the stream
    /// down, which also ends the reader and frees the client slot (ARCHITECTURE.md §8).
    const WRITE_DEADLINE: Duration = Duration::from_secs(5);

    /// Endpoint of the agent for this user: `<temp dir>/macpadify-<user>/macpadify.sock`.
    ///
    /// The socket name is predictable, so the private directory is what keeps other local users
    /// out: see `ensure_private_dir`.
    pub fn endpoint_name() -> String {
        let user = user_component(std::env::var("USER").ok().as_deref());
        std::env::temp_dir()
            .join(format!("macpadify-{user}"))
            .join(SOCKET_FILE)
            .to_string_lossy()
            .into_owned()
    }

    /// `USER` as a path component: at most 32 characters of `[A-Za-z0-9_-]`, anything else
    /// replaced by `_`, so it cannot add separators or `..`. Unset or empty means `default`.
    fn user_component(user: Option<&str>) -> String {
        let user = user.filter(|u| !u.is_empty()).unwrap_or("default");
        user.chars()
            .take(32)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    /// Checks that `dir` is a private directory of the current user, and creates it (mode 0700)
    /// when `create` is set. It is refused unless it is a real directory (not a symlink), has mode
    /// 0700, and is owned by the user running this process.
    ///
    /// Ownership is measured, not assumed: a probe file is created in `dir`, and its owner (the
    /// effective uid) must equal the directory's owner. Creating the probe also fails in a
    /// directory the user cannot write. The check needs no `unsafe` (std has no `geteuid`, and
    /// `unsafe` is confined to `windows/`, ARCHITECTURE.md §3).
    fn ensure_private_dir(dir: &Path, create: bool) -> io::Result<()> {
        if create {
            match DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        // `symlink_metadata` does not follow a link, so a symlink in place of the directory is
        // refused rather than used.
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || (meta.mode() & 0o777) != 0o700 {
            return Err(refused(dir, "must be a directory with mode 0700"));
        }
        static PROBES: AtomicU64 = AtomicU64::new(0);
        let probe = dir.join(format!(
            ".probe-{}-{}",
            std::process::id(),
            PROBES.fetch_add(1, Ordering::Relaxed)
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&probe)?;
        let owner = file.metadata();
        drop(file);
        let _ = fs::remove_file(&probe);
        if owner?.uid() != meta.uid() {
            return Err(refused(dir, "is not owned by the current user"));
        }
        Ok(())
    }

    fn refused(dir: &Path, why: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to use {}: it {why}", dir.display()),
        )
    }

    /// The directory a socket path lives in. A bare name has none, and is refused.
    fn parent(path: &Path) -> io::Result<&Path> {
        match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => Ok(dir),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no directory", path.display()),
            )),
        }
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
        /// Binds the listening socket at `name`, which must sit in a private directory (created
        /// here if missing). A stale socket left by an earlier run is replaced. Anything else at
        /// that path is an error and is not removed. The socket file is made owner-only.
        pub fn bind(name: &str) -> io::Result<Self> {
            let path = Path::new(name);
            ensure_private_dir(parent(path)?, true)?;
            match fs::symlink_metadata(path) {
                Ok(m) if m.file_type().is_socket() => fs::remove_file(path)?,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "{} exists and is not a socket; not removing it",
                            path.display()
                        ),
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let listener = UnixListener::bind(path)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            Ok(Listener(listener))
        }

        /// Accepts one client. Its writes give up after `WRITE_DEADLINE` (5 s).
        pub fn accept(&self) -> io::Result<Box<dyn Stream>> {
            let (stream, _) = self.0.accept()?;
            stream.set_write_timeout(Some(WRITE_DEADLINE))?;
            Ok(Box::new(stream))
        }
    }

    /// Connects to the agent at `name`. Refused unless the socket's directory is private, so a
    /// socket that another user planted in a shared directory is never used.
    pub fn connect(name: &str) -> io::Result<Box<dyn Stream>> {
        ensure_private_dir(parent(Path::new(name))?, false)?;
        let stream = UnixStream::connect(name)?;
        stream.set_write_timeout(Some(WRITE_DEADLINE))?;
        Ok(Box::new(stream))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, DirBuilder, Permissions};
    use std::io::{self, Write};
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use mp_ipc::{
        read_loop, read_message, write_message, Reason, UiToAgent, Watchdog, PROTOCOL_VERSION,
    };

    /// A fresh directory for one test, created with mode 0700 like the endpoint directory.
    fn private_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mp-ipc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        dir
    }

    fn socket_in(dir: &Path) -> String {
        dir.join("s.sock").to_string_lossy().into_owned()
    }

    #[test]
    fn unix_socket_roundtrip() {
        let dir = private_dir("roundtrip");
        let name = socket_in(&dir);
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
        let _ = fs::remove_dir_all(&dir);
    }

    /// Review IPC-04 on a live socket: a client that connects and sends nothing is cut off by the
    /// handshake watchdog, whose `shutdown` unblocks the server's blocking read.
    #[test]
    fn handshake_watchdog_unblocks_a_silent_connection() {
        use std::time::Instant;

        let dir = private_dir("wd");
        let name = socket_in(&dir);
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
        let _ = fs::remove_dir_all(&dir);
    }

    /// A client that completes the handshake in time keeps its connection past the deadline.
    #[test]
    fn handshake_watchdog_is_disarmed_by_a_valid_hello() {
        let dir = private_dir("wd2");
        let name = socket_in(&dir);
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
        let _ = fs::remove_dir_all(&dir);
    }

    /// F8: the endpoint directory must be private. A socket that others can reach or replace is
    /// refused, on both ends.
    #[test]
    fn bind_refuses_a_directory_others_can_write() {
        let dir = private_dir("open");
        fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
        let name = socket_in(&dir);
        assert!(Listener::bind(&name).is_err());
        assert!(!Path::new(&name).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// F8: `bind` replaces a stale socket, but never removes some other kind of file (a symlink
    /// here would otherwise be unlinked, and its target is a file this user does not own).
    #[test]
    fn bind_never_removes_a_non_socket_at_the_socket_path() {
        let dir = private_dir("symlink");
        let victim = dir.join("victim.txt");
        fs::write(&victim, b"keep").unwrap();
        let name = socket_in(&dir);
        symlink(&victim, &name).unwrap();
        assert!(Listener::bind(&name).is_err(), "bind must refuse");
        assert_eq!(fs::read(&victim).unwrap(), b"keep");
        assert!(
            fs::symlink_metadata(&name).is_ok(),
            "the link is left alone"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_socket_from_an_earlier_run_is_replaced() {
        let dir = private_dir("stale");
        let name = socket_in(&dir);
        // Dropping a std listener leaves the socket file behind, as a crash would.
        drop(UnixListener::bind(&name).unwrap());
        assert!(Listener::bind(&name).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    /// F8: the socket file itself is owner-only, not whatever the umask allows.
    #[test]
    fn the_listening_socket_is_owner_only() {
        let dir = private_dir("mode");
        let name = socket_in(&dir);
        let _listener = Listener::bind(&name).unwrap();
        let mode = fs::metadata(&name).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    /// F8, the squatting attack: another local user pre-creates a socket where the UI will connect.
    /// The client must refuse it because the directory is not private.
    #[test]
    fn connect_refuses_a_socket_squatted_in_a_shared_directory() {
        let dir = private_dir("squat");
        fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
        let name = socket_in(&dir);
        let _squatter = UnixListener::bind(&name).unwrap();
        assert!(
            connect(&name).is_err(),
            "connected to a socket in a directory others can write"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// F8: a directory owned by another user is refused by both ends, even with mode 0700. Needs
    /// root to hand the directory to another uid; without it the test is skipped.
    #[test]
    fn a_directory_owned_by_another_user_is_refused() {
        let dir = private_dir("owner");
        if let Err(e) = std::os::unix::fs::chown(&dir, Some(65534), None) {
            eprintln!("skipped: handing the directory to another uid needs root ({e})");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let name = socket_in(&dir);
        let _squatter = UnixListener::bind(&name).unwrap();
        assert!(
            connect(&name).is_err(),
            "connected through a directory someone else owns"
        );
        assert!(
            Listener::bind(&name).is_err(),
            "bound in a directory someone else owns"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// F8: `USER` is input to the endpoint path; it must not move the socket out of its directory.
    #[test]
    fn the_user_name_cannot_move_the_endpoint_out_of_its_directory() {
        let saved = std::env::var_os("USER");
        std::env::set_var("USER", "../../etc");
        let name = endpoint_name();
        match saved {
            Some(v) => std::env::set_var("USER", v),
            None => std::env::remove_var("USER"),
        }
        let path = Path::new(&name);
        assert_eq!(
            path.parent().and_then(Path::parent),
            Some(std::env::temp_dir().as_path()),
            "{name}"
        );
        let dir_name = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy();
        assert!(
            dir_name.starts_with("macpadify-")
                && dir_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{name}"
        );
    }

    /// A peer that stops reading must not block our writer forever: the write fails at the
    /// deadline, the writer ends, and the connection is shut down (which frees its reader too).
    #[test]
    fn a_peer_that_stops_reading_fails_our_writes() {
        let dir = private_dir("stall");
        let name = socket_in(&dir);
        let listener = Listener::bind(&name).unwrap();
        let _silent = connect(&name).unwrap();
        let mut server = listener.accept().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let chunk = [0u8; 64 * 1024];
            let err = loop {
                if let Err(e) = server.write_all(&chunk) {
                    break e;
                }
            };
            let _ = tx.send(err.kind());
        });
        let kind = rx
            .recv_timeout(Duration::from_secs(15))
            .expect("writes to a peer that stopped reading never failed");
        assert!(
            matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut),
            "{kind:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
