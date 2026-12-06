//! Length-prefixed JSON frames: `u32 little-endian length` + UTF-8 JSON. Transport-agnostic.

use std::io::{Read, Write};

use serde::de::DeserializeOwned;
use serde::Serialize;

/// Hard cap; a full `Settings` is a few KB, frames/gestures are tiny.
pub const MAX_MESSAGE_BYTES: u32 = 1 << 20;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("message of {0} bytes exceeds limit")]
    TooLarge(u32),
}

pub fn write_message<T: Serialize>(w: &mut impl Write, msg: &T) -> Result<(), FrameError> {
    let body = serde_json::to_vec(msg)?;
    let len = u32::try_from(body.len()).map_err(|_| FrameError::TooLarge(u32::MAX))?;
    if len > MAX_MESSAGE_BYTES {
        return Err(FrameError::TooLarge(len));
    }
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()?;
    Ok(())
}

/// `Ok(None)` on clean EOF before a new message.
pub fn read_message<T: DeserializeOwned>(r: &mut impl Read) -> Result<Option<T>, FrameError> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(len);
    if len > MAX_MESSAGE_BYTES {
        return Err(FrameError::TooLarge(len));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{UiToAgent, PROTOCOL_VERSION};

    #[test]
    fn roundtrip_and_eof() {
        let mut buf = Vec::new();
        write_message(
            &mut buf,
            &UiToAgent::Hello {
                protocol: PROTOCOL_VERSION,
            },
        )
        .unwrap();
        write_message(
            &mut buf,
            &UiToAgent::SetSettings {
                settings: Box::default(),
            },
        )
        .unwrap();
        let mut r = buf.as_slice();
        assert_eq!(
            read_message::<UiToAgent>(&mut r).unwrap(),
            Some(UiToAgent::Hello {
                protocol: PROTOCOL_VERSION
            })
        );
        assert!(matches!(
            read_message::<UiToAgent>(&mut r).unwrap(),
            Some(UiToAgent::SetSettings { .. })
        ));
        assert_eq!(read_message::<UiToAgent>(&mut r).unwrap(), None);
    }
}
