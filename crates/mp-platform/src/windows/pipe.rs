//! Agent ⇄ settings named pipe. WINDOWS_INTEGRATION.md §9.
//!
//! - Name: `\\.\pipe\MacPadify-<user SID>-<session id>` (`GetTokenInformation(TokenUser)` +
//!   `ProcessIdToSessionId`). Pipe names are machine-global, so the session id keeps two
//!   sign-ins of the same user (RDP, fast user switching) from colliding.
//! - Server: `CreateNamedPipeW(PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE (first only),
//!   PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS, max 4 instances)` + `ConnectNamedPipe`.
//! - Security descriptor from SDDL `D:P(A;;GA;;;<user SID>)(A;;GA;;;SY)S:(ML;;NW;;;ME)`:
//!   current user + SYSTEM only, and a *medium* integrity label so a normal settings window
//!   can still connect when the agent runs elevated ("Work with administrator apps").
//! - Client: `std::fs::OpenOptions` on the pipe path; `ERROR_PIPE_BUSY` ⇒ `WaitNamedPipeW(2 s)`.
//! - `Stream::shutdown` must unblock a synchronous read on another handle of the same pipe
//!   (`CancelSynchronousIo` on the reading thread, or `DisconnectNamedPipe` on the server end
//!   and `CloseHandle` on the client). The handshake deadline depends on it (review IPC-04).

use std::io;

use crate::ipc::Stream;

/// The named-pipe path for this user and session.
pub fn endpoint_name() -> String {
    todo!("[P3] \\\\.\\pipe\\MacPadify-<SID>-<session>")
}

/// Server side of the named pipe, restricted to the current user.
pub struct Listener {
    _name: String,
}

impl Listener {
    /// Creates the first pipe instance at `name`.
    pub fn bind(name: &str) -> io::Result<Self> {
        let _ = name;
        todo!("[P3] CreateNamedPipeW with the SDDL above")
    }

    /// Waits for a client and returns its stream.
    pub fn accept(&self) -> io::Result<Box<dyn Stream>> {
        todo!("[P3] ConnectNamedPipe; create the next instance before returning")
    }
}

/// Connects to the agent's pipe at `name`.
pub fn connect(name: &str) -> io::Result<Box<dyn Stream>> {
    let _ = name;
    todo!("[P3] open the pipe path; WaitNamedPipeW on ERROR_PIPE_BUSY")
}
