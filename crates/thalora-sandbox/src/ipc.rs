use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Maximum permitted length (in bytes) of a single framed IPC JSON payload (16 MiB).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Errors that can occur while reading or writing length-prefixed JSON IPC frames.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    /// A frame's declared or encoded length exceeds [`MAX_FRAME_BYTES`].
    #[error("IPC frame size {size} exceeds maximum {max} bytes")]
    FrameTooLarge { size: usize, max: usize },
    /// The underlying stream reached clean EOF at a frame boundary (0 bytes read).
    #[error("IPC stream closed cleanly at frame boundary (EOF)")]
    Eof,
    /// The underlying stream reached EOF in the middle of a length header or payload.
    #[error("IPC stream ended unexpectedly mid-frame")]
    UnexpectedEof,
    /// JSON serialization or deserialization failed.
    #[error("IPC serialization/deserialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    /// An underlying I/O error occurred.
    #[error("IPC I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Request message sent from the host supervisor to a sandboxed page worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerRequest {
    /// Liveness check; expects [`WorkerResponse::Pong`].
    Ping,
    /// Load HTML content associated with `url` into the isolated page context.
    Navigate { url: String, html: String },
    /// Evaluate a script snippet inside the isolated page context.
    Eval { script: String },
    /// Request graceful termination of the worker process.
    Shutdown,
}

/// Response message sent from a sandboxed page worker back to the host supervisor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerResponse {
    /// Reply to [`WorkerRequest::Ping`].
    Pong,
    /// Successful result carrying an arbitrary JSON payload.
    Ok { payload: serde_json::Value },
    /// Application-level error returned by the worker without crashing.
    Err { message: String },
}

/// Serialize `msg` as JSON and write it as a 4-byte big-endian length-prefixed frame.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), IpcError> {
    let payload = serde_json::to_vec(msg)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            size: payload.len(),
            max: MAX_FRAME_BYTES,
        });
    }

    let len = u32::try_from(payload.len()).map_err(|_| IpcError::FrameTooLarge {
        size: payload.len(),
        max: MAX_FRAME_BYTES,
    })?;

    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

/// Read a 4-byte big-endian length-prefixed JSON frame and deserialize it into `T`.
///
/// Rejects frames whose declared length exceeds [`MAX_FRAME_BYTES`] before allocating,
/// returns [`IpcError::Eof`] on clean EOF at a frame boundary, and returns
/// [`IpcError::UnexpectedEof`] if the stream ends mid-header or mid-payload.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, IpcError> {
    let mut header = [0u8; 4];
    let mut read_so_far = 0usize;
    while read_so_far < header.len() {
        match reader.read(&mut header[read_so_far..]) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Err(IpcError::Eof);
                }
                return Err(IpcError::UnexpectedEof);
            }
            Ok(n) => read_so_far += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(IpcError::Io(err)),
        }
    }

    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            size: len,
            max: MAX_FRAME_BYTES,
        });
    }

    let mut buf = vec![0u8; len];
    if let Err(err) = reader.read_exact(&mut buf) {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            return Err(IpcError::UnexpectedEof);
        }
        return Err(IpcError::Io(err));
    }

    let msg = serde_json::from_slice(&buf)?;
    Ok(msg)
}
