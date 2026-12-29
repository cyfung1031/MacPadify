//! Local byte stream between the agent and the settings UI (protocol: `mp-ipc`).
//! Windows: per-session named pipe (`windows/pipe.rs`). Unix (macOS dev loop): Unix socket.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

/// Bidirectional byte stream; clone the handle to read and write from different threads.
pub trait Stream: io::Read + io::Write + Send {
    /// Another handle to the same connection.
    fn try_clone_box(&self) -> io::Result<Box<dyn Stream>>;

    /// Ends the connection in both directions, from any clone: a read or write blocked on
    /// another clone returns (EOF or an error). Used to enforce the handshake deadline and to
    /// close the reader and writer together (review IPC-04).
    fn shutdown(&self) -> io::Result<()>;
}

#[cfg(windows)]
use crate::windows::pipe::base_endpoint;
#[cfg(windows)]
pub use crate::windows::pipe::{connect, Listener};
#[cfg(unix)]
use unix::base_endpoint;
#[cfg(unix)]
pub use unix::{connect, Listener};

/// Set for the child processes of a `--mock` agent, so its settings window finds it.
pub const MOCK_ENV: &str = "MACPADIFY_MOCK";

static MOCK: AtomicBool = AtomicBool::new(false);

/// This process belongs to a `--mock` run. On Windows it then uses an endpoint of its own, so it
/// never talks to the real agent (which a mock window could otherwise reconfigure). Elsewhere
/// every agent is a mock, and there is one endpoint.
pub fn use_mock_endpoint() {
    MOCK.store(true, Ordering::Relaxed);
}

/// Whether this process belongs to a `--mock` run: [`use_mock_endpoint`] was called, or a mock
/// agent started it.
pub fn is_mock() -> bool {
    MOCK.load(Ordering::Relaxed) || std::env::var_os(MOCK_ENV).is_some()
}

/// The endpoint of the agent this process belongs to.
pub fn endpoint_name() -> String {
    endpoint(is_mock())
}

fn endpoint(mock: bool) -> String {
    let base = base_endpoint();
    if mock && cfg!(windows) {
        format!("{base}-mock")
    } else {
        base
    }
}

