use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
// Typical mouse frames are ~170 bytes on the client and ~230 for the engine.
const INITIAL_FRAME_BYTES: usize = 256;

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("IPC frame exceeds maximum size of {MAX_FRAME_BYTES} bytes")]
    FrameTooLarge,
}

/// Writes one newline-delimited JSON frame and flushes the stream.
pub async fn write_frame<W, T>(writer: &mut W, value: &T) -> Result<(), CodecError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let mut line = Vec::with_capacity(INITIAL_FRAME_BYTES);
    serde_json::to_writer(&mut line, value)?;
    if line.len() > MAX_FRAME_BYTES {
        return Err(CodecError::FrameTooLarge);
    }
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads one newline-delimited JSON frame. Returns `Ok(None)` cleanly on EOF.
pub async fn read_frame<R, T>(reader: &mut R, buf: &mut String) -> Result<Option<T>, CodecError>
where
    R: AsyncBufRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    loop {
        buf.clear();
        let read = reader.read_line(buf).await?;
        if read == 0 {
            return Ok(None);
        }
        if buf.len() > MAX_FRAME_BYTES {
            return Err(CodecError::FrameTooLarge);
        }
        let trimmed = buf.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = serde_json::from_str(trimmed)?;
        return Ok(Some(parsed));
    }
}
