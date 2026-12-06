//! Agent ⇄ settings UI. Protocol (serde enums) and length-prefixed JSON framing.
//! The byte transport (named pipe / Unix socket) is OS code and lives in `mp_platform::ipc`.

pub mod framing;
pub mod protocol;

pub use framing::{read_message, write_message, FrameError};
pub use protocol::*;
