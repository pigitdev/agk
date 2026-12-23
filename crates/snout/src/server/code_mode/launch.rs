//! The parent side: start a cell process, hand it the script, and run the
//! tool calls it sends back through the session's normal dispatch.

use std::io;
use std::process::{ExitStatus, Stdio};

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use snout_core::{AgenkitError, AgenkitResult};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::oneshot;

use super::protocol::{FromCell, ToCell, invalid, write_line};
use super::{CodeCellHost, CodeModeBroker, NestedCall};

const SESSION_ENDED: &str = "Code Mode session ended";

/// Runs `source` in a new cell process and returns its result as JSON text.
/// Dropping the future kills the cell.
pub(super) async fn run_cell(
    host: &CodeCellHost,
    source: String,
    broker: &CodeModeBroker,
) -> AgenkitResult<String> {
    // The cell needs nothing from this process's environment, so it gets none.
    let mut child = tokio::process::Command::new(&host.program)
        .args(&host.args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            AgenkitError::config(format!("Code Mode could not start its cell: {error}"))
        })?;
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(AgenkitError::internal("Code Mode cell has no pipes"));
    };
    match drive(output, input, broker, source).await {
        Ok(result) => result.map_err(AgenkitError::validation),
        Err(_) => Err(cell_stopped(child.wait().await.ok())),
    }
}

/// Speaks the cell protocol over `output` (what the cell writes) and `input`
/// (what it reads) until the script is done.
pub(super) async fn drive<R, W>(
    output: R,
    mut input: W,
    broker: &CodeModeBroker,
    source: String,
) -> io::Result<Result<String, String>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let tools = broker.names.to_vec();
    write_line(&mut input, &ToCell::Run { source, tools }).await?;
    let mut lines = BufReader::new(output).lines();
    let mut replies = FuturesUnordered::new();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let line = line?.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
                match serde_json::from_str(&line).map_err(invalid)? {
                    FromCell::Call { id, tool, args } => {
                        let (reply, answer) = oneshot::channel();
                        let sent = broker.sender.send(NestedCall { tool, args, reply }).is_ok();
                        replies.push(async move {
                            let result = match sent {
                                true => answer.await.unwrap_or_else(|_| Err(SESSION_ENDED.to_owned())),
                                false => Err(SESSION_ENDED.to_owned()),
                            };
                            (id, result)
                        });
                    }
                    FromCell::Done { output, error } => {
                        return Ok(match error {
                            Some(error) => Err(error),
                            None => Ok(output.unwrap_or_else(|| "null".to_owned())),
                        });
                    }
                }
            }
            Some((id, result)) = replies.next(), if !replies.is_empty() => {
                let (value, error) = match result {
                    Ok(value) => (Some(value), None),
                    Err(error) => (None, Some(error)),
                };
                write_line(&mut input, &ToCell::Reply { id, value, error }).await?;
            }
        }
    }
}

/// Why a cell stopped before it reported a result.
fn cell_stopped(status: Option<ExitStatus>) -> AgenkitError {
    #[cfg(unix)]
    if let Some(signal) = status
        .as_ref()
        .and_then(std::os::unix::process::ExitStatusExt::signal)
    {
        // SIGKILL from outside the agent: on Linux, the kernel's OOM killer.
        const SIGKILL: i32 = 9;
        return AgenkitError::validation(if signal == SIGKILL {
            "Code Mode cell was killed by the system, most likely for running out of memory. \
             Use less memory in the script."
                .to_owned()
        } else {
            format!("Code Mode cell was stopped by signal {signal}")
        });
    }
    AgenkitError::validation(match status {
        Some(status) => format!("Code Mode cell stopped before it finished ({status})"),
        None => "Code Mode cell stopped before it finished".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use serde_json::{Value, json};
    use tokio::io::AsyncBufReadExt;
    use tokio::sync::mpsc;

    use super::super::serve::serve;
    use super::*;

    /// A parent and a cell joined by in-memory pipes, as a cell process would
    /// be by its standard input and output.
    async fn cell_round_trip(
        source: &str,
        tools: Vec<String>,
        answer: impl Fn(&str, &Value) -> Result<Value, String>,
    ) -> io::Result<Result<String, String>> {
        let (broker, mut calls) = CodeModeBroker::channel(tools, None);
        let (parent_out, cell_in) = tokio::io::duplex(64);
        let (cell_out, parent_in) = tokio::io::duplex(64);
        let (lines, incoming) = mpsc::unbounded_channel();
        let feed = async move {
            let mut cell_in = BufReader::new(cell_in).lines();
            while let Ok(Some(line)) = cell_in.next_line().await {
                if lines.send(line).is_err() {
                    break;
                }
            }
        };
        let cell = serve(incoming, cell_out, Arc::new(AtomicBool::new(false)));
        let parent = async {
            let result = drive(parent_in, parent_out, &broker, source.to_owned()).await;
            drop(broker);
            result
        };
        let host = async {
            while let Some(call) = calls.recv().await {
                let _ = call.reply.send(answer(&call.tool, &call.args));
            }
        };
        let (result, cell, (), ()) = tokio::join!(parent, cell, feed, host);
        cell?;
        result
    }

    #[tokio::test]
    async fn a_cells_calls_run_in_the_parent_and_its_result_comes_back() {
        let result = cell_round_trip(
            "const [a, b] = await Promise.all([tools['fs.read']({path: 'a'}), \
             tools['fs.read']({path: 'b'})]); return a + b;",
            vec!["fs.read".to_owned()],
            |tool, args| {
                assert_eq!(tool, "fs.read");
                Ok(json!(format!(
                    "<{}>",
                    args["path"].as_str().unwrap_or_default()
                )))
            },
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap(), "\"<a><b>\"");
    }

    #[tokio::test]
    async fn a_large_result_crosses_the_pipes_whole() {
        let result = cell_round_trip(
            "return (await tools['fs.read']({})).length;",
            vec!["fs.read".to_owned()],
            |_, _| Ok(json!("y".repeat(4 << 20))),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap(), (4 << 20).to_string());
    }

    #[tokio::test]
    async fn a_script_error_and_a_refused_call_both_reach_the_parent() {
        let result = cell_round_trip(
            "await tools['fs.write']({path: 'x'});",
            vec!["fs.write".to_owned()],
            |_, _| Err("denied: the user said no".to_owned()),
        )
        .await
        .unwrap();
        let error = result.unwrap_err();
        assert!(error.contains("denied: the user said no"), "{error}");
    }

    #[test]
    fn says_why_a_cell_stopped() {
        assert!(
            cell_stopped(None)
                .to_string()
                .contains("stopped before it finished")
        );
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            let killed = cell_stopped(Some(ExitStatus::from_raw(9)));
            assert!(
                killed.to_string().contains("running out of memory"),
                "{killed}"
            );
            let stopped = cell_stopped(Some(ExitStatus::from_raw(15)));
            assert!(stopped.to_string().contains("signal 15"), "{stopped}");
        }
    }
}
