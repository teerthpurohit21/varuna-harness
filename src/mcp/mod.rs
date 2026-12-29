//! Model Context Protocol, both directions.

pub mod client;
pub(crate) mod local;
pub mod server;

use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Newest (stateless, per-request `_meta`) revision.
pub(crate) const PROTOCOL: &str = "2026-07-28";
/// Newest revision with the `initialize` handshake, which most deployed peers still speak.
pub(crate) const HANDSHAKE_PROTOCOL: &str = "2025-11-25";
pub(crate) const MAX_MESSAGE: usize = 8 * 1024 * 1024;

pub(crate) const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";

/// One newline-delimited message. `Ok(None)` at end of input; an oversized line is an error.
pub(crate) async fn read_message(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    most: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok((!line.is_empty()).then(|| std::mem::take(line)));
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let take = end.map_or(chunk.len(), |i| i + 1);
        if line.len() + take > most {
            let text = format!("message is larger than {} MiB", most >> 20);
            return Err(std::io::Error::other(text));
        }
        line.extend_from_slice(&chunk[..take]);
        reader.consume(take);
        if end.is_some() {
            return Ok(Some(std::mem::take(line)));
        }
    }
}