#[cfg(all(test, windows))]
mod endpoint_tests {
    /// MP-01: a mock run never shares the real agent's endpoint.
    #[test]
    fn a_mock_run_has_its_own_endpoint() {
        assert_ne!(super::endpoint(true), super::endpoint(false));
    }
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, DirBuilder, Metadata, OpenOptions};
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

    /// Longest sanitized user name kept in the directory name (see `user_component`).
    const USER_MAX: usize = 32;

    /// The sticky bit: in a sticky directory only an entry's owner may remove or rename it.
    const STICKY: u32 = 0o1000;

    /// How long one write syscall to the peer may block. A peer that accepts nothing is cut off
    /// after this long. The deadline applies per syscall, so a peer that takes a few bytes and
    /// then stalls can hold one message for up to about twice this. A writer that gives up shuts
    /// its stream down, which also ends the reader and frees the client slot (ARCHITECTURE.md §8).
    const WRITE_DEADLINE: Duration = Duration::from_secs(5);

    /// Pause before the second probe of a socket whose connect was refused (see `is_stale`).
    const STALE_RECHECK: Duration = Duration::from_millis(50);

    /// Endpoint of the agent for this user: `<temp dir>/macpadify-<user>/macpadify.sock`.
    ///
    /// The socket name is predictable, so the private directory is what keeps other local users
    /// out: see `ensure_private_dir`.
    pub fn base_endpoint() -> String {
        let user = user_component(std::env::var("USER").ok().as_deref());
        std::env::temp_dir()
            .join(format!("macpadify-{user}"))
            .join(SOCKET_FILE)
            .to_string_lossy()
            .into_owned()
    }

    /// `USER` as a path component. Rules:
    /// - unset or empty: `default`;
    /// - each character outside `[A-Za-z0-9_-]` becomes `_`, and only the first 32 characters
    ///   are kept;
    /// - if that changed the name, `-` and a stable hash of the raw name are appended, so two
    ///   different raw names never share a directory.
    fn user_component(user: Option<&str>) -> String {
        let raw = match user {
            Some(u) if !u.is_empty() => u,
            _ => return "default".to_owned(),
        };
        let mut clean: String = raw
            .chars()
            .take(USER_MAX)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if clean != raw {
            clean = format!("{clean}-{}", short_hash(raw));
        }
        clean
    }

    /// FNV-1a (64-bit), low 32 bits as 8 hex digits. The function is fixed, so a user's directory
    /// name does not change between builds (`DefaultHasher` makes no such promise).
    fn short_hash(s: &str) -> String {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in s.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{:08x}", h as u32)
    }

    /// The error for a path that is not safe to use, naming the path and the reason.
    fn refused(path: &Path, why: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to use {}: {why}", path.display()),
        )
    }

    /// Shape of a private directory: creates it with mode 0700 when `create` is set, then requires
    /// a real directory (not a symlink, which is not followed) with exactly mode 0700. The whole
    /// mode is compared, so setuid, setgid and sticky bits are refused too.
    fn private_dir_shape(dir: &Path, create: bool) -> io::Result<Metadata> {
        if create {
            match DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || (meta.mode() & 0o7777) != 0o700 {
            return Err(refused(
                dir,
                "must be a real directory (not a symlink) with mode 0700",
            ));
        }
        Ok(meta)
    }

    /// The uid this process creates files as: the owner of a probe file made in `dir`. Making the
    /// probe also proves that the process can write there. std has no `geteuid`, so this stands in.
    fn probe_uid(dir: &Path) -> io::Result<u32> {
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
        Ok(owner?.uid())
    }

    /// Owner check: `dir` must be owned by `me`, the current uid. It is a separate function so the
    /// wrong-uid case can be tested without root.
    fn check_owner(dir: &Path, meta: &Metadata, me: u32) -> io::Result<()> {
        if meta.uid() == me {
            return Ok(());
        }
        Err(refused(
            dir,
            &format!(
                "is not owned by the current user (owner uid {}, current uid {me})",
                meta.uid()
            ),
        ))
    }

    /// Checks that `dir` is a private directory of the current user (see `private_dir_shape` and
    /// `check_owner`), and returns the current uid. Creates the directory when `create` is set.
    fn ensure_private_dir(dir: &Path, create: bool) -> io::Result<u32> {
        let meta = private_dir_shape(dir, create)?;
        let me = probe_uid(dir)
            .map_err(|e| refused(dir, &format!("cannot be written by the current user ({e})")))?;
        check_owner(dir, &meta, me)?;
        Ok(me)
    }

    /// Whether a base directory may hold the endpoint. It is trusted when it is sticky (no one else
    /// can remove or rename entries we own), or when it is owned by `me` and not writable by group
    /// or others (no one else can create or rename entries in it). `mode` is the full st_mode, and
    /// only its permission and sticky bits are read.
    fn base_is_trusted(mode: u32, owner: u32, me: u32) -> bool {
        mode & STICKY != 0 || (owner == me && mode & 0o022 == 0)
    }

    /// Refuses a base directory that `base_is_trusted` does not accept. Called after
    /// `ensure_private_dir`, which supplies `me` from the endpoint directory's probe. The base
    /// itself is never probed, so nothing is written into a directory that may be untrusted.
    fn check_base(base: &Path, me: u32) -> io::Result<()> {
        // Followed on purpose: the base may be reached through a link (macOS /tmp).
        let meta = fs::metadata(base)?;
        if base_is_trusted(meta.mode(), meta.uid(), me) {
            return Ok(());
        }
        Err(refused(
            base,
            "must be sticky, or owned by the current user and not writable by group or others",
        ))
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

    /// `UnixStream::connect`, retried when a signal interrupts it (n-6).
    fn connect_once(path: &Path) -> io::Result<UnixStream> {
        loop {
            match UnixStream::connect(path) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }

    /// Whether the socket at `path` is stale, which means nothing listens on it. A refused connect
    /// is checked once more after `STALE_RECHECK`, so an agent that is starting, or briefly busy,
    /// is not taken for a dead one (m-5). This narrows the window; it does not close it (see
    /// ARCHITECTURE.md §9).
    fn is_stale(path: &Path) -> io::Result<bool> {
        match connect_once(path) {
            Ok(_) => Ok(false),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                std::thread::sleep(STALE_RECHECK);
                match connect_once(path) {
                    Ok(_) => Ok(false),
                    Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => Ok(true),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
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

    /// The agent's listening socket.
    pub struct Listener(UnixListener);

    impl Listener {
        /// Binds the listening socket at `name` in the temp dir, which must be trusted. The socket
        /// must sit in a private directory (created here if missing). See `bind_in`.
        pub fn bind(name: &str) -> io::Result<Self> {
            bind_in(&std::env::temp_dir(), name)
        }

        /// Accepts one client. Its writes give up after `WRITE_DEADLINE` (5 s per syscall).
        pub fn accept(&self) -> io::Result<Box<dyn Stream>> {
            let (stream, _) = self.0.accept()?;
            stream.set_write_timeout(Some(WRITE_DEADLINE))?;
            Ok(Box::new(stream))
        }
    }

    /// Binds the listening socket at `name`, a path inside a private directory, whose base
    /// `base` must be trusted (`check_base`). A stale socket is replaced: one whose connect is
    /// refused on both probes (`is_stale`). A socket with a live listener makes this fail with
    /// `AddrInUse`. Anything else at the path is an error, and is never removed. The socket file
    /// is made owner-only.
    fn bind_in(base: &Path, name: &str) -> io::Result<Listener> {
        let path = Path::new(name);
        let me = ensure_private_dir(parent(path)?, true)?;
        check_base(base, me)?;
        match fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_socket() => {
                if !is_stale(path)? {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!("{} is in use by a running agent", path.display()),
                    ));
                }
                fs::remove_file(path)?;
            }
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

    /// Connects to the agent at `name` in the temp dir. See `connect_in`.
    pub fn connect(name: &str) -> io::Result<Box<dyn Stream>> {
        connect_in(&std::env::temp_dir(), name)
    }

    /// Connects to the agent at `name`. Refused unless the socket's directory is private and the
    /// base `base` is trusted, so a socket another user planted in a shared directory is never used.
    fn connect_in(base: &Path, name: &str) -> io::Result<Box<dyn Stream>> {
        let path = Path::new(name);
        let me = ensure_private_dir(parent(path)?, false)?;
        check_base(base, me)?;
        let stream = connect_once(path)?;
        stream.set_write_timeout(Some(WRITE_DEADLINE))?;
        Ok(Box::new(stream))
    }

    #[cfg(test)]
    mod tests {
        use std::fs::{self, DirBuilder, Permissions};
        use std::io::{self, Write};
        use std::ops::Deref;
        use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
        use std::os::unix::net::UnixListener;
        use std::path::{Path, PathBuf};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        use super::*;
        use mp_ipc::{
            read_loop, read_message, write_message, Reason, UiToAgent, Watchdog, PROTOCOL_VERSION,
        };

        /// A fresh directory for one test, created with mode 0700 like the endpoint directory. It is
        /// removed on drop, also when the test panics.
        struct TestDir(PathBuf);

        impl TestDir {
            fn new(tag: &str) -> Self {
                let dir = std::env::temp_dir().join(format!("mp-ipc-{tag}-{}", std::process::id()));
                let _ = fs::remove_dir_all(&dir);
                DirBuilder::new().mode(0o700).create(&dir).unwrap();
                TestDir(dir)
            }
        }

        impl Deref for TestDir {
            type Target = Path;

            fn deref(&self) -> &Path {
                &self.0
            }
        }

        impl AsRef<Path> for TestDir {
            fn as_ref(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn socket_in(dir: &Path) -> String {
            dir.join("s.sock").to_string_lossy().into_owned()
        }

        /// The uid this process creates files as, read from a file it makes in `dir`.
        fn my_uid(dir: &Path) -> u32 {
            let probe = dir.join("uid-probe");
            fs::write(&probe, b"").unwrap();
            fs::metadata(&probe).unwrap().uid()
        }

        #[test]
        fn unix_socket_roundtrip() {
            let dir = TestDir::new("roundtrip");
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
        }

        /// Review IPC-04 on a live socket: a client that connects and sends nothing is cut off by the
        /// handshake watchdog, whose `shutdown` unblocks the server's blocking read.
        #[test]
        fn handshake_watchdog_unblocks_a_silent_connection() {
            let dir = TestDir::new("wd");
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
        }

        /// A client that completes the handshake in time keeps its connection past the deadline.
        #[test]
        fn handshake_watchdog_is_disarmed_by_a_valid_hello() {
            let dir = TestDir::new("wd2");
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

        /// F8: the endpoint directory must be private. A socket that others can reach or replace is
        /// refused, on both ends.
        #[test]
        fn bind_refuses_a_directory_others_can_write() {
            let dir = TestDir::new("open");
            fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
            let name = socket_in(&dir);
            assert!(Listener::bind(&name).is_err());
            assert!(!Path::new(&name).exists());
        }

        /// n-1: setuid, setgid and sticky bits on the endpoint directory are refused too, so the
        /// check compares the whole mode (0o7777), not only the permission bits.
        #[test]
        fn bind_refuses_a_directory_with_extra_mode_bits() {
            let dir = TestDir::new("bits");
            fs::set_permissions(&dir, Permissions::from_mode(0o1700)).unwrap();
            let name = socket_in(&dir);
            let err = Listener::bind(&name)
                .err()
                .expect("bind accepted mode 1700");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        /// F8: `bind` replaces a stale socket, but never removes some other kind of file (a symlink
        /// here would otherwise be unlinked, and its target is a file this user does not own).
        #[test]
        fn bind_never_removes_a_non_socket_at_the_socket_path() {
            let dir = TestDir::new("symlink");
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
        }

        #[test]
        fn a_stale_socket_from_an_earlier_run_is_replaced() {
            let dir = TestDir::new("stale");
            let name = socket_in(&dir);
            // Dropping a std listener leaves the socket file behind, as a crash would.
            drop(UnixListener::bind(&name).unwrap());
            assert!(Listener::bind(&name).is_ok());
        }

        /// M-1: a socket with a live listener is never removed. A second bind must fail, and the first
        /// listener must keep working.
        #[test]
        fn bind_refuses_to_replace_a_live_listener() {
            let dir = TestDir::new("live");
            let name = socket_in(&dir);
            let _first = Listener::bind(&name).unwrap();
            let err = Listener::bind(&name)
                .err()
                .expect("bind replaced a live listener");
            assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
            assert!(connect(&name).is_ok(), "the first listener was orphaned");
        }

        /// F8: the socket file itself is owner-only, not whatever the umask allows.
        #[test]
        fn the_listening_socket_is_owner_only() {
            let dir = TestDir::new("mode");
            let name = socket_in(&dir);
            let _listener = Listener::bind(&name).unwrap();
            let mode = fs::metadata(&name).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        /// F8, the squatting attack: another local user pre-creates a socket where the UI will connect.
        /// The client must refuse it because the directory is not private.
        #[test]
        fn connect_refuses_a_socket_squatted_in_a_shared_directory() {
            let dir = TestDir::new("squat");
            fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
            let name = socket_in(&dir);
            let _squatter = UnixListener::bind(&name).unwrap();
            assert!(
                connect(&name).is_err(),
                "connected to a socket in a directory others can write"
            );
        }

        /// M-3: the endpoint directory itself may not be a symlink, even to a private directory. Both
        /// ends refuse it, though a live socket sits behind the link.
        #[test]
        fn a_symlinked_endpoint_directory_is_refused() {
            let base = TestDir::new("symlink-endpoint");
            let real = base.join("real");
            DirBuilder::new().mode(0o700).create(&real).unwrap();
            let link = base.join("link");
            symlink(&real, &link).unwrap();
            let _live = UnixListener::bind(real.join("macpadify.sock")).unwrap();
            let name = link.join("macpadify.sock").to_string_lossy().into_owned();
            let err = Listener::bind(&name)
                .err()
                .expect("bind followed the symlink");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            let err = connect(&name).err().expect("connect followed the symlink");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        /// Root can hand a directory to another uid, so the owner check is exercised for real. Needs
        /// root: run with `--ignored` as root. Without root it is reported as ignored, not passed.
        #[test]
        #[ignore = "needs root to chown the directory; run `cargo test -- --ignored` as root"]
        fn a_directory_owned_by_another_user_is_refused_as_root() {
            let dir = TestDir::new("owner");
            let me = my_uid(&dir);
            let other = if me == 65534 { 65533 } else { 65534 };
            std::os::unix::fs::chown(&dir, Some(other), None).expect("run as root");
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
        }

        /// F8: `USER` is input to the endpoint path; it must not move the socket out of its directory.
        #[test]
        fn the_user_name_cannot_move_the_endpoint_out_of_its_directory() {
            let saved = std::env::var_os("USER");
            std::env::set_var("USER", "../../etc");
            let name = base_endpoint();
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

        /// m-3: the fallback name when `USER` is unset or empty.
        #[test]
        fn user_component_falls_back_to_default() {
            assert_eq!(user_component(None), "default");
            assert_eq!(user_component(Some("")), "default");
        }

        /// m-3: a clean name is used as it is.
        #[test]
        fn user_component_keeps_clean_names() {
            assert_eq!(user_component(Some("alice_1-x")), "alice_1-x");
        }

        /// m-3: a name that was changed by sanitizing gets a stable hash of the raw name, so distinct
        /// raw names cannot collapse onto one directory.
        #[test]
        fn user_component_marks_sanitized_names_with_a_hash() {
            let slash = user_component(Some("a/b"));
            assert!(
                slash.starts_with("a_b-") && slash.len() == "a_b-".len() + 8,
                "{slash}"
            );
            assert_eq!(user_component(Some("a/b")), slash, "stable across calls");
            assert_ne!(user_component(Some("a_b")), slash);
        }

        /// m-3: names longer than 32 characters are cut to 32 and marked with the hash, so two names
        /// that differ only after the cut still get different directories.
        #[test]
        fn user_component_caps_long_names_and_hashes_the_whole_name() {
            let capped = user_component(Some(&"x".repeat(40)));
            assert_eq!(capped.len(), 32 + 1 + 8, "{capped}");
            assert!(capped.starts_with(&"x".repeat(32)), "{capped}");
            assert_ne!(user_component(Some(&"x".repeat(41))), capped);
        }

        /// A peer that stops reading must not block our writer forever: the write fails at the
        /// deadline, the writer ends, and the connection is shut down (which frees its reader too).
        #[test]
        fn a_peer_that_stops_reading_fails_our_writes() {
            let dir = TestDir::new("stall");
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
        }

        /// M-2: the owner check, without root. The current uid comes from the probe; a different uid
        /// must be refused, and the error must say so.
        #[test]
        fn a_directory_not_owned_by_the_current_user_is_refused() {
            let dir = TestDir::new("owner-unit");
            let meta = fs::symlink_metadata(&dir).unwrap();
            let me = probe_uid(&dir).unwrap();
            assert_eq!(me, my_uid(&dir), "the probe is owned by the current uid");
            assert!(ensure_private_dir(&dir, false).is_ok());
            check_owner(&dir, &meta, me).unwrap();
            let err = check_owner(&dir, &meta, me.wrapping_add(1))
                .expect_err("accepted a directory with a different owner");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert!(
                err.to_string().contains("not owned by the current user"),
                "{err}"
            );
        }

        /// m-1 and M7: a base is trusted when it is sticky, or when it is ours and not writable by
        /// group or others. A world-writable base is refused even when we own it, because another
        /// user could rename our endpoint directory inside it.
        #[test]
        fn a_base_is_trusted_only_when_sticky_or_ours_and_not_writable_by_others() {
            const ME: u32 = 1001;
            const OTHER: u32 = 0;
            // Sticky: trusted whoever owns it, even when world-writable.
            assert!(base_is_trusted(0o1777, OTHER, ME));
            assert!(base_is_trusted(0o1777, ME, ME));
            // Ours and not writable by group or others.
            assert!(base_is_trusted(0o755, ME, ME));
            assert!(base_is_trusted(0o700, ME, ME));
            assert!(base_is_trusted(0o555, ME, ME));
            // M7: ours, but writable by group or others.
            assert!(!base_is_trusted(0o777, ME, ME));
            assert!(!base_is_trusted(0o775, ME, ME));
            assert!(!base_is_trusted(0o757, ME, ME));
            assert!(!base_is_trusted(0o722, ME, ME));
            // Not ours and not sticky.
            assert!(!base_is_trusted(0o755, OTHER, ME));
            assert!(!base_is_trusted(0o700, OTHER, ME));
            // The file-type bits of st_mode do not matter.
            assert!(base_is_trusted(0o040755, ME, ME));
            assert!(!base_is_trusted(0o040777, ME, ME));
        }

        /// M7, end to end, as any user: a world-writable base that we own is refused by bind and by
        /// connect, even though the endpoint directory inside it is private.
        #[test]
        fn a_world_writable_base_we_own_is_refused() {
            let base = TestDir::new("m7-base");
            fs::set_permissions(&base, Permissions::from_mode(0o777)).unwrap();
            let name = socket_in(&base.join("ep"));
            let err = bind_in(&base, &name)
                .err()
                .expect("bind used a world-writable base");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            let ep = base.join("ep-live");
            DirBuilder::new().mode(0o700).create(&ep).unwrap();
            let live = socket_in(&ep);
            let _listener = UnixListener::bind(&live).unwrap();
            let err = connect_in(&base, &live)
                .err()
                .expect("connect used a world-writable base");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        /// The base is a parameter, so bind and connect can be tested against any base. A private
        /// base we own is accepted, and the socket works.
        #[test]
        fn bind_and_connect_accept_a_private_base() {
            let base = TestDir::new("ok-base");
            let name = socket_in(&base.join("ep"));
            let _listener = bind_in(&base, &name).unwrap();
            assert!(connect_in(&base, &name).is_ok());
        }

        /// m-3: the hash is FNV-1a, a fixed function (vector: FNV-1a 64 of "a" is 0xaf63dc4c8601ec8c).
        #[test]
        fn the_name_hash_is_fixed() {
            assert_eq!(short_hash("a"), "8601ec8c");
        }
    }
}
