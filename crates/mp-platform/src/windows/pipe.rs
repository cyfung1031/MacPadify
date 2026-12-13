//! Agent ⇄ settings named pipe. WINDOWS_INTEGRATION.md §9.
//!
//! - Name: `\\.\pipe\MacPadify-<user SID>-<session id>` (`GetTokenInformation(TokenUser)` +
//!   `ProcessIdToSessionId`). Pipe names are machine-global, so the session id keeps two
//!   sign-ins of the same user (RDP, fast user switching) from colliding.
//! - Server: `CreateNamedPipeW(PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED |
//!   FILE_FLAG_FIRST_PIPE_INSTANCE (first only), PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
//!   max 4 instances)` + `ConnectNamedPipe`. The next instance is created before `accept`
//!   returns, so a client never finds the name missing between two accepts.
//! - Security descriptor from SDDL `D:P(A;;GA;;;<user SID>)(A;;GA;;;SY)S:(ML;;NW;;;ME)`:
//!   current user + SYSTEM only, and a *medium* integrity label so a normal settings window
//!   can still connect when the agent runs elevated ("Work with administrator apps").
//! - Client: `CreateFileW(FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT |
//!   SECURITY_IDENTIFICATION)`; `ERROR_PIPE_BUSY` ⇒ `WaitNamedPipeW`. The pipe's owner must be
//!   this user (or Administrators, the owner an elevated agent's objects get): pipe names are
//!   global, so another user could otherwise create our name first and pose as the agent.
//! - All I/O is overlapped. With synchronous handles Windows serializes I/O on one file object,
//!   so the writer thread would wait behind the reader's blocked read. `Stream::shutdown` sets
//!   a shared flag and `CancelIoEx`es every pending operation, which unblocks a read on another
//!   clone; the server end also `DisconnectNamedPipe`s, so the peer sees the end at once. A
//!   blocked operation re-checks the flag every 100 ms (`POLL`), which closes the gap between the
//!   flag check and the start of the I/O.

use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING,
    ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, WAIT_OBJECT_0,
    WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_MODE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::token::{session_id, user_sid};
use crate::ipc::Stream;

/// Most pipe instances at once: the agent's client slots (`MAX_CLIENTS` = 4).
const MAX_INSTANCES: u32 = 4;
/// Pipe buffer size in each direction; one `Settings` message fits several times.
const BUFFER: u32 = 64 * 1024;
/// How often a blocked operation re-checks the shutdown flag.
const POLL: Duration = Duration::from_millis(100);
/// How long `connect` waits for a free instance when all are busy.
const BUSY_WAIT: Duration = Duration::from_secs(2);
/// SID of BUILTIN\Administrators: the default owner of objects an elevated admin creates.
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// The named-pipe path for this user and session.
pub fn endpoint_name() -> String {
    let sid = user_sid().unwrap_or_else(|e| {
        log::warn!("user SID unavailable ({e}); using a shared pipe name");
        "unknown"
    });
    let session = session_id().unwrap_or(0);
    pipe_name(sid, session)
}

/// `\\.\pipe\MacPadify-<sid>-<session>`.
pub fn pipe_name(sid: &str, session: u32) -> String {
    format!(r"\\.\pipe\MacPadify-{sid}-{session}")
}

/// The pipe's security descriptor: user + SYSTEM, medium integrity label.
pub fn sddl(sid: &str) -> String {
    format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)S:(ML;;NW;;;ME)")
}

fn win32_io_error(code: WIN32_ERROR) -> io::Error {
    io::Error::from_raw_os_error(code.0 as i32)
}

fn io_error(e: &windows::core::Error) -> io::Error {
    // HRESULT_FROM_WIN32 keeps the Win32 code in the low 16 bits.
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((hr & 0xFFFF) as i32)
    } else {
        io::Error::other(e.to_string())
    }
}

fn is(e: &windows::core::Error, code: WIN32_ERROR) -> bool {
    e.code() == code.to_hresult()
}

/// An owned kernel handle.
struct Owned(HANDLE);

// SAFETY: a kernel handle may be used and closed from any thread.
unsafe impl Send for Owned {}
// SAFETY: overlapped operations on one handle may run concurrently from several threads.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: closed exactly once, by the last owner.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn new_event() -> io::Result<Owned> {
    // SAFETY: an anonymous manual-reset event (overlapped I/O requires manual reset).
    unsafe { CreateEventW(None, true, false, None) }
        .map(Owned)
        .map_err(|e| io_error(&e))
}

