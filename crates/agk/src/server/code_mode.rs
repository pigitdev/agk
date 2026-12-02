//! A bounded JavaScript cell with access only to its host-provided tool broker.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use agk_core::{AgenkitError, AgenkitResult, ToolDescriptor};
use rquickjs::{AsyncContext, AsyncRuntime, Function, Promise, function::Async};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{AiTool, AiToolContext, BoxFuture};

const MAX_CALLS: usize = 24;
const MAX_SOURCE_BYTES: usize = 64 * 1024;
const MAX_ARGUMENT_BYTES: usize = 32 * 1024;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const CELL_MEMORY: usize = 32 * 1024 * 1024;
const CELL_TIME: Duration = Duration::from_secs(20);

/// Registered identifier for the bounded script tool.
pub const CODE_MODE_TOOL_ID: &str = "code.run";

/// A single JavaScript cell. The host chooses its callable tools on the session
/// configuration. Only read-only tools in that session's allowlist can be exposed.
pub struct CodeModeTool;

#[derive(Deserialize, JsonSchema)]
pub struct CodeModeInput {
    /// JavaScript function body. Await tool calls and return a compact JSON value.
    pub source: String,
}

#[derive(Clone)]
pub(crate) struct CodeModeBroker {
    pub names: Arc<[String]>,
    pub sender: mpsc::Sender<NestedCall>,
}

impl CodeModeBroker {
    pub fn channel(names: Vec<String>) -> (Self, mpsc::Receiver<NestedCall>) {
        let (sender, receiver) = mpsc::channel(MAX_CALLS);
        (
            Self {
                names: names.into(),
                sender,
            },
            receiver,
        )
    }
}

pub(crate) struct NestedCall {
    pub tool: String,
    pub args: Value,
    pub reply: oneshot::Sender<AgenkitResult<Value>>,
}

impl AiTool for CodeModeTool {
    const ID: &'static str = CODE_MODE_TOOL_ID;
    type Input = CodeModeInput;
    type Output = Value;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(
            Self::ID,
            "Run a bounded JavaScript cell for dependent read-only tool calls. \
             The tools object contains the session's permitted script tools. \
             Call await tools[\"fs.search\"]({query: \"text\"}) or inspect Object.keys(tools). \
             Use Promise.all for independent reads, and return a compact JSON value. \
             Prefer this tool for search followed by several reads or filtering large results.",
        )
    }

    fn call(&self, input: Self::Input, ctx: AiToolContext) -> BoxFuture<'_, AgenkitResult<Value>> {
        Box::pin(async move {
            if input.source.len() > MAX_SOURCE_BYTES {
                return Err(AgenkitError::validation("Code Mode source exceeds 64 KiB"));
            }
            let broker = ctx.code_mode_broker().ok_or_else(|| {
                AgenkitError::tool_policy("Code Mode has no permitted tools in this session")
            })?;
            let (cancel_worker, worker_cancelled) = oneshot::channel();
            let cancellation = CancelCell {
                interrupted: Arc::new(AtomicBool::new(false)),
                signal: Some(cancel_worker),
            };
            let interrupted = cancellation.interrupted.clone();
            let deadline = Instant::now() + CELL_TIME;
            let handle = tokio::runtime::Handle::current();
            let worker = tokio::task::spawn_blocking(move || {
                handle.block_on(evaluate(
                    input.source,
                    broker,
                    interrupted,
                    worker_cancelled,
                    deadline,
                ))
            });
            tokio::select! {
                biased;
                () = ctx.cancelled() => Err(AgenkitError::Cancelled),
                result = tokio::time::timeout(CELL_TIME, worker) => match result {
                    Ok(Ok(result)) => result,
                    Ok(Err(_)) => Err(AgenkitError::internal("Code Mode worker stopped")),
                    Err(_) => Err(time_limit()),
                }
            }
        })
    }
}

struct CancelCell {
    interrupted: Arc<AtomicBool>,
    signal: Option<oneshot::Sender<()>>,
}

impl Drop for CancelCell {
    fn drop(&mut self) {
        self.interrupted.store(true, Ordering::Release);
        if let Some(signal) = self.signal.take() {
            let _ = signal.send(());
        }
    }
}

fn time_limit() -> AgenkitError {
    AgenkitError::budget_exhausted("Code Mode exceeded its time limit")
}

// The interpreter has no module loader or OS APIs. The native callback still
// verifies each request independently of the JavaScript wrapper.
const BOOTSTRAP: &str = r#"
    async (invoke, names, source) => {
        const parse = JSON.parse.bind(JSON);
        const encode = JSON.stringify.bind(JSON);
        const tools = Object.create(null);
        for (const name of names) {
            tools[name] = async (input = {}) => {
                const result = parse(await invoke(name, encode(input)));
                if (!result.ok) throw new Error(result.error);
                return result.value;
            };
        }
        Object.freeze(tools);
        const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
        const script = new AsyncFunction("tools", '"use strict";\n' + source);
        return encode(await script(tools)) ?? "null";
    }
"#;

