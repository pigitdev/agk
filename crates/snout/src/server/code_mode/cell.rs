//! The interpreter that runs one Code Mode script, inside the cell process.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, Promise, function::Async};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{CodeModeBroker, NestedCall};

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

/// Runs `source` and returns its result as JSON text, or the message that
/// tells the model why it failed. A set `stop` interrupts the script, even
/// in the middle of a loop.
pub(super) async fn evaluate(
    source: String,
    broker: CodeModeBroker,
    stop: Arc<AtomicBool>,
) -> Result<String, String> {
    let setup_error = |_| "Code Mode could not start its interpreter".to_owned();
    let runtime = AsyncRuntime::new().map_err(setup_error)?;
    runtime
        .set_interrupt_handler(Some(Box::new(move || stop.load(Ordering::Acquire))))
        .await;
    let realm = AsyncContext::full(&runtime).await.map_err(setup_error)?;
    let names = serde_json::to_string(broker.names.as_ref())
        .map_err(|_| "Code Mode could not encode its tool catalog".to_owned())?;
    let result = realm
        .async_with(async move |ctx| {
            let run = async {
                let invoke = Function::new(
                    ctx.clone(),
                    Async(move |name: String, args: String| {
                        invoke_tool(broker.clone(), name, args)
                    }),
                )?;
                let script: Function = ctx.eval(BOOTSTRAP)?;
                let names = ctx.json_parse(names)?;
                let promise: Promise = script.call((invoke, names, source))?;
                promise.into_future::<String>().await
            };
            // The script's own error, such as a ReferenceError, so the model
            // can fix it rather than guess.
            run.await.catch(&ctx).map_err(|error| error.to_string())
        })
        .await;
    match result {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(format!("Code Mode script failed: {error}")),
        Err(_) => {
            Err("Code Mode script failed; return a JSON value and await tool calls".to_owned())
        }
    }
}

async fn invoke_tool(broker: CodeModeBroker, tool: String, args: String) -> String {
    let failure = |error: &str| json!({"ok":false,"error":error}).to_string();
    if !broker.names.contains(&tool) {
        return failure("This tool is unavailable in Code Mode");
    }
    let Ok(args) = serde_json::from_str::<Value>(&args) else {
        return failure("Code Mode tool arguments must be JSON");
    };
    let (reply, result) = oneshot::channel();
    if broker
        .sender
        .send(NestedCall { tool, args, reply })
        .is_err()
    {
        return failure("Code Mode session ended");
    }
    match result.await {
        Ok(Ok(value)) => json!({"ok":true,"value":value}).to_string(),
        Ok(Err(error)) => failure(&error),
        Err(_) => failure("Code Mode session ended"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run(source: &str) -> Result<String, String> {
        let (broker, _calls) = CodeModeBroker::channel(vec![], None);
        evaluate(source.to_owned(), broker, Arc::new(AtomicBool::new(false))).await
    }

    #[tokio::test]
    async fn isolates_globals_and_returns_large_results_whole() {
        let value = run(
            "return [typeof process, typeof require, typeof fetch, typeof std, Object.keys(tools)];",
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&value).unwrap(),
            json!(["undefined", "undefined", "undefined", "undefined", []])
        );
        let large = run("return 'x'.repeat(1 << 20);").await.unwrap();
        assert_eq!(large.len(), (1 << 20) + 2);
    }

    #[tokio::test]
    async fn reports_the_scripts_own_error() {
        let error = run("return missing.value;").await.unwrap_err();
        assert!(error.contains("missing"), "{error}");
    }

    #[tokio::test]
    async fn a_set_stop_interrupts_a_busy_script() {
        let (broker, _calls) = CodeModeBroker::channel(vec![], None);
        let error = evaluate(
            "while (true) {}".to_owned(),
            broker,
            Arc::new(AtomicBool::new(true)),
        )
        .await
        .unwrap_err();
        assert!(error.contains("interrupted"), "{error}");
    }

    #[tokio::test]
    async fn runs_every_call_of_a_promise_all_at_once() {
        let (broker, mut calls) = CodeModeBroker::channel(vec!["fs.read".to_owned()], None);
        let cell = evaluate(
            "return await Promise.all([...Array(32).keys()].map(n => tools['fs.read']({n})));"
                .to_owned(),
            broker,
            Arc::new(AtomicBool::new(false)),
        );
        let host = async {
            // Every call arrives before any is answered.
            let mut pending = Vec::new();
            while pending.len() < 32 {
                pending.push(calls.recv().await.unwrap());
            }
            for call in pending {
                let _ = call.reply.send(Ok(call.args["n"].clone()));
            }
        };
        let (result, ()) = tokio::join!(cell, host);
        let expected: Vec<_> = (0..32).collect();
        assert_eq!(
            serde_json::from_str::<Value>(&result.unwrap()).unwrap(),
            json!(expected)
        );
    }

    #[tokio::test]
    async fn a_failed_call_reaches_the_script_with_its_reason() {
        let (broker, mut calls) = CodeModeBroker::channel(vec!["process.run".to_owned()], None);
        let cell = evaluate(
            "try { await tools['process.run']({command: ['rm', '-rf', 'x']}); } \
             catch (error) { return error.message; }"
                .to_owned(),
            broker,
            Arc::new(AtomicBool::new(false)),
        );
        let host = async {
            let call = calls.recv().await.unwrap();
            let _ = call.reply.send(Err("denied: the user said no".to_owned()));
        };
        let (result, ()) = tokio::join!(cell, host);
        assert_eq!(result.unwrap(), "\"denied: the user said no\"");
    }
}