/// One end of a connection, shared by its clones.
struct Inner {
    pipe: Owned,
    server: bool,
    closed: AtomicBool,
}

impl Inner {
    fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // SAFETY: cancels every pending operation on the handle, from any thread.
        let _ = unsafe { CancelIoEx(self.pipe.0, None) };
        if self.server {
            // SAFETY: our server end; the client's handle is invalidated, so it sees the end.
            let _ = unsafe { DisconnectNamedPipe(self.pipe.0) };
        }
    }

    /// Waits for the overlapped operation started on `ov`, cancelling it once the connection
    /// is shut down. Returns the bytes transferred.
    fn finish(&self, ov: &OVERLAPPED, started: windows::core::Result<()>) -> io::Result<usize> {
        if let Err(e) = started {
            if !is(&e, ERROR_IO_PENDING) {
                return Err(io_error(&e));
            }
            // SAFETY: the event belongs to `ov`, which outlives this wait.
            while unsafe { WaitForSingleObject(ov.hEvent, POLL.as_millis() as u32) }
                != WAIT_OBJECT_0
            {
                if self.closed.load(Ordering::SeqCst) {
                    // SAFETY: cancels this operation only; it completes before we return.
                    let _ = unsafe { CancelIoEx(self.pipe.0, Some(ov)) };
                    break;
                }
            }
        }
        let mut n = 0u32;
        // SAFETY: `ov` is the operation's OVERLAPPED; waiting makes sure it has completed (and
        // so no longer refers to our stack) before returning.
        unsafe { GetOverlappedResult(self.pipe.0, ov, &mut n, true) }
            .map(|()| n as usize)
            .map_err(|e| io_error(&e))
    }
}

/// One clone of a pipe connection. Each clone has its own event, so clones can do I/O from
/// different threads at the same time.
struct PipeStream {
    inner: Arc<Inner>,
    event: Owned,
}

impl PipeStream {
    fn new(inner: Arc<Inner>) -> io::Result<Self> {
        Ok(PipeStream {
            inner,
            event: new_event()?,
        })
    }

    fn overlapped(&self) -> OVERLAPPED {
        OVERLAPPED {
            hEvent: self.event.0,
            ..Default::default()
        }
    }
}

fn ended(e: &io::Error) -> bool {
    [
        ERROR_BROKEN_PIPE,
        ERROR_PIPE_NOT_CONNECTED,
        ERROR_NO_DATA,
        ERROR_OPERATION_ABORTED,
    ]
    .iter()
    .any(|c| e.raw_os_error() == Some(c.0 as i32))
}

impl io::Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.inner.closed.load(Ordering::SeqCst) {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize);
        let mut ov = self.overlapped();
        // SAFETY: `buf` and `ov` outlive the operation: `finish` waits for its completion.
        let started = unsafe {
            ReadFile(
                self.inner.pipe.0,
                Some(&mut buf[..len]),
                None,
                Some(&mut ov),
            )
        };
        match self.inner.finish(&ov, started) {
            Ok(n) => Ok(n),
            // The peer closed, or this connection was shut down: end of stream.
            Err(e) if ended(&e) => Ok(0),
            Err(e) => Err(e),
        }
    }
}

impl io::Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize);
        let mut ov = self.overlapped();
        // SAFETY: `buf` and `ov` outlive the operation: `finish` waits for its completion.
        let started =
            unsafe { WriteFile(self.inner.pipe.0, Some(&buf[..len]), None, Some(&mut ov)) };
        match self.inner.finish(&ov, started) {
            Ok(n) => Ok(n),
            Err(e) if ended(&e) => Err(io::Error::new(io::ErrorKind::BrokenPipe, e)),
            Err(e) => Err(e),
        }
    }

    /// Nothing is buffered in this process; `FlushFileBuffers` would wait for the peer to read.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Stream for PipeStream {
    fn try_clone_box(&self) -> io::Result<Box<dyn Stream>> {
        Ok(Box::new(PipeStream::new(self.inner.clone())?))
    }

    fn shutdown(&self) -> io::Result<()> {
        self.inner.shutdown();
        Ok(())
    }
}

/// A security descriptor from `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
struct Descriptor(PSECURITY_DESCRIPTOR);

// SAFETY: an immutable LocalAlloc'd blob, only read by CreateNamedPipeW.
unsafe impl Send for Descriptor {}
// SAFETY: as above.
unsafe impl Sync for Descriptor {}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion function and freed once.
        unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
    }
}

/// Server side of the named pipe, restricted to the current user.
pub struct Listener {
    name: HSTRING,
    descriptor: Descriptor,
    /// The instance waiting for the next client.
    next: Mutex<Option<Owned>>,
}

