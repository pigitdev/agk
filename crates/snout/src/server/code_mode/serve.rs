//! The cell side: the program a [`CodeCellHost`](super::CodeCellHost) names
//! runs one script here and sends its tool calls back to the parent.

use std::collections::HashMap;
use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::Value;
use tokio::io::AsyncWrite;
use tokio::sync::{mpsc, oneshot};

use super::CodeModeBroker;
use super::cell::evaluate;
use super::protocol::{FromCell, ToCell, invalid, write_line};

/// Serves one Code Mode cell on standard input and output, then returns. A
/// host program calls this from the command its
/// [`CodeCellHost`](super::CodeCellHost) runs.
///
/// The cell runs in a process of its own so a script can use whatever memory
/// and time the system gives it: if the system kills the cell, the agent
/// reports it and carries on.
pub async fn serve_code_cell() -> io::Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let (lines, incoming) = mpsc::unbounded_channel();
    let reader_stop = stop.clone();
    // A thread of its own reads the input, so the cell learns its parent is
    // gone even while a script keeps the runtime busy: a closed input stops
    // the script.
    std::thread::spawn(move || {
        for line in io::stdin().lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
        reader_stop.store(true, Ordering::Release);
    });
    serve(incoming, tokio::io::stdout(), stop).await
}

/// Runs the script that the first incoming line starts, answering its tool
/// calls from the later lines, and writes its result.
pub(super) async fn serve<W: AsyncWrite + Unpin>(
    mut incoming: mpsc::UnboundedReceiver<String>,
    mut output: W,
    stop: Arc<AtomicBool>,
) -> io::Result<()> {
    let Some(first) = incoming.recv().await else {
        return Ok(());
    };
    let ToCell::Run { source, tools } = serde_json::from_str(&first).map_err(invalid)? else {
        return Err(invalid("a Code Mode cell starts with a run message"));
    };
    let (broker, mut calls) = CodeModeBroker::channel(tools, None);
    let cell = evaluate(source, broker, stop);
    tokio::pin!(cell);
    let mut waiting: HashMap<u64, oneshot::Sender<Result<Value, String>>> = HashMap::new();
    let mut next = 0_u64;
    let result = loop {
        tokio::select! {
            result = &mut cell => break result,
            Some(call) = calls.recv() => {
                next += 1;
                waiting.insert(next, call.reply);
                write_line(
                    &mut output,
                    &FromCell::Call { id: next, tool: call.tool, args: call.args },
                )
                .await?;
            }
            line = incoming.recv() => {
                // The parent left: nothing will answer or read the result.
                let Some(line) = line else { return Ok(()) };
                let ToCell::Reply { id, value, error } =
                    serde_json::from_str(&line).map_err(invalid)?
                else {
                    return Err(invalid("a Code Mode cell runs one script"));
                };
                if let Some(reply) = waiting.remove(&id) {
                    let _ = reply.send(match error {
                        Some(error) => Err(error),
                        None => Ok(value.unwrap_or(Value::Null)),
                    });
                }
            }
        }
    };
    let (output_text, error) = match result {
        Ok(text) => (Some(text), None),
        Err(error) => (None, Some(error)),
    };
    write_line(
        &mut output,
        &FromCell::Done {
            output: output_text,
            error,
        },
    )
    .await
}
