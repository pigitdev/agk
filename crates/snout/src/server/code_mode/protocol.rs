//! The JSON lines a Code Mode cell and its parent exchange over the cell's
//! standard input and output. Each message is one line; JSON escapes any
//! newline inside a string, so a line is always a whole message.

use std::io;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncWrite, AsyncWriteExt};

/// Parent to cell.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum ToCell {
    /// Start the script. Always the first line.
    Run { source: String, tools: Vec<String> },
    /// The outcome of the cell's call `id`: its value, or the message that
    /// tells the script why it failed.
    Reply {
        id: u64,
        #[serde(default)]
        value: Option<Value>,
        #[serde(default)]
        error: Option<String>,
    },
}

/// Cell to parent.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum FromCell {
    /// The script calls a tool; the parent answers with a `Reply`.
    Call { id: u64, tool: String, args: Value },
    /// The script finished: its result as JSON text, or why it failed.
    Done {
        #[serde(default)]
        output: Option<String>,
        #[serde(default)]
        error: Option<String>,
    },
}

pub(super) async fn write_line<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &impl Serialize,
) -> io::Result<()> {
    let mut line = serde_json::to_vec(message).map_err(io::Error::other)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}

pub(super) fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}