impl Listener {
    /// Creates the first pipe instance at `name`. Fails with `AddrInUse` when the name exists
    /// already (another agent, or another user squatting on it).
    pub fn bind(name: &str) -> io::Result<Self> {
        let sid = user_sid().map_err(io::Error::other)?;
        let mut psd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: an owned SDDL string; `psd` receives a LocalAlloc'd descriptor that
        // `Descriptor` frees.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl(sid)),
                SDDL_REVISION_1,
                &mut psd,
                None,
            )
        }
        .map_err(|e| io_error(&e))?;
        let listener = Listener {
            name: HSTRING::from(name),
            descriptor: Descriptor(psd),
            next: Mutex::new(None),
        };
        let first = listener.instance(true)?;
        *listener.next.lock().unwrap_or_else(|p| p.into_inner()) = Some(first);
        Ok(listener)
    }

    fn instance(&self, first: bool) -> io::Result<Owned> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0 .0,
            bInheritHandle: false.into(),
        };
        let mut open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: an owned name and security attributes that outlive the call.
        let handle = unsafe {
            CreateNamedPipeW(
                &self.name,
                open,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                Some(&attributes),
            )
        };
        if handle.is_invalid() {
            // SAFETY: read straight after the failing call.
            let err = unsafe { GetLastError() };
            if first && err == ERROR_ACCESS_DENIED {
                // FIRST_PIPE_INSTANCE on a name that exists: it is taken.
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "the pipe name is already in use",
                ));
            }
            return Err(win32_io_error(err));
        }
        Ok(Owned(handle))
    }

    /// Waits for a client and returns its stream.
    pub fn accept(&self) -> io::Result<Box<dyn Stream>> {
        let pipe = match self.next.lock().unwrap_or_else(|p| p.into_inner()).take() {
            Some(p) => p,
            None => self.instance(false)?,
        };
        let event = new_event()?;
        let mut ov = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        // SAFETY: `ov` outlives the operation: we wait for it below.
        let started = unsafe { ConnectNamedPipe(pipe.0, Some(&mut ov)) };
        let connected = match started {
            Ok(()) => Ok(()),
            // A client connected between CreateNamedPipeW and ConnectNamedPipe.
            Err(e) if is(&e, ERROR_PIPE_CONNECTED) => Ok(()),
            Err(e) if is(&e, ERROR_IO_PENDING) => {
                let mut n = 0u32;
                // SAFETY: waits for the pending connect on `ov`.
                unsafe { GetOverlappedResult(pipe.0, &ov, &mut n, true) }.map_err(|e| io_error(&e))
            }
            Err(e) => Err(io_error(&e)),
        };
        // Have the next instance ready before handing this one out. All four may be in use;
        // the next accept then creates one once a client has gone.
        match self.instance(false) {
            Ok(next) => *self.next.lock().unwrap_or_else(|p| p.into_inner()) = Some(next),
            Err(e) => log::debug!("no spare pipe instance yet: {e}"),
        }
        connected?;
        let inner = Arc::new(Inner {
            pipe,
            server: true,
            closed: AtomicBool::new(false),
        });
        Ok(Box::new(PipeStream::new(inner)?))
    }
}

/// The string SID of the kernel object's owner.
fn owner_sid(handle: HANDLE) -> io::Result<String> {
    let mut owner = PSID::default();
    let mut psd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: out pointers for the owner and the LocalAlloc'd descriptor it points into.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut psd),
        )
    };
    if status.0 != 0 {
        return Err(win32_io_error(status));
    }
    let _free = Descriptor(psd);
    let mut text = PWSTR::null();
    // SAFETY: `owner` points into `psd`, alive until `_free` drops.
    unsafe { ConvertSidToStringSidW(owner, &mut text) }.map_err(|e| io_error(&e))?;
    // SAFETY: a NUL-terminated string from ConvertSidToStringSidW.
    let sid = unsafe { text.to_string() };
    // SAFETY: frees the string, once.
    unsafe { LocalFree(Some(HLOCAL(text.0.cast::<c_void>()))) };
    sid.map_err(io::Error::other)
}