async fn evaluate(
    source: String,
    broker: CodeModeBroker,
    cancelled: Arc<AtomicBool>,
    cancellation: oneshot::Receiver<()>,
    deadline: Instant,
) -> AgenkitResult<Value> {
    let setup_error = |_| AgenkitError::internal("Code Mode could not start its interpreter");
    let runtime = AsyncRuntime::new().map_err(setup_error)?;
    runtime.set_memory_limit(CELL_MEMORY).await;
    runtime.set_max_stack_size(256 * 1024).await;
    let interrupted = cancelled.clone();
    runtime
        .set_interrupt_handler(Some(Box::new(move || {
            interrupted.load(Ordering::Acquire) || Instant::now() >= deadline
        })))
        .await;
    let realm = AsyncContext::full(&runtime).await.map_err(setup_error)?;
    let names = serde_json::to_string(broker.names.as_ref())
        .map_err(|_| AgenkitError::internal("Code Mode could not encode its tool catalog"))?;
    let requests = Arc::new(AtomicUsize::new(0));
    let script = realm.async_with(async move |ctx| {
        let invoke = Function::new(
            ctx.clone(),
            Async(move |name: String, args: String| {
                invoke_tool(broker.clone(), requests.clone(), name, args)
            }),
        )?;
        let script: Function = ctx.eval(BOOTSTRAP)?;
        let names = ctx.json_parse(names)?;
        let promise: Promise = script.call((invoke, names, source))?;
        promise.into_future::<String>().await
    });
    let result = tokio::select! {
        biased;
        _ = cancellation => return Err(AgenkitError::Cancelled),
        result = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), script) => {
            result.map_err(|_| time_limit())?
        }
    };
    if Instant::now() >= deadline {
        return Err(time_limit());
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(AgenkitError::Cancelled);
    }
    let output = result.ok().and_then(Result::ok).ok_or_else(|| {
        AgenkitError::validation(
            "Code Mode script failed; return a JSON value and await tool calls",
        )
    })?;
    if output.len() > MAX_RESULT_BYTES {
        return Err(AgenkitError::validation("Code Mode result exceeds 64 KiB"));
    }
    serde_json::from_str(&output)
        .map_err(|_| AgenkitError::validation("Code Mode did not return valid JSON"))
}

async fn invoke_tool(
    broker: CodeModeBroker,
    requests: Arc<AtomicUsize>,
    tool: String,
    args: String,
) -> String {
    let failure = |error| json!({"ok":false,"error":error}).to_string();
    if requests.fetch_add(1, Ordering::Relaxed) >= MAX_CALLS {
        return failure("Code Mode reached its tool-call limit");
    }
    if !broker.names.contains(&tool) {
        return failure("This tool is unavailable in Code Mode");
    }
    if args.len() > MAX_ARGUMENT_BYTES {
        return failure("Code Mode tool arguments exceed 32 KiB");
    }
    let Ok(args) = serde_json::from_str(&args) else {
        return failure("Code Mode tool arguments must be JSON");
    };
    let (reply, result) = oneshot::channel();
    if broker
        .sender
        .send(NestedCall { tool, args, reply })
        .await
        .is_err()
    {
        return failure("Code Mode session ended");
    }
    match result.await {
        Ok(Ok(value)) => {
            let output = json!({"ok":true,"value":value}).to_string();
            if output.len() > MAX_RESULT_BYTES {
                return failure("Tool result exceeds 64 KiB; request fewer results");
            }
            output
        }
        Ok(Err(error)) => failure(error.kind()),
        Err(_) => failure("Code Mode session ended"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run_cell(source: &str, time: Duration) -> AgenkitResult<Value> {
        let (broker, _requests) = CodeModeBroker::channel(vec![]);
        let (_cancel, cancelled) = oneshot::channel();
        evaluate(
            source.to_owned(),
            broker,
            Arc::new(AtomicBool::new(false)),
            cancelled,
            Instant::now() + time,
        )
        .await
    }

    #[tokio::test]
    async fn isolates_globals_and_bounds_output() {
        let value = run_cell(
            "return [typeof process, typeof require, typeof fetch, typeof std, Object.keys(tools)];",
            CELL_TIME,
        )
        .await
        .unwrap();
        assert_eq!(
            value,
            json!(["undefined", "undefined", "undefined", "undefined", []])
        );
        let error = run_cell("return 'x'.repeat(65537);", CELL_TIME)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("result exceeds 64 KiB"));
    }

    #[tokio::test]
    async fn stops_cpu_loops_and_pending_promises_at_the_deadline() {
        for source in ["while (true) {}", "await new Promise(() => {});"] {
            let error = run_cell(source, Duration::from_millis(100))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("time limit"));
        }
    }

    #[tokio::test]
    async fn cancellation_stops_a_worker_awaiting_a_tool() {
        let (broker, mut calls) = CodeModeBroker::channel(vec!["fs.read".to_owned()]);
        let (cancel, cancelled) = oneshot::channel();
        let interrupted = Arc::new(AtomicBool::new(false));
        let cancellation = CancelCell {
            interrupted: interrupted.clone(),
            signal: Some(cancel),
        };
        let cell = evaluate(
            "return await tools['fs.read']({path: 'fixture.txt'});".to_owned(),
            broker,
            interrupted,
            cancelled,
            Instant::now() + CELL_TIME,
        );
        let host = async {
            let mut call = calls.recv().await.unwrap();
            assert_eq!(call.args, json!({"path": "fixture.txt"}));
            drop(cancellation);
            call.reply.closed().await;
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(cell, host) })
                .await
                .unwrap();
        assert!(matches!(result, Err(AgenkitError::Cancelled)));
    }
}
