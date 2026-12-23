//! Code Mode: the model writes a JavaScript cell that calls the session's
//! tools, and only the cell's result enters the conversation.
//!
//! Each cell runs in a process of its own, started from a [`CodeCellHost`],
//! with an empty environment. The script can reach nothing but its `tools`
//! object. Every call it makes comes back to this process and runs through
//! the session's normal dispatch, with the same policy, hooks and approvals
//! as a call the model makes directly.
//!
//! The cell sets no limits of its own on time, memory, tool calls,
//! concurrency or sizes. Cancelling the turn kills it. If the system kills
//! it, for example for running out of memory, the model is told and the
//! agent carries on. The cell's final result is cut to the room the
//! conversation has left before it compacts, so the model reads it first.

mod cell;
mod launch;
mod protocol;
mod serve;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use snout_core::{AgenkitError, AgenkitResult, ToolDescriptor};
use tokio::sync::{mpsc, oneshot};

use super::{AiTool, AiToolContext, BoxFuture};

pub use serve::serve_code_cell;

/// Registered identifier for the script tool.
pub const CODE_MODE_TOOL_ID: &str = "code.run";

/// The program that runs Code Mode cells: started once per cell, it must call
/// [`serve_code_cell`] and exit.
#[derive(Clone, Debug)]
pub struct CodeCellHost {
    program: PathBuf,
    args: Vec<OsString>,
}

impl CodeCellHost {
    /// Run cells with `program` and `args`.
    pub fn new(
        program: impl Into<PathBuf>,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }
}

/// The Code Mode tool. The host chooses its callable tools on the session
/// configuration, from that session's allowlist.
pub struct CodeModeTool {
    host: CodeCellHost,
}

impl CodeModeTool {
    /// Code Mode whose cells run in processes started from `host`.
    pub fn new(host: CodeCellHost) -> Self {
        Self { host }
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct CodeModeInput {
    /// JavaScript function body. Await tool calls and return a compact JSON value.
    pub source: String,
}

#[derive(Clone)]
pub(crate) struct CodeModeBroker {
    pub names: Arc<[String]>,
    pub sender: mpsc::UnboundedSender<NestedCall>,
    /// Tokens the cell's result may fill before the conversation compacts;
    /// `None` when the model's window is unknown.
    pub room: Option<u64>,
}

impl CodeModeBroker {
    pub fn channel(
        names: Vec<String>,
        room: Option<u64>,
    ) -> (Self, mpsc::UnboundedReceiver<NestedCall>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (
            Self {
                names: names.into(),
                sender,
                room,
            },
            receiver,
        )
    }
}

/// One tool call from a cell. The reply is the call's value, or the message
/// that tells the script why it failed, which is the same text the model
/// would see for a direct call.
pub(crate) struct NestedCall {
    pub tool: String,
    pub args: Value,
    pub reply: oneshot::Sender<Result<Value, String>>,
}

impl AiTool for CodeModeTool {
    const ID: &'static str = CODE_MODE_TOOL_ID;
    type Input = CodeModeInput;
    type Output = Value;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(
            Self::ID,
            "Run a JavaScript cell that calls the session's tools. \
             The tools object holds them by name: await tools[\"fs.search\"]({query: \"text\"}), \
             or inspect Object.keys(tools). Each call takes the same arguments as the tool \
             itself and goes through the same permission checks and approvals. \
             Use Promise.all for independent calls, and return a compact JSON value. \
             Prefer this tool for several dependent calls, such as a search followed by reads \
             and edits, or for filtering large results before they reach the conversation.",
        )
    }

    fn call(&self, input: Self::Input, ctx: AiToolContext) -> BoxFuture<'_, AgenkitResult<Value>> {
        Box::pin(async move {
            let broker = ctx.code_mode_broker().ok_or_else(|| {
                AgenkitError::tool_policy("Code Mode has no permitted tools in this session")
            })?;
            let cell = launch::run_cell(&self.host, input.source, &broker);
            // Dropping the cell on cancel kills its process.
            let output = tokio::select! {
                biased;
                () = ctx.cancelled() => return Err(AgenkitError::Cancelled),
                output = cell => output?,
            };
            fit_result(output, broker.room)
        })
    }
}

/// The cell's JSON result, cut from the middle when it would not fit in the
/// `room` (tokens) the conversation has left before it compacts.
fn fit_result(output: String, room: Option<u64>) -> AgenkitResult<Value> {
    // The compaction check's own estimate: about four bytes a token.
    let Some(room) = room.filter(|room| output.len() as u64 / 4 > *room) else {
        return serde_json::from_str(&output)
            .map_err(|_| AgenkitError::validation("Code Mode did not return valid JSON"));
    };
    let note = |cut: usize| {
        format!(
            "\n[Code Mode cut {cut} bytes from the middle of this result so it fits in the \
             conversation. Return less, or filter it in the script.]\n"
        )
    };
    let budget = usize::try_from(room.saturating_mul(4)).unwrap_or(usize::MAX);
    let keep = budget.saturating_sub(note(output.len()).len());
    let head = output.floor_char_boundary(keep / 2);
    let tail = output.ceil_char_boundary(output.len() - (keep - keep / 2));
    Ok(Value::String(format!(
        "{}{}{}",
        &output[..head],
        note(tail - head),
        &output[tail..]
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_that_does_not_fit_is_cut_from_the_middle() {
        let output = format!("\"{}{}\"", "a".repeat(4000), "z".repeat(4000));
        assert_eq!(
            fit_result(output.clone(), None).unwrap(),
            serde_json::from_str::<Value>(&output).unwrap()
        );
        assert_eq!(
            fit_result(output.clone(), Some(4000)).unwrap(),
            serde_json::from_str::<Value>(&output).unwrap()
        );
        let cut = fit_result(output, Some(500)).unwrap();
        let cut = cut.as_str().unwrap();
        assert!(cut.len() <= 2000, "{}", cut.len());
        assert!(cut.starts_with("\"aaa") && cut.ends_with("zzz\""), "{cut}");
        assert!(cut.contains("bytes from the middle"), "{cut}");
    }
}
