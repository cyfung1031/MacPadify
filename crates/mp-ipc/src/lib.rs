//! Agent ⇄ settings UI. Protocol (serde enums) and length-prefixed JSON framing.
//! The byte transport (named pipe / Unix socket) is OS code and lives in `mp_platform::ipc`.

#![warn(missing_docs)]

pub mod connection;
pub mod framing;
pub mod protocol;

pub use connection::{
    read_loop, Classify, ConnectionPolicy, Deadlines, Expired, Handshake, Reason, Verdict,
    Watchdog, FRAME_DEADLINE, HANDSHAKE_DEADLINE, HANDSHAKE_INVALID_BUDGET, MAX_CONSECUTIVE_ERRORS,
};
pub use framing::{
    read_message, read_message_with, write_message, DecodeErrorPolicy, FrameError, ReadAction,
    MAX_MESSAGE_BYTES,
};
pub use protocol::*;