/// Connects to the agent's pipe at `name`.
pub fn connect(name: &str) -> io::Result<Box<dyn Stream>> {
    let path = HSTRING::from(name);
    let deadline = Instant::now() + BUSY_WAIT;
    let handle = loop {
        // SAFETY: an owned path; identification-level impersonation only, so the server
        // cannot act as this user.
        let opened = unsafe {
            CreateFileW(
                &path,
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
        };
        match opened {
            Ok(h) => break Owned(h),
            Err(e) if is(&e, ERROR_PIPE_BUSY) && Instant::now() < deadline => {
                let left = deadline.saturating_duration_since(Instant::now());
                // SAFETY: an owned path; returns when an instance frees up or on timeout.
                let _ = unsafe { WaitNamedPipeW(&path, left.as_millis() as u32) };
            }
            Err(e) => return Err(io_error(&e)),
        }
    };
    let owner = owner_sid(handle.0)?;
    let me = user_sid().map_err(io::Error::other)?;
    if owner != me && owner != ADMINISTRATORS {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the pipe {name} belongs to {owner}, not to this user"),
        ));
    }
    let inner = Arc::new(Inner {
        pipe: handle,
        server: false,
        closed: AtomicBool::new(false),
    });
    Ok(Box::new(PipeStream::new(inner)?))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicU32;

    use super::*;

    /// A pipe name no other test (or a running agent) uses.
    fn test_name() -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        format!(
            r"\\.\pipe\MacPadify-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        )
    }

    fn pair() -> (Box<dyn Stream>, Box<dyn Stream>) {
        let name = test_name();
        let listener = Listener::bind(&name).unwrap();
        let client = std::thread::spawn(move || connect(&name).unwrap());
        let server = listener.accept().unwrap();
        (server, client.join().unwrap())
    }

    #[test]
    fn names_and_security_descriptor() {
        assert_eq!(
            pipe_name("S-1-5-21-9", 2),
            r"\\.\pipe\MacPadify-S-1-5-21-9-2"
        );
        assert_eq!(
            sddl("S-1-5-21-9"),
            "D:P(A;;GA;;;S-1-5-21-9)(A;;GA;;;SY)S:(ML;;NW;;;ME)"
        );
        assert!(endpoint_name().starts_with(r"\\.\pipe\MacPadify-S-1-"));
    }

    #[test]
    fn bytes_flow_both_ways() {
        let (mut server, mut client) = pair();
        client.write_all(b"hello").unwrap();
        let mut buf = [0u8; 5];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"hello");
        server.write_all(b"world").unwrap();
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"world");
    }

    #[test]
    fn a_clone_can_write_while_another_clone_is_blocked_reading() {
        let (server, mut client) = pair();
        let mut reader = server.try_clone_box().unwrap();
        let blocked = std::thread::spawn(move || {
            let mut buf = [0u8; 4];
            reader.read_exact(&mut buf).map(|()| buf)
        });
        std::thread::sleep(Duration::from_millis(100));
        // With synchronous handles this write would wait behind the blocked read.
        let mut writer = server.try_clone_box().unwrap();
        writer.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        client.write_all(b"pong").unwrap();
        assert_eq!(&blocked.join().unwrap().unwrap(), b"pong");
    }

    #[test]
    fn shutdown_unblocks_a_read_on_another_clone_and_ends_the_peer() {
        for server_side in [true, false] {
            let (server, client) = pair();
            let (closer, mut peer) = if server_side {
                (server, client)
            } else {
                (client, server)
            };
            let mut reader = closer.try_clone_box().unwrap();
            let start = Instant::now();
            let blocked = std::thread::spawn(move || reader.read(&mut [0u8; 8]));
            std::thread::sleep(Duration::from_millis(50));
            closer.shutdown().unwrap();
            assert_eq!(
                blocked.join().unwrap().unwrap(),
                0,
                "server side: {server_side}"
            );
            assert!(start.elapsed() < Duration::from_secs(5));
            drop(closer);
            assert_eq!(
                peer.read(&mut [0u8; 8]).unwrap(),
                0,
                "server side: {server_side}"
            );
        }
    }

    #[test]
    fn a_second_listener_on_the_same_name_is_refused() {
        let name = test_name();
        let _first = Listener::bind(&name).unwrap();
        let err = Listener::bind(&name).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
    }

    #[test]
    fn connecting_to_a_missing_pipe_is_not_found() {
        let err = connect(&test_name()).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn several_clients_are_served_in_turn() {
        let name = test_name();
        let listener = Listener::bind(&name).unwrap();
        for i in 0..3u8 {
            let n = name.clone();
            let client = std::thread::spawn(move || {
                let mut c = connect(&n).unwrap();
                c.write_all(&[i]).unwrap();
            });
            let mut s = listener.accept().unwrap();
            let mut b = [0u8; 1];
            s.read_exact(&mut b).unwrap();
            assert_eq!(b[0], i);
            client.join().unwrap();
        }
    }
}
