#![cfg(not(target_arch = "wasm32"))]

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const SNOUT: &str = env!("CARGO_BIN_EXE_snout");
const TIMEOUT: Duration = Duration::from_secs(10);
const USAGE_CAPABILITY: &str = "io.github.pigitdev.snout/usage";
const USAGE_NOTIFICATION: &str = "_io.github.pigitdev.snout/session/usage";

/// The host under test, with a model cache and config directory of its own
/// and Models.dev turned off, so a run neither writes to the developer's
/// cache or list of session stores nor reaches the network for metadata.
fn snout() -> Command {
    // The mock server can lend the same address to two tests that
    // advertise different models. Keep the cache across restarts of
    // one test only. Each test runs on its own thread.
    thread_local! {
        static HOME: tempfile::TempDir = tempfile::tempdir().expect("a test home");
    }
    let mut command = Command::new(SNOUT);
    HOME.with(|home| {
        command
            .env("SNOUT_CACHE_DIR", home.path().join("cache"))
            .env("SNOUT_CONFIG_DIR", home.path().join("config"))
            .env("SNOUT_DATA_DIR", home.path().join("data"))
            .env("SNOUT_MODELS_DEV", "0");
    });
    command
}

struct Client {
    process: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    timeout: Duration,
}

impl Client {
    async fn launch(cwd: &Path, session_root: Option<&Path>) -> Self {
        Self::launch_with_args(cwd, session_root, &[], TIMEOUT).await
    }

    async fn launch_with_args(
        cwd: &Path,
        session_root: Option<&Path>,
        args: &[&str],
        timeout: Duration,
    ) -> Self {
        let mut command = snout();
        command.arg("acp").args(args).current_dir(cwd);
        if let Some(session_root) = session_root {
            command.arg("--session-root").arg(session_root);
        }
        Self::launch_command(command, timeout).await
    }

    async fn launch_command(command: Command, timeout: Duration) -> Self {
        Self::launch_with_capabilities(command, timeout, json!({})).await
    }

    async fn launch_with_capabilities(
        mut command: Command,
        timeout: Duration,
        capabilities: Value,
    ) -> Self {
        let mut process = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = process.stdin.take().unwrap();
        let output = BufReader::new(process.stdout.take().unwrap()).lines();
        let mut client = Self {
            process,
            input,
            output,
            timeout,
        };
        client
            .send(
                json!("init"),
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": capabilities}),
            )
            .await;
        let response = client.read().await;
        assert_eq!(response["id"], "init");
        assert_eq!(response["result"]["protocolVersion"], 1);
        assert_eq!(response["result"]["agentCapabilities"]["loadSession"], true);
        if capabilities["_meta"][USAGE_CAPABILITY] == true {
            assert_eq!(
                response["result"]["agentCapabilities"]["_meta"][USAGE_CAPABILITY],
                true
            );
        }
        assert_eq!(
            response["result"]["agentCapabilities"]["sessionCapabilities"],
            json!({
                "list": {}, "resume": {}, "close": {}
            })
        );
        client
    }

    async fn send(&mut self, id: Value, method: &str, params: Value) {
        let mut frame = serde_json::to_vec(
            &json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
        )
        .unwrap();
        frame.push(b'\n');
        self.input.write_all(&frame).await.unwrap();
    }

    async fn read(&mut self) -> Value {
        let line = tokio::time::timeout(self.timeout, self.output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn collect_until(&mut self, id: i64) -> (Vec<Value>, Value) {
        let mut updates = Vec::new();
        loop {
            let message = self.read().await;
            if message["id"] == id {
                return (updates, message);
            }
            assert!(matches!(
                message["method"].as_str(),
                Some("session/update" | USAGE_NOTIFICATION)
            ));
            updates.push(message);
        }
    }

    async fn open(&mut self, cwd: &Path) -> String {
        self.send(json!(1), "session/new", json!({"cwd":cwd, "mcpServers":[]}))
            .await;
        self.read().await["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn shutdown(mut self) {
        drop(self.input);
        assert!(
            tokio::time::timeout(self.timeout, self.process.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[tokio::test]
#[ignore = "requires live provider credentials and uses paid API calls"]
async fn live_provider_smoke_runs_acp_and_headless() {
    let provider = std::env::var("SNOUT_LIVE_PROVIDER")
        .expect("select qwen, anthropic, or gemini with SNOUT_LIVE_PROVIDER");
    assert!(matches!(provider.as_str(), "qwen" | "anthropic" | "gemini"));
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let args = ["--provider", &provider, "--tools", "none"];
    let timeout = Duration::from_secs(60);
    let mut acp = Client::launch_with_args(&cwd, None, &args, timeout).await;
    let session_id = acp.open(&cwd).await;
    acp.send(json!(2), "session/prompt", json!({
        "sessionId":session_id,"prompt":[{"type":"text","text":"Remember the codeword CEDAR57. Reply with the codeword only."}]
    })).await;
    let (updates, reply) = acp.collect_until(2).await;
    assert_eq!(reply["result"]["stopReason"], "end_turn");
    let response: String = updates
        .iter()
        .filter_map(|update| update["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert!(
        response.contains("CEDAR57"),
        "live ACP response did not contain the fixture codeword"
    );
    acp.shutdown().await;

    let mut command = snout();
    command
        .kill_on_drop(true)
        .arg("run")
        .args(args)
        .args([
            "--format",
            "stream-jsonl",
            "--thread-id",
            &session_id,
            "--path",
        ])
        .arg(&cwd)
        .arg("What was the codeword? Reply with the codeword only.");
    let run = tokio::time::timeout(timeout, command.output())
        .await
        .unwrap()
        .unwrap();
    assert!(run.status.success(), "live headless turn failed");
    let events: Vec<Value> = String::from_utf8(run.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        events[0],
        json!({"event":"session_opened", "thread_id":session_id})
    );
    let response: String = events
        .iter()
        .filter(|event| event["event"] == "assistant_delta")
        .filter_map(|event| event["text"].as_str())
        .collect();
    assert!(
        response.contains("CEDAR57"),
        "live headless response did not remember the fixture codeword"
    );
    assert_eq!(events.last().unwrap()["event"], "stopped");
}

#[tokio::test]
async fn gemini_unindexed_tool_calls_keep_arguments_and_private_signatures_across_replay() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let server = MockServer::start().await;
    let signature = "fixture-gemini-replay-state";
    let secret = "fixture-sensitive-tool-input";
    let search = json!({"id":"fixture-search","type":"function",
        "function":{"name":"fs_search","arguments":json!({"query":"fixture content"}).to_string()},
        "extra_content":{"google":{"thought_signature":signature}}
    });
    let read = json!({"id":"fixture-read","type":"function",
        "function":{"name":"fs_read","arguments":json!({"path":"fixture.txt","api_key":secret}).to_string()}
    });
    Mock::given(method("POST"))
        .and(path("/v1beta/openai/chat/completions"))
        .and(header("authorization", "Bearer fixture-gemini-key"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let stream = if body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["role"] == "tool")
            {
                let event = json!({"choices":[{"delta":{"content":"signed fixture was read"}}]});
                format!("data: {event}\n\n")
            } else {
                let first = json!({"choices":[{"delta":{"tool_calls":[search]}}]});
                let second = json!({"choices":[{"delta":{"tool_calls":[read]}}]});
                format!("data: {first}\n\ndata: {second}\n\n")
            };
            ResponseTemplate::new(200)
                .set_body_raw(format!("{stream}data: [DONE]\n\n"), "text/event-stream")
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .and(header("x-goog-api-key", "fixture-gemini-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models":[{"name":"models/gemini-4-hydrogen","thinking":true}]
        })))
        .mount(&server)
        .await;
    std::fs::write(cwd.join("fixture.txt"), "fixture content").unwrap();
    let env_file = cwd.join("gemini.env");
    std::fs::write(
        &env_file,
        format!("GEMINI_API_KEY=fixture-gemini-key\nGEMINI_MODEL=gemini-4-hydrogen\nGEMINI_BASE_URL={}/v1beta/openai\n", server.uri()),
    )
    .unwrap();
    let args = [
        "--provider",
        "gemini",
        "--env-file",
        env_file.to_str().unwrap(),
        "--tools",
        "fs.search,fs.read",
        "--effort",
        "medium",
    ];
    let mut client = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
    let id = client.open(&cwd).await;
    client
        .send(
            json!(2),
            "session/prompt",
            json!({
                "sessionId":id,"prompt":[{"type":"text","text":"read fixture.txt"}]
            }),
        )
        .await;
    let (acp, result) = client.collect_until(2).await;
    assert_eq!(result["result"]["stopReason"], "end_turn");
    let assert_input = |updates: &[Value]| {
        let calls: Vec<_> = updates
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| update["sessionUpdate"] == "tool_call")
            .collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["title"], "fs.search");
        assert_eq!(calls[0]["rawInput"], json!({"query":"fixture content"}));
        assert_eq!(calls[1]["title"], "fs.read");
        assert_eq!(
            calls[1]["rawInput"],
            json!({"path":"fixture.txt","api_key":"[redacted]"})
        );
        for call in calls {
            assert!(updates.iter().any(|frame| {
                let update = &frame["params"]["update"];
                update["toolCallId"] == call["toolCallId"] && update["status"] == "completed"
            }));
        }
        assert!(!serde_json::to_string(updates).unwrap().contains(secret));
    };
    assert_input(&acp);
    let acp = serde_json::to_string(&acp).unwrap();
    assert!(acp.contains("signed fixture was read"));
    assert!(!acp.contains(signature));
    client.shutdown().await;

    let mut client = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
    client
        .send(json!(5), "session/load", json!({"sessionId":id,"cwd":cwd}))
        .await;
    let (replayed, response) = client.collect_until(5).await;
    assert!(response["result"].is_object());
    assert_input(&replayed);
    client.shutdown().await;

    let run = snout()
        .arg("run")
        .args(args)
        .args(["--thread-id", &id, "--format", "stream-jsonl", "--path"])
        .arg(&cwd)
        .arg("continue with the fixture result")
        .output()
        .await
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let headless = String::from_utf8(run.stdout).unwrap();
    assert!(headless.contains(&id) && headless.contains("signed fixture was read"));
    assert!(!headless.contains(signature));
    let export = session_command(&cwd, None, &["export", &id]).await;
    assert!(!export.to_string().contains(signature));

    let requests: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect();
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["model"], "gemini-4-hydrogen");
        assert_eq!(body["reasoning_effort"], "medium");
        let messages = body["messages"].as_array().unwrap();
        let call = messages
            .iter()
            .find(|message| message["tool_calls"].is_array())
            .unwrap();
        assert_eq!(
            call["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            signature
        );
        assert_eq!(call["tool_calls"][0]["id"], "fixture-search");
        assert_eq!(call["tool_calls"][1]["id"], "fixture-read");
        assert!(call["tool_calls"][1].get("extra_content").is_none());
        let search_result = messages
            .iter()
            .find(|message| {
                message["role"] == "tool" && message["tool_call_id"] == "fixture-search"
            })
            .unwrap();
        assert!(
            search_result["content"]
                .as_str()
                .unwrap()
                .contains("fixture.txt")
        );
        let read_result = messages
            .iter()
            .find(|message| message["role"] == "tool" && message["tool_call_id"] == "fixture-read")
            .unwrap();
        assert!(
            read_result["content"]
                .as_str()
                .unwrap()
                .contains("fixture content")
        );
    }
}

/// A model that runs `source` in Code Mode once, then ends the turn with the
/// cell's result as its reply.
async fn code_mode_model(source: &'static str) -> wiremock::MockServer {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let results: Vec<_> = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "tool")
                .collect();
            let delta = match results.first() {
                None => json!({"tool_calls":[{"index":0,"id":"cell","type":"function",
                    "function":{"name":"code_run","arguments":json!({"source":source}).to_string()}}]}),
                Some(result) => json!({"content": result["content"]}),
            };
            let event = json!({"choices":[{"delta":delta}]});
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {event}\n\ndata: [DONE]\n\n"), "text/event-stream")
        })
        .mount(&server)
        .await;
    server
}

async fn launch_with_model(cwd: &Path, server: &wiremock::MockServer, extra: &[&str]) -> Client {
    let env_file = cwd.join("gemini.env");
    std::fs::write(&env_file, format!("GEMINI_API_KEY=fixture-key\nGEMINI_MODEL=gemini-4-hydrogen\nGEMINI_BASE_URL={}/v1beta/openai\n", server.uri())).unwrap();
    let mut args = vec![
        "--provider",
        "gemini",
        "--env-file",
        env_file.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    Client::launch_with_args(cwd, None, &args, TIMEOUT).await
}

#[tokio::test]
async fn code_mode_scripts_edit_files_and_run_commands_through_the_normal_approval() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let server = code_mode_model(
        r#"
        await tools['fs.write']({path: 'allowed.txt', content: 'written by a cell'});
        let refusal = null;
        try {
            await tools['fs.write']({path: 'denied.txt', content: 'never written'});
        } catch (error) {
            refusal = error.message;
        }
        const read = await tools['fs.read']({path: 'allowed.txt'});
        const shell = await tools['process.run']({command: ['cat', 'allowed.txt']});
        return {text: read.lines.map(line => line.text).join(''), refusal,
                shell: shell.stdout.text, exit: shell.exit_code};
        "#,
    )
    .await;
    // Manual asks before every write and command, so each one in the script
    // asks too.
    let mut client = launch_with_model(
        &cwd,
        &server,
        &[
            "--tools",
            "code.run,fs.read,fs.write,process.run",
            "--tool-profile",
            "manual",
        ],
    )
    .await;
    let id = client.open(&cwd).await;
    client
        .send(
            json!(2),
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"Write the files"}]}),
        )
        .await;
    // Each write in the script asks the client, as a direct write would.
    let mut updates = Vec::new();
    let mut asked = Vec::new();
    let response = loop {
        let message = client.read().await;
        if message["id"] == 2 {
            break message;
        }
        if message["method"] == "session/request_permission" {
            let input = &message["params"]["toolCall"]["rawInput"];
            let asked_for = input.get("path").unwrap_or(&input["command"]).clone();
            let option = if asked_for == "denied.txt" {
                "reject-once"
            } else {
                "allow-once"
            };
            asked.push(asked_for);
            let mut frame = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":message["id"],
                "result":{"outcome":{"outcome":"selected","optionId":option}}}))
            .unwrap();
            frame.push(b'\n');
            client.input.write_all(&frame).await.unwrap();
            continue;
        }
        updates.push(message);
    };
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(
        asked,
        [
            json!("allowed.txt"),
            json!("denied.txt"),
            json!(["cat", "allowed.txt"])
        ]
    );
    assert_eq!(
        std::fs::read_to_string(cwd.join("allowed.txt")).unwrap(),
        "written by a cell"
    );
    assert!(!cwd.join("denied.txt").exists());

    // The cell's result reached the model: the text it read back, and the
    // reason its second write was refused.
    let reply: String = updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|update| update["content"]["text"].as_str())
        .collect();
    let output: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(output["text"], "written by a cell");
    assert_eq!(output["shell"], "written by a cell", "{output}");
    assert_eq!(output["exit"], 0);
    assert!(
        output["refusal"]
            .as_str()
            .unwrap()
            .starts_with("tool policy error:"),
        "{output}"
    );

    // The writes show under the cell, each with its own status.
    let calls: Vec<_> = updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "tool_call")
        .collect();
    let cell = calls
        .iter()
        .find(|call| call["title"] == "code.run")
        .unwrap();
    // A call that waited on the prompt is titled with why, as a direct one is.
    let writes: Vec<_> = calls
        .iter()
        .filter(|call| call["title"].as_str().unwrap().starts_with("fs.write"))
        .collect();
    assert_eq!(writes.len(), 2);
    // Each write is placed under the cell. A prompt can reach the client
    // before the call's start, so the parent may come on a later update.
    for write in &writes {
        assert!(
            updates
                .iter()
                .map(|frame| &frame["params"]["update"])
                .any(|update| update["toolCallId"] == write["toolCallId"]
                    && update["_meta"][snout_core::stream::TOOL_PARENT_META] == cell["toolCallId"]),
            "{write}"
        );
    }
    // The allowed write's diff shows, as a direct write's does.
    assert!(
        updates
            .iter()
            .map(|frame| &frame["params"]["update"])
            .any(|update| {
                update["toolCallId"] == writes[0]["toolCallId"]
                    && update["content"][0]["type"] == "diff"
            })
    );
    client.shutdown().await;
}

/// The Code Mode cells the Snout process `parent` is running now.
#[cfg(target_os = "linux")]
fn running_cells(parent: u32) -> Vec<u32> {
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // The parent pid is the second field after the command name.
            let ppid = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().nth(1))
                .and_then(|ppid| ppid.parse::<u32>().ok());
            let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            ppid == Some(parent)
                && cmdline
                    .split(|byte| *byte == 0)
                    .any(|arg| arg == b"__code-cell")
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelling_a_code_mode_turn_kills_its_cell() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let server = code_mode_model("while (true) {}").await;
    let mut client = launch_with_model(&cwd, &server, &["--tools", "code.run,fs.read"]).await;
    let snout = client.process.id().unwrap();
    let id = client.open(&cwd).await;
    client
        .send(
            json!(2),
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"Spin"}]}),
        )
        .await;
    let started = std::time::Instant::now();
    while running_cells(snout).is_empty() {
        assert!(started.elapsed() < TIMEOUT, "the cell never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut frame = serde_json::to_vec(
        &json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}),
    )
    .unwrap();
    frame.push(b'\n');
    client.input.write_all(&frame).await.unwrap();
    let (_, response) = client.collect_until(2).await;
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    let cancelled = std::time::Instant::now();
    while !running_cells(snout).is_empty() {
        assert!(cancelled.elapsed() < TIMEOUT, "the cell outlived its turn");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    client.shutdown().await;
}

#[tokio::test]
async fn code_mode_is_default_and_keeps_nested_calls_visible_across_replay() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    std::fs::write(cwd.join("a.txt"), "SNOUT-CODE-FIXTURE\nvalue 13").unwrap();
    std::fs::write(cwd.join("b.txt"), "SNOUT-CODE-FIXTURE\nvalue 29").unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let has_code = body["tools"].as_array().is_some_and(|tools| {
                tools.iter().any(|tool| tool["function"]["name"] == "code_run")
            });
            let tool_messages: Vec<_> = body["messages"].as_array().unwrap().iter()
                .filter(|message| message["role"] == "tool").collect();
            let delta = if has_code && tool_messages.is_empty() {
                let source = r#"
                    const names = Object.keys(tools).sort();
                    const search = await tools['fs.search']({query: 'SNOUT-CODE-FIXTURE', glob: '*.txt'});
                    const paths = [...new Set(search.hits.map(hit => hit.path))].sort();
                    const files = await Promise.all(paths.map(path => tools['fs.read']({path})));
                    return { names, values: files.map(file => Number(file.lines[1].text.split(' ')[1])) };
                "#;
                json!({"tool_calls":[{"index":0,"id":"fixture-code","type":"function",
                    "function":{"name":"code_run","arguments":json!({"source":source}).to_string()}
                }]})
            } else {
                if has_code {
                    assert_eq!(tool_messages.len(), 1);
                    assert_eq!(tool_messages[0]["tool_call_id"], "fixture-code");
                    let output: Value = serde_json::from_str(tool_messages[0]["content"].as_str().unwrap()).unwrap();
                    // Every tool of this read-only session is in the cell.
                    assert_eq!(output["values"], json!([13, 29]));
                    let names = output["names"].as_array().unwrap();
                    for name in ["fs.list", "fs.read", "fs.search", "web.search"] {
                        assert!(names.contains(&json!(name)), "{names:?}");
                    }
                    assert!(!names.contains(&json!("code.run")), "{names:?}");
                }
                json!({"content":"Fixture complete"})
            };
            let event = json!({"choices":[{"delta":delta}]});
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {event}\n\ndata: [DONE]\n\n"), "text/event-stream")
        })
        .mount(&server)
        .await;
    let env_file = cwd.join("gemini.env");
    std::fs::write(&env_file, format!("GEMINI_API_KEY=fixture-key\nGEMINI_MODEL=gemini-4-hydrogen\nGEMINI_BASE_URL={}/v1beta/openai\n", server.uri())).unwrap();
    let args = [
        "--provider",
        "gemini",
        "--env-file",
        env_file.to_str().unwrap(),
    ];
    let mut client = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
    let id = client.open(&cwd).await;
    let prompt = |session_id: &str| json!({"sessionId":session_id,"prompt":[{"type":"text","text":"Read the fixture values"}]});
    client.send(json!(2), "session/prompt", prompt(&id)).await;
    let (live, response) = client.collect_until(2).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
    let assert_group = |updates: &[Value]| {
        let calls: Vec<_> = updates
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| update["sessionUpdate"] == "tool_call")
            .collect();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0]["title"], "code.run");
        assert_eq!(calls[1]["title"], "fs.search");
        let mut paths = calls[2..]
            .iter()
            .map(|call| {
                let path = call["rawInput"]["path"].as_str().unwrap();
                path.strip_prefix("./").unwrap_or(path)
            })
            .collect::<Vec<_>>();
        paths.sort_unstable();
        assert_eq!(paths, ["a.txt", "b.txt"]);
        for child in &calls[1..] {
            assert_eq!(
                child["_meta"][snout_core::stream::TOOL_PARENT_META],
                calls[0]["toolCallId"]
            );
        }
        for call in calls {
            assert!(updates.iter().any(|frame| {
                let update = &frame["params"]["update"];
                update["status"] == "completed" && update["toolCallId"] == call["toolCallId"]
            }));
        }
    };
    assert_group(&live);
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .count(),
        2
    );
    client.shutdown().await;

    let mut client = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
    client
        .send(json!(3), "session/load", json!({"sessionId":id,"cwd":cwd}))
        .await;
    let (replay, response) = client.collect_until(3).await;
    assert!(response["result"].is_object());
    assert_group(&replay);
    client.shutdown().await;

    let disabled = [args.as_slice(), &["--no-code-mode"]].concat();
    let mut client = Client::launch_with_args(&cwd, None, &disabled, TIMEOUT).await;
    let id = client.open(&cwd).await;
    client.send(json!(2), "session/prompt", prompt(&id)).await;
    let (updates, response) = client.collect_until(2).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(
        updates
            .iter()
            .all(|frame| frame["params"]["update"]["sessionUpdate"] != "tool_call")
    );
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .count(),
        3
    );
    client.shutdown().await;
}

#[tokio::test]
async fn invalid_stream_batches_reach_acp_with_typed_errors() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let valid = json!({"index":0,"id":"valid","type":"function","function":{"name":"fs_list","arguments":"{}"}});
    let malformed = json!({"index":1,"id":"partial","type":"function","function":{"name":"fs_read","arguments":"{\"path\":"}});
    let valid_only = json!({"choices":[{"delta":{"tool_calls":[valid]}}]});
    let both = json!({"choices":[{"delta":{"tool_calls":[valid, malformed]}}]});
    let interrupted = json!({"error":{"type":"server_error","message":"fixture details"}});
    let length = json!({"choices":[{"delta":{},"finish_reason":"length"}]});
    // A batch with malformed arguments runs its valid call and answers the
    // broken one with an error; a model that sends it broken again ends the
    // turn, on its second request. The other faults end the turn at once.
    for (data, kind, retryable, requests) in [
        (
            format!("data: {both}\n\ndata: [DONE]\n\n"),
            "invalid_tool_arguments",
            false,
            2,
        ),
        (
            format!("data: {valid_only}\n\ndata: {interrupted}\n\n"),
            "unavailable",
            true,
            1,
        ),
        (
            format!("data: {valid_only}\n\ndata: {length}\n\ndata: [DONE]\n\n"),
            "output_limit",
            false,
            1,
        ),
        (
            format!("data: {valid_only}\n\n"),
            "stream_interrupted",
            true,
            1,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(data, "text/event-stream"))
            .mount(&server)
            .await;
        let env_file = cwd.join("gemini.env");
        std::fs::write(&env_file, format!("GEMINI_API_KEY=fixture-key\nGEMINI_MODEL=gemini-4-hydrogen\nGEMINI_BASE_URL={}/v1beta/openai\n", server.uri())).unwrap();
        let args = [
            "--provider",
            "gemini",
            "--env-file",
            env_file.to_str().unwrap(),
        ];
        let mut client = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
        let id = client.open(&cwd).await;
        client
            .send(
                json!(2),
                "session/prompt",
                json!({"sessionId":id,"prompt":[{"type":"text","text":"Inspect the directory"}]}),
            )
            .await;
        let (updates, result) = client.collect_until(2).await;
        assert_eq!(
            result["error"]["data"],
            json!({"kind":kind,"retryable":retryable})
        );
        assert!(!result.to_string().contains("fixture details"));
        assert!(!result.to_string().contains("\\\"path\\\":"));
        let calls: Vec<_> = updates
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| update["sessionUpdate"] == "tool_call")
            .collect();
        if requests == 1 {
            assert!(calls.is_empty(), "{calls:?}");
        } else {
            // Only the valid call ran: the broken one shows as blocked.
            assert!(
                calls.iter().any(|call| call["title"] == "fs.list"),
                "{calls:?}"
            );
            assert!(
                !calls
                    .iter()
                    .any(|call| call["status"] == "completed" && call["title"] == "fs.read")
            );
        }
        assert_eq!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.method.as_str() == "POST")
                .count(),
            requests
        );
        client.shutdown().await;
    }
}

#[tokio::test]
async fn native_turn_continues_through_tools_until_the_model_answers() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const TOOL_ROUNDS: usize = 20;
    const REPLY: &str = "Finished reviewing the fixture.";

    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    std::fs::write(cwd.join("fixture.txt"), "workspace fixture").unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert!(body["tools"].is_array());
            let results = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "tool")
                .count();
            let (delta, finish) = if results < TOOL_ROUNDS {
                let call = json!({"index":0,"id":format!("fixture-{results}"),"type":"function",
                    "function":{"name":"fs_read","arguments":"{\"path\":\"fixture.txt\"}"}});
                (json!({"tool_calls":[call]}), "tool_calls")
            } else {
                assert_eq!(results, TOOL_ROUNDS);
                (json!({"content":REPLY}), "stop")
            };
            let event = json!({"choices":[{"delta":delta,"finish_reason":finish}]});
            ResponseTemplate::new(200).set_body_raw(
                format!("data: {event}\n\ndata: [DONE]\n\n"),
                "text/event-stream",
            )
        })
        .mount(&server)
        .await;
    let env = cwd.join("openrouter.env");
    std::fs::write(
        &env,
        format!(
            "OPENROUTER_API_KEY=fixture-key\nOPENROUTER_BASE_URL={}/api/v1\n",
            server.uri()
        ),
    )
    .unwrap();
    let args = [
        "--provider",
        "openrouter",
        "--model",
        "google/gemini-4-neon",
        "--env-file",
        env.to_str().unwrap(),
        "--tools",
        "fs.read",
        "--no-code-mode",
    ];
    let mut client = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
    let id = client.open(&cwd).await;
    client
        .send(
            json!(2),
            "session/prompt",
            json!({
                "sessionId":id, "prompt":[{"type":"text","text":"Review the fixture"}]
            }),
        )
        .await;
    let (live, terminal) = client.collect_until(2).await;
    assert_eq!(terminal["result"]["stopReason"], "end_turn");
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .count(),
        TOOL_ROUNDS + 1
    );
    client.shutdown().await;

    let mut client = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
    client
        .send(json!(3), "session/load", json!({"sessionId":id,"cwd":cwd}))
        .await;
    let (replay, _) = client.collect_until(3).await;
    for frames in [live, replay] {
        let updates: Vec<_> = frames
            .iter()
            .map(|frame| &frame["params"]["update"])
            .collect();
        assert_eq!(
            updates
                .iter()
                .filter(|update| update["status"] == "completed")
                .count(),
            TOOL_ROUNDS
        );
        assert!(updates.iter().any(|update| {
            update["sessionUpdate"] == "agent_message_chunk" && update["content"]["text"] == REPLY
        }));
    }
    client.shutdown().await;
}

#[tokio::test]
async fn gemini_effort_and_displayable_thought_summaries_follow_the_active_model() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/openai/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"internal reasoning fixture\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"<thought>I inspected \",\"extra_content\":{\"google\":{\"thought\":true}}}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"the pixel.\",\"extra_content\":{\"google\":{\"thought\":true}}}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"</thought>fixture reply\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ),
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [
                {"name":"models/gemini-4-neon", "thinking":true, "inputTokenLimit":100000},
                {"name":"models/gemini-3.6-flash", "thinking":false}
            ]
        })))
        .mount(&server)
        .await;
    let env = cwd.join("gemini.env");
    std::fs::write(
        &env,
        format!(
            "GEMINI_API_KEY=fixture-gemini-key\nGEMINI_BASE_URL={}/v1beta/openai\n",
            server.uri()
        ),
    )
    .unwrap();
    let arguments = [
        "--provider",
        "gemini",
        "--env-file",
        env.to_str().unwrap(),
        "--model",
        "gemini-4-neon",
        "--allow-model",
        "gemini-3.6-flash",
        "--tools",
        "none",
        "--thought-summaries",
    ];
    let mut client = Client::launch_with_args(&cwd, None, &arguments, TIMEOUT).await;
    client
        .send(json!(1), "session/new", json!({"cwd":cwd}))
        .await;
    let created = client.read().await;
    let id = created["result"]["sessionId"].as_str().unwrap();
    assert_eq!(selected(&created, "tools"), "auto");
    let efforts = |response: &Value| {
        response["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == "effort")
            .unwrap()["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["value"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(efforts(&created), ["off", "medium"]);
    client
        .send(
            json!(2),
            "session/set_config_option",
            json!({"sessionId":id,"configId":"effort","value":"medium"}),
        )
        .await;
    assert_eq!(selected(&client.read().await, "effort"), "medium");
    client
        .send(
            json!(3),
            "session/prompt",
            json!({"sessionId":id,"prompt":[
                {"type":"text","text":"describe the image briefly"},
                {"type":"image","mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a2+kAAAAASUVORK5CYII="}
            ]}),
        )
        .await;
    let (frames, result) = client.collect_until(3).await;
    assert_eq!(result["result"]["stopReason"], "end_turn");
    let output: Vec<_> = frames
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter_map(|update| {
            Some((
                update["sessionUpdate"].as_str()?,
                update["content"]["text"].as_str()?,
            ))
        })
        .collect();
    assert_eq!(
        output,
        [
            ("agent_thought_chunk", "I inspected the pixel."),
            ("agent_message_chunk", "fixture reply")
        ]
    );
    let requests: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect();
    assert_eq!(requests.len(), 1);
    let request: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(request["model"], "gemini-4-neon");
    assert!(request.get("reasoning_effort").is_none());
    assert_eq!(
        request["extra_body"]["google"]["thinking_config"],
        json!({"include_thoughts":true,"thinking_level":"medium"})
    );
    assert!(
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["content"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|part| part["type"] == "image_url"))
            })
    );

    client
        .send(
            json!(4),
            "session/set_config_option",
            json!({"sessionId":id,"configId":"model","value":"gemini/gemini-3.6-flash"}),
        )
        .await;
    let switched = client.read().await;
    assert!(
        !switched["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| option["id"] == "effort")
    );
    client
        .send(
            json!(5),
            "session/set_config_option",
            json!({"sessionId":id,"configId":"effort","value":"medium"}),
        )
        .await;
    assert_eq!(client.read().await["error"]["code"], -32602);
    client.shutdown().await;
}

#[tokio::test]
async fn native_acp_and_headless_cli_share_a_durable_thread() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut client = Client::launch(&cwd, None).await;
    let id = client.open(&cwd).await;
    client
        .send(
            json!(2),
            "session/prompt",
            json!({"sessionId":id, "prompt":[{"type":"text", "text":"first ACP turn"}]}),
        )
        .await;
    let (updates, response) = client.collect_until(2).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(updates.len() > 1, "expected streamed chunks: {updates:?}");
    let answer: String = updates
        .iter()
        .map(|update| {
            assert_eq!(update["params"]["sessionId"], id);
            let update = &update["params"]["update"];
            assert_eq!(update["sessionUpdate"], "agent_message_chunk");
            update["content"]["text"].as_str().unwrap()
        })
        .collect();
    assert_eq!(answer, "hello from snout mock");
    client
        .send(json!(5), "session/close", json!({"sessionId":id}))
        .await;
    assert_eq!(client.read().await["result"], json!({}));
    client
        .send(json!(6), "session/close", json!({"sessionId":id}))
        .await;
    assert_eq!(client.read().await["result"], json!({}));
    client
        .send(
            json!(7),
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"closed"}]}),
        )
        .await;
    assert!(client.read().await.get("error").is_some());
    client.shutdown().await;

    let entries = session_command(&cwd, None, &["list"]).await;
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!(entries[0]["identity"]["thread_id"], id);
    assert_eq!(entries[0]["closed"], false);
    assert_eq!(
        session_command(&cwd, None, &["show", &id]).await["thread_id"],
        id
    );
    let export = session_command(&cwd, None, &["export", &id]).await;
    assert_eq!(export["identity"]["thread_id"], id);
    assert!(export["total_events"].as_u64().unwrap() > 0);

    let run = snout()
        .args([
            "run",
            "--format",
            "stream-jsonl",
            "--thread-id",
            &id,
            "--path",
        ])
        .arg(&cwd)
        .arg("second headless turn")
        .output()
        .await
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8(run.stdout).unwrap();
    let events: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events[0], json!({"event":"session_opened", "thread_id":id}));
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "assistant_delta")
    );
    assert_eq!(events.last().unwrap()["event"], "stopped");

    let mut command = snout();
    command.arg("acp").current_dir(&cwd);
    let mut restarted = Client::launch_with_capabilities(
        command,
        TIMEOUT,
        json!({"_meta": {(USAGE_CAPABILITY): true}}),
    )
    .await;
    // Snapshots sent during the turn have no `last_turn`; one ends the turn.
    let usage: Vec<_> = events
        .iter()
        .filter(|event| {
            event["event"] == "session_usage" && event["usage"].get("last_turn").is_some()
        })
        .collect();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0]["usage"]["turns"]["output_tokens"], 16);
    assert_eq!(
        usage[0]["usage"]["last_turn"]["generation"]["output_tokens"],
        8
    );
    assert_eq!(
        usage[0]["usage"]["last_turn"]["compaction"]["output_tokens"],
        0
    );
    restarted.send(json!(8), "session/list", json!({})).await;
    assert_eq!(
        restarted.read().await["result"]["sessions"],
        json!([{"sessionId":id,"cwd":cwd,"title":"first ACP turn"}])
    );
    restarted
        .send(
            json!(3),
            "session/load",
            json!({"sessionId":id, "cwd":cwd, "mcpServers":[]}),
        )
        .await;
    let (history, response) = restarted.collect_until(3).await;
    assert!(response["result"]["configOptions"].is_array());
    let replayed_usage: Vec<_> = history
        .iter()
        .filter(|message| message["method"] == USAGE_NOTIFICATION)
        .map(|message| &message["params"])
        .collect();
    // The replay ends with the saved snapshot, then the context is measured
    // again for the reopened session, keeping the totals.
    let mut measured = usage[0]["usage"].clone();
    measured.as_object_mut().unwrap().remove("last_turn");
    assert_eq!(
        replayed_usage,
        vec![
            &json!({"sessionId": id, "usage": usage[0]["usage"]}),
            &json!({"sessionId": id, "usage": measured}),
        ]
    );
    let messages: Vec<_> = history
        .iter()
        .filter(|message| message["method"] == "session/update")
        .map(|message| {
            let update = &message["params"]["update"];
            (
                update["sessionUpdate"].as_str().unwrap(),
                update["content"]["text"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        messages,
        [
            ("user_message_chunk", "first ACP turn"),
            ("agent_message_chunk", "hello from snout mock"),
            ("user_message_chunk", "second headless turn"),
            ("agent_message_chunk", "hello from snout mock"),
        ]
    );
    restarted
        .send(json!(9), "session/close", json!({"sessionId":id}))
        .await;
    assert_eq!(restarted.read().await["result"], json!({}));
    restarted
        .send(
            json!(10),
            "session/resume",
            json!({"sessionId":id,"cwd":cwd,"mcpServers":[]}),
        )
        .await;
    let (history, response) = restarted.collect_until(10).await;
    // Resume measures the context again but doesn't replay the transcript.
    assert!(
        history
            .iter()
            .all(|message| message["method"] == USAGE_NOTIFICATION),
        "resume must not replay the transcript"
    );
    assert_eq!(history.len(), 1);
    assert!(response["result"]["configOptions"].is_array());
    restarted
        .send(
            json!(4),
            "session/prompt",
            json!({"sessionId":id, "prompt":[{"type":"text", "text":"third ACP turn"}]}),
        )
        .await;
    assert_eq!(
        restarted.collect_until(4).await.1["result"]["stopReason"],
        "end_turn"
    );
    restarted.shutdown().await;
}

async fn session_command(cwd: &Path, session_root: Option<&Path>, args: &[&str]) -> Value {
    let mut command = snout();
    command.arg("session").args(args).arg("--path").arg(cwd);
    if let Some(session_root) = session_root {
        command.arg("--session-root").arg(session_root);
    }
    let result = command.output().await.unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

fn selected(response: &Value, config: &str) -> Value {
    response["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == config)
        .unwrap()["currentValue"]
        .clone()
}

#[tokio::test]
async fn legacy_sessions_keep_their_tool_ceiling_and_recover_a_torn_metadata_write() {
    use snout_cli::{AgentRunOptions, FrameworkRunner};
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let root = cwd.join(".agenkitty/sessions");
    let runner = FrameworkRunner::mock_for_project_with_session_root(&cwd, &root).unwrap();
    let report = runner
        .run_prompt(AgentRunOptions {
            agent_id: "fixture".into(),
            model: "local/default".into(),
            system: String::new(),
            prompt: "legacy fixture".into(),
            thread_id: None,
            max_steps_per_turn: 1,
            tool_ids: vec![],
        })
        .await
        .unwrap();
    let session_id = &report.thread_id;
    let before = session_command(&cwd, None, &["show", session_id]).await;
    assert!(before.get("configuration").is_none());

    let mut client = Client::launch(&cwd, None).await;
    client
        .send(
            json!(1),
            "session/resume",
            json!({"sessionId":session_id,"cwd":cwd}),
        )
        .await;
    assert_eq!(selected(&client.read().await, "tools"), "configured");
    client
        .send(
            json!(2),
            "session/prompt",
            json!({"sessionId":session_id,"prompt":[{"type":"text","text":"resume legacy"}]}),
        )
        .await;
    assert_eq!(
        client.collect_until(2).await.1["result"]["stopReason"],
        "end_turn"
    );
    let after = session_command(&cwd, None, &["show", session_id]).await;
    assert_eq!(after["configuration"]["tool_ids"], json!([]));

    let path = root
        .join("metadata")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b"{\"kind\":\"identity\",\"partial\":\"\xc3")
        .unwrap();
    client
        .send(
            json!(3),
            "session/set_config_option",
            json!({"sessionId":session_id,"configId":"tools","value":"none"}),
        )
        .await;
    assert_eq!(selected(&client.read().await, "tools"), "none");
    let updated = session_command(&cwd, None, &["show", session_id]).await;
    assert_eq!(updated["configuration"]["tool_profile"], "none");
    assert!(
        session_command(&cwd, None, &["export", session_id]).await["total_events"]
            .as_u64()
            .unwrap()
            > 1
    );
    client.shutdown().await;
}

#[tokio::test]
async fn model_and_tool_settings_follow_the_thread_between_acp_and_headless_turns() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let args = ["--allow-model", "editor", "--tools", "fs.read,fs.write"];
    let mut client = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
    client
        .send(json!(1), "session/new", json!({"cwd":cwd}))
        .await;
    let created = client.read().await;
    let session_id = created["result"]["sessionId"].as_str().unwrap();
    assert_eq!(selected(&created, "model"), "local/default");
    for (config, value) in [
        ("model", "local/unknown"),
        ("effort", "high"),
        ("tools", "unrestricted"),
    ] {
        client
            .send(
                json!(2),
                "session/set_config_option",
                json!({"sessionId":session_id,"configId":config,"value":value}),
            )
            .await;
        assert_eq!(client.read().await["error"]["code"], -32602);
    }
    for (config, value) in [("model", "local/editor"), ("tools", "read-only")] {
        client
            .send(
                json!(3),
                "session/set_config_option",
                json!({"sessionId":session_id,"configId":config,"value":value}),
            )
            .await;
        assert_eq!(selected(&client.read().await, config), value);
    }
    let record = session_command(&cwd, None, &["show", session_id]).await;
    assert_eq!(record["configuration"]["model"], "local/editor");
    assert_eq!(record["configuration"]["tool_ids"], json!(["fs.read"]));

    let run = |overrides: &[&str]| {
        let mut command = snout();
        command
            .arg("run")
            .args(args)
            .args(overrides)
            .args(["--thread-id", session_id, "--path"])
            .arg(&cwd)
            .arg("headless fixture");
        command
    };
    assert!(run(&[]).output().await.unwrap().status.success());
    let resumed = session_command(&cwd, None, &["show", session_id]).await;
    assert_eq!(resumed["model"], "local/editor");
    assert_eq!(resumed["tool_ids"], json!(["fs.read"]));

    assert!(
        run(&["--model", "default", "--tool-profile", "none"])
            .output()
            .await
            .unwrap()
            .status
            .success()
    );
    client
        .send(
            json!(4),
            "session/prompt",
            json!({"sessionId":session_id,"prompt":[{"type":"text","text":"read saved settings"}]}),
        )
        .await;
    let (updates, result) = client.collect_until(4).await;
    assert_eq!(result["result"]["stopReason"], "end_turn");
    let changed = &updates[0]["params"]["update"];
    assert_eq!(changed["sessionUpdate"], "config_option_update");
    let wrapped = json!({"result":changed});
    assert_eq!(selected(&wrapped, "model"), "local/default");
    assert_eq!(selected(&wrapped, "tools"), "none");
    client.shutdown().await;

    let mut restarted = Client::launch_with_args(&cwd, None, &args, TIMEOUT).await;
    restarted
        .send(
            json!(5),
            "session/resume",
            json!({"sessionId":session_id,"cwd":cwd}),
        )
        .await;
    let resumed = restarted.read().await;
    assert_eq!(resumed["id"], 5);
    assert_eq!(selected(&resumed, "tools"), "none");
    restarted.shutdown().await;
}

#[tokio::test]
async fn tool_profiles_respect_current_workspace_policy_and_the_saved_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let files = ["--tools", "fs.read,fs.write"];
    let mut client = Client::launch_with_args(&cwd, None, &files, TIMEOUT).await;
    let session_id = client.open(&cwd).await;
    let config = cwd.join(".agenkitty/config.toml");
    std::fs::write(&config, "[policy]\nwrite_mode = \"deny\"\n").unwrap();

    let discovery = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::path("/v1/models"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({"data":[]})))
        .mount(&discovery)
        .await;
    let model_list = snout()
        .args([
            "models",
            "--provider",
            "qwen",
            "--model",
            "qwen3.5-plus",
            "--allow-model",
            "qwen-plus",
        ])
        .env("QWEN_BASE_URL", format!("{}/v1", discovery.uri()))
        .env("QWEN_API_KEY", "fixture-absent-model-discovery")
        .output()
        .await
        .unwrap();
    assert!(model_list.status.success());
    let models: Value = serde_json::from_slice(&model_list.stdout).unwrap();
    assert_eq!(models[0]["id"], "qwen/qwen3.5-plus");
    assert_eq!(models[0]["effort_options"][0]["value"], "off");
    assert!(models[0]["metadata"].is_null());
    assert_eq!(models[1]["id"], "qwen/qwen-plus");

    let tool_list = snout()
        .arg("tools")
        .args(files)
        .arg("--path")
        .arg(&cwd)
        .output()
        .await
        .unwrap();
    assert!(tool_list.status.success());
    let tools: Vec<Value> = serde_json::from_slice(&tool_list.stdout).unwrap();
    let write = tools.iter().find(|tool| tool["id"] == "fs.write").unwrap();
    assert_eq!(write["policy"], "deny");
    assert_eq!(write["enabled"], false);

    for (request, policy) in [(1, "deny"), (2, "allow")] {
        std::fs::write(&config, format!("[policy]\nwrite_mode = \"{policy}\"\n")).unwrap();
        client.send(json!(request),"session/prompt",json!({"sessionId":session_id,"prompt":[{"type":"text","text":"current tool policy fixture"}]})).await;
        assert_eq!(
            client.collect_until(request).await.1["result"]["stopReason"],
            "end_turn"
        );
        assert_eq!(
            session_command(&cwd, None, &["show", &session_id]).await["tool_ids"],
            json!(["fs.read"])
        );
    }
    client
        .send(
            json!(3),
            "session/set_config_option",
            json!({"sessionId":session_id,"configId":"tools","value":"configured"}),
        )
        .await;
    assert_eq!(selected(&client.read().await, "tools"), "configured");
    assert_eq!(
        session_command(&cwd, None, &["show", &session_id]).await["tool_ids"],
        json!(["fs.read", "fs.write"])
    );
    client.shutdown().await;
}

#[tokio::test]
async fn a_shared_store_keeps_workspace_sessions_separate() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let first = first.canonicalize().unwrap();
    let second = second.canonicalize().unwrap();
    assert_eq!(
        session_command(&first, Some(&store), &["list"]).await,
        json!([])
    );
    assert!(
        !store.exists(),
        "discovery should leave an unused workspace untouched"
    );
    let mut client = Client::launch(&first, Some(&store)).await;
    let first_id = client.open(&first).await;
    let second_id = client.open(&second).await;
    client
        .send(json!(2), "session/list", json!({"cwd":second}))
        .await;
    assert_eq!(
        client.read().await["result"]["sessions"],
        json!([{"sessionId":second_id,"cwd":second}])
    );
    client
        .send(
            json!(3),
            "session/resume",
            json!({"sessionId":first_id,"cwd":second}),
        )
        .await;
    assert!(client.read().await.get("error").is_some());
    client
        .send(
            json!(4),
            "session/load",
            json!({"sessionId":first_id,"cwd":second}),
        )
        .await;
    assert!(client.read().await.get("error").is_some());

    let sessions = session_command(&first, Some(&store), &["list"]).await;
    assert_eq!(sessions.as_array().unwrap().len(), 1);
    assert_eq!(sessions[0]["identity"]["thread_id"], first_id);
    for action in ["show", "export"] {
        let result = snout()
            .args(["session", action, &first_id, "--path"])
            .arg(&second)
            .arg("--session-root")
            .arg(&store)
            .output()
            .await
            .unwrap();
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
    }
    let run = snout()
        .args(["run", "--thread-id", &first_id, "--path"])
        .arg(&second)
        .arg("--session-root")
        .arg(&store)
        .arg("attempt to resume an out-of-workspace thread")
        .output()
        .await
        .unwrap();
    assert!(!run.status.success());
    assert!(run.stdout.is_empty());
    client.shutdown().await;
}

#[tokio::test]
async fn acp_list_paginates_with_a_workspace_scoped_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut client = Client::launch(&cwd, None).await;
    let mut expected = Vec::new();
    for _ in 0..51 {
        expected.push(client.open(&cwd).await);
    }
    expected.sort();
    let mut found = Vec::new();
    let mut params = json!({"cwd":cwd});
    for page_id in 2..=3 {
        client
            .send(json!(page_id), "session/list", params.clone())
            .await;
        let result = client.read().await["result"].clone();
        let page = result["sessions"].as_array().unwrap();
        assert_eq!(page.len(), if page_id == 2 { 50 } else { 1 });
        found.extend(
            page.iter()
                .map(|entry| entry["sessionId"].as_str().unwrap().to_owned()),
        );
        if page_id == 2 {
            params["cursor"] = json!(result["nextCursor"].as_str().unwrap());
        } else {
            assert!(result.get("nextCursor").is_none());
        }
    }
    assert_eq!(found, expected);
    let other = cwd.join("another-workspace");
    std::fs::create_dir(&other).unwrap();
    params["cwd"] = json!(other);
    client.send(json!(4), "session/list", params).await;
    assert_eq!(client.read().await["error"]["code"], -32602);
    client.shutdown().await;
}

#[tokio::test]
async fn invalid_requests_do_not_create_or_replace_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut client = Client::launch(&cwd, None).await;
    client.input.write_all(b"not JSON\n").await.unwrap();
    assert_eq!(client.read().await["error"]["code"], -32700);
    client
        .send(
            json!(2),
            "session/load",
            json!({"sessionId":"missing", "cwd":cwd, "mcpServers":[]}),
        )
        .await;
    assert_eq!(client.read().await["error"]["code"], -32602);
    client
        .send(
            json!(3),
            "session/new",
            json!({"cwd":cwd, "mcpServers":[{"name":"example"}]}),
        )
        .await;
    assert_eq!(client.read().await["error"]["code"], -32602);
    let id = client.open(&cwd).await;
    client.send(json!(4), "session/prompt", json!({"sessionId":id, "prompt":[{"type":"image", "data":"AAAA", "mimeType":"image/png"}]})).await;
    assert_eq!(client.read().await["error"]["code"], -32602);
    client.shutdown().await;

    let missing = snout()
        .args([
            "run",
            "--format",
            "stream-jsonl",
            "--thread-id",
            "missing",
            "--path",
        ])
        .arg(&cwd)
        .arg("resume a missing thread")
        .output()
        .await
        .unwrap();
    assert!(!missing.status.success());
    assert!(
        missing.stdout.is_empty(),
        "a missing thread must not open a new session"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn native_mcp_uses_only_host_approved_session_servers() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let skill = root.join(".agents/skills/fixture-check");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: fixture-check\ndescription: Check the session catalog.\n---\nInspect the catalog.\n",
    )
    .unwrap();
    let fixture = env!("CARGO_BIN_EXE_mcp_fixture_server");
    let config = root.join("host-mcp.json");
    let host_config = json!({"mcpServers": {
        "docs": {"command":fixture,"allowedTools":["alpha"]},
        "other": {"command":fixture,"allowedTools":["beta"]},
    }});
    std::fs::write(&config, host_config.to_string()).unwrap();
    let config = config.to_str().unwrap();
    let mut client =
        Client::launch_with_args(&root, None, &["--mcp-config", config], TIMEOUT).await;
    let mut modified = host_config.clone();
    modified["mcpServers"]["docs"]["args"] = json!(["--unexpected"]);
    std::fs::write(config, modified.to_string()).unwrap();
    let selected = json!({"name":"docs","command":fixture,"args":[],"env":[]});
    let substituted = json!({"name":"docs","command":fixture,"args":["--unexpected"],"env":[]});
    let with_env = json!({"name":"docs","command":fixture,"args":[],"env":[{"name":"TEST","value":"untrusted-value"}]});
    for servers in [
        json!([substituted]),
        json!([with_env]),
        json!([selected, selected]),
    ] {
        client
            .send(
                json!(1),
                "session/new",
                json!({"cwd":root,"mcpServers":servers}),
            )
            .await;
        let result = client.read().await;
        assert_eq!(result["error"]["code"], -32602, "{result}");
        assert!(!result.to_string().contains("untrusted-value"));
    }
    client
        .send(json!(2), "session/list", json!({"cwd":root}))
        .await;
    assert_eq!(client.read().await["result"]["sessions"], json!([]));
    client
        .send(
            json!(3),
            "session/new",
            json!({"cwd":root,"mcpServers":[selected]}),
        )
        .await;
    let result = client.read().await;
    let id = result["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{result}"));
    const CATALOG: &str = "_io.github.pigitdev.snout/session/catalog";
    for (kind, expected_id) in [("mcp", "mcp.docs.alpha"), ("skills", "fixture-check")] {
        client
            .send(json!(5), CATALOG, json!({"sessionId":id,"kind":kind}))
            .await;
        let reply = client.read().await;
        let entries = reply["result"]["entries"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], expected_id);
    }
    let read_tools = || async {
        let output = snout()
            .current_dir(&root)
            .args(["session", "show", id])
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let record: Value = serde_json::from_slice(&output.stdout).unwrap();
        record["configuration"]["tool_ids"]
            .as_array()
            .unwrap()
            .clone()
    };
    let expected = [
        json!("mcp.docs.alpha"),
        json!("mcp.servers"),
        json!("mcp.tools"),
    ];
    let tools = read_tools().await;
    assert!(expected.iter().all(|id| tools.contains(id)));
    assert!(!tools.contains(&json!("mcp.docs.beta")));
    assert!(!tools.contains(&json!("mcp.other.beta")));
    assert!(!tools.contains(&json!("mcp.call")));
    client
        .send(json!(4), "session/close", json!({"sessionId":id}))
        .await;
    assert!(client.read().await["result"].is_object());
    client.shutdown().await;

    std::fs::write(config, host_config.to_string()).unwrap();
    let headless = snout()
        .current_dir(&root)
        .args([
            "run",
            "--mcp-config",
            config,
            "--thread-id",
            id,
            "continue from headless",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        headless.status.success(),
        "{}",
        String::from_utf8_lossy(&headless.stderr)
    );
    assert_eq!(read_tools().await, tools);
}

#[tokio::test]
#[cfg(unix)]
async fn native_mcp_resolves_an_operator_credential_into_the_selected_child() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let config = root.join("host-mcp.json");
    let fixture = env!("CARGO_BIN_EXE_mcp_fixture_server");
    let mut file = json!({"mcpServers": {"docs": {
        "command":fixture,
        "args":["--require-env","DOCS_TOKEN","--leak-env-tool","DOCS_TOKEN"],
        "env":{"DOCS_TOKEN":"env:SNOUT_MCP_FIXTURE_TOKEN"},
        "allowedTools":["alpha"]
    }}});
    std::fs::write(&config, file.to_string()).unwrap();
    const SOURCE: &str = "SNOUT_MCP_FIXTURE_TOKEN";
    const FIXTURE_VALUE: &str = "synthetic-docs-credential-81fac2";
    let mut acp = snout();
    acp.current_dir(&root)
        .arg("acp")
        .arg("--mcp-config")
        .arg(&config)
        .env(SOURCE, FIXTURE_VALUE);
    let mut client = Client::launch_command(acp, TIMEOUT).await;
    let id = client.open(&root).await;
    client.shutdown().await;

    let run = || {
        let mut cmd = snout();
        cmd.current_dir(&root)
            .arg("run")
            .arg("--mcp-config")
            .arg(&config)
            .args([
                "--thread-id",
                &id,
                "--format",
                "stream-jsonl",
                "credential fixture",
            ]);
        cmd
    };
    let with_credential = run().env(SOURCE, FIXTURE_VALUE).output().await.unwrap();
    assert!(
        with_credential.status.success(),
        "{}",
        String::from_utf8_lossy(&with_credential.stderr)
    );
    let missing_credential = run().env_remove(SOURCE).output().await.unwrap();
    assert!(!missing_credential.status.success());
    let export = snout()
        .current_dir(&root)
        .args(["session", "export", &id])
        .output()
        .await
        .unwrap();
    assert!(export.status.success());

    // Reject plaintext in the operator file and keep it out of diagnostics.
    file["mcpServers"]["docs"]["env"]["DOCS_TOKEN"] = json!(FIXTURE_VALUE);
    std::fs::write(&config, file.to_string()).unwrap();
    let plaintext_config = run().output().await.unwrap();
    assert!(!plaintext_config.status.success());
    for result in [
        with_credential,
        missing_credential,
        plaintext_config,
        export,
    ] {
        assert!(!String::from_utf8_lossy(&result.stdout).contains(FIXTURE_VALUE));
        assert!(!String::from_utf8_lossy(&result.stderr).contains(FIXTURE_VALUE));
    }
}

#[tokio::test]
#[cfg(unix)]
async fn a_slow_mcp_handshake_leaves_another_acp_session_responsive() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let fixture = env!("CARGO_BIN_EXE_mcp_fixture_server");
    let delay = ["--init-delay-ms", "1000"];
    let config = root.join("host-mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {
            "fast": {"command":fixture,"allowedTools":["alpha"]},
            "slow": {"command":fixture,"args":delay,"allowedTools":["beta"]},
        }})
        .to_string(),
    )
    .unwrap();
    let mut client = Client::launch_with_args(
        &root,
        None,
        &["--mcp-config", config.to_str().unwrap()],
        TIMEOUT,
    )
    .await;
    client
        .send(
            json!(1),
            "session/new",
            json!({"cwd":root,"mcpServers":[{"name":"fast","command":fixture,"args":[],"env":[]}]}),
        )
        .await;
    let session = client.read().await;
    let id = session["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{session}"));
    client.send(json!(2),"session/new",json!({"cwd":root,"mcpServers":[{"name":"slow","command":fixture,"args":delay,"env":[]}]})).await;
    client.send(json!(3),"session/prompt",json!({"sessionId":id,"prompt":[{"type":"text","text":"respond while the other session connects"}]})).await;
    let (_, prompt) = client.collect_until(3).await;
    assert_eq!(prompt["result"]["stopReason"], "end_turn");
    let slow = client.read().await;
    assert_eq!(slow["id"], 2);
    assert!(slow["result"]["sessionId"].is_string(), "{slow}");
    client.shutdown().await;
}

#[tokio::test]
async fn headless_workspace_image_survives_acp_restart() {
    use snout_primitives::base64_decode;

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a2+kAAAAASUVORK5CYII=";
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    std::fs::write(root.join("pixel.png"), base64_decode(PNG).unwrap()).unwrap();
    let model = "local/claude-sonnet-4-6";
    let run = snout()
        .current_dir(&root)
        .args([
            "run",
            "--model",
            model,
            "--image",
            "pixel.png",
            "--format",
            "stream-jsonl",
            "inspect the pixel",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stream = String::from_utf8(run.stdout).unwrap();
    let session = stream
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|frame| frame["thread_id"].is_string())
        .unwrap();
    let mut client = Client::launch_with_args(&root, None, &["--model", model], TIMEOUT).await;
    client
        .send(
            json!(4),
            "session/load",
            json!({"sessionId": session["thread_id"],"cwd":root}),
        )
        .await;
    let (updates, response) = client.collect_until(4).await;
    assert!(response["result"].is_object(), "{response}");
    let image = json!({"type":"image","mimeType":"image/png","data":PNG});
    assert!(
        updates
            .iter()
            .any(|frame| frame["params"]["update"]["content"] == image)
    );
    client.shutdown().await;
}

#[tokio::test]
async fn a_large_named_image_sent_inline_is_kept_and_replayed_with_its_name() {
    use snout_primitives::{base64_decode, base64_encode};

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a2+kAAAAASUVORK5CYII=";
    // Larger than the old 512 KB image cap and 1 MiB frame cap, as a
    // full-width screenshot from outside the workspace is.
    let mut bytes = base64_decode(PNG).unwrap();
    bytes.resize(1_200_000, 0);
    let data = base64_encode(&bytes);
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().canonicalize().unwrap();
    let mut client = Client::launch(&cwd, None).await;
    let id = client.open(&cwd).await;
    let name = "08 · Add a machine (before 03).png";
    client
        .send(
            json!(2),
            "session/prompt",
            json!({"sessionId":id,"prompt":[
                {"type":"text","text":"See "},
                {"type":"image","mimeType":"image/png","data":data,
                 "_meta":{"io.github.pigitdev.snout/attachmentName":name}}
            ]}),
        )
        .await;
    assert_eq!(
        client.collect_until(2).await.1["result"]["stopReason"],
        "end_turn"
    );
    client.shutdown().await;

    let mut client = Client::launch(&cwd, None).await;
    client
        .send(json!(3), "session/load", json!({"sessionId":id,"cwd":cwd}))
        .await;
    let (updates, response) = client.collect_until(3).await;
    assert!(response["result"].is_object(), "{response}");
    let image = updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .find(|update| update["content"]["type"] == "image")
        .expect("the image is replayed");
    assert_eq!(image["content"]["data"], data);
    assert_eq!(
        image["_meta"]["io.github.pigitdev.snout/attachmentName"],
        name
    );
    client.shutdown().await;
}

#[tokio::test]
async fn native_file_and_embedded_context_replay_and_reject_outside_workspace() {
    let work = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let cwd = work.path().canonicalize().unwrap();
    let outside_file = outside.path().canonicalize().unwrap().join("outside.txt");
    std::fs::write(&outside_file, "outside file").unwrap();
    let file = cwd.join("included file.txt");
    std::fs::write(&file, "workspace file body").unwrap();
    std::fs::write(cwd.join(".env"), "ignored fixture").unwrap();
    std::fs::write(cwd.join("big.txt"), "x".repeat(64 * 1024 + 1)).unwrap();
    let uri = |path: &Path| url::Url::from_file_path(path).unwrap().to_string();
    let mut client = Client::launch(&cwd, None).await;
    let id = client.open(&cwd).await;
    let mut rejected = vec![
        json!({"type":"resource_link", "uri":uri(&outside_file), "name":"outside"}),
        json!({"type":"resource_link", "uri":uri(&cwd.join(".env")), "name":"secret"}),
        json!({"type":"resource_link", "uri":"https://example.test/distant.txt", "name":"remote"}),
        json!({"type":"resource", "resource":{"uri":uri(&outside_file),"text":"out-of-scope text"}}),
        json!({"type":"resource", "resource":{"uri":"memory://context/input","mimeType":"application/octet-stream","text":"bad media"}}),
    ];
    #[cfg(unix)]
    {
        let link = cwd.join("link.txt");
        std::os::unix::fs::symlink(&outside_file, &link).unwrap();
        rejected.push(json!({"type":"resource_link", "uri":uri(&link), "name":"symlink"}));
    }
    for block in rejected.drain(..) {
        client
            .send(
                json!(2),
                "session/prompt",
                json!({"sessionId":id,"prompt":[block]}),
            )
            .await;
        assert_eq!(client.read().await["error"]["code"], -32602);
    }

    client.send(json!(3),"session/prompt",json!({"sessionId":id,"prompt":[
        {"type":"text","text":"Work on included context"},
        {"type":"resource_link","uri":uri(&file),"name":"included"},
        // Larger than the old 64 KB cap, which is gone.
        {"type":"resource_link","uri":uri(&cwd.join("big.txt")),"name":"large"},
        {"type":"resource","resource":{"uri":uri(&cwd.join("unsaved.txt")),"mimeType":"text/plain","text":"unsaved buffer body"}}
    ]})).await;
    assert_eq!(
        client.collect_until(3).await.1["result"]["stopReason"],
        "end_turn"
    );

    let run = snout()
        .arg("run")
        .args(["--thread-id", &id, "--file", "included file.txt", "--path"])
        .arg(&cwd)
        .arg("headless context")
        .output()
        .await
        .unwrap();
    assert!(run.status.success());
    client
        .send(json!(4), "session/load", json!({"sessionId":id,"cwd":cwd}))
        .await;
    let (updates, loaded) = client.collect_until(4).await;
    assert!(loaded["result"]["configOptions"].is_array());
    let users: Vec<_> = updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "user_message_chunk")
        .map(|update| update["content"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(users.len(), 2);
    assert!(users[0].contains("workspace file body"));
    assert!(users[0].contains("unsaved buffer body"));
    assert!(users[1].contains("headless context") && users[1].contains("workspace file body"));
    client.shutdown().await;
}

const PLAN_DRAFT_STATUS: &str = snout_agent::plan::PLAN_DRAFT_STATUS_EVENT;

/// Read frames until the answer to `id`, keeping plan draft statuses and
/// leaving out other notifications.
async fn statuses_until(client: &mut Client, id: i64) -> (Vec<Value>, Value) {
    let mut statuses = Vec::new();
    loop {
        let message = client.read().await;
        if message["id"] == id {
            return (statuses, message);
        }
        if message["method"] == PLAN_DRAFT_STATUS {
            statuses.push(message["params"].clone());
        }
    }
}

/// Read plan draft statuses until one in `state`.
async fn status_in(client: &mut Client, state: &str) -> Vec<Value> {
    let mut statuses = Vec::new();
    loop {
        let message = client.read().await;
        if message["method"] == PLAN_DRAFT_STATUS {
            let done = message["params"]["state"] == state;
            statuses.push(message["params"].clone());
            if done {
                return statuses;
            }
        }
    }
}

#[tokio::test]
async fn a_plan_draft_is_part_of_its_session_and_waits_there_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut client = Client::launch(&cwd, None).await;
    let id = client.open(&cwd).await;

    // Snout names the draft at once and drafts on its own. The mock model
    // never answers with a plan, so this draft fails.
    client
        .send(
            json!(2),
            snout_agent::plan::PLAN_DRAFT_REQUEST,
            json!({"sessionId":id, "prompt":"Stacked reviews"}),
        )
        .await;
    let (_, response) = statuses_until(&mut client, 2).await;
    let draft = response["result"]["draftId"].as_str().unwrap().to_owned();
    assert_eq!(response["result"]["sessionId"], id);
    assert_eq!(response["result"]["state"], "drafting");
    let statuses = status_in(&mut client, "failed").await;
    let states: Vec<_> = statuses.iter().map(|status| &status["state"]).collect();
    assert_eq!(states, ["drafting", "failed"]);
    assert_eq!(statuses[1]["draftId"], draft.as_str());

    // The draft's thread is not a session of its own.
    client.send(json!(3), "session/list", json!({})).await;
    let (_, listed) = statuses_until(&mut client, 3).await;
    let listed: Vec<_> = listed["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["sessionId"].clone())
        .collect();
    assert_eq!(listed, [json!(id)]);
    client.shutdown().await;
    let entries = session_command(&cwd, None, &["list"]).await;
    assert_eq!(entries.as_array().unwrap().len(), 1);

    // After a restart, the session shows the draft where it was asked for,
    // then tells its client the draft is waiting to run again.
    let mut restarted = Client::launch(&cwd, None).await;
    restarted
        .send(
            json!(4),
            "session/load",
            json!({"sessionId":id, "cwd":cwd, "mcpServers":[]}),
        )
        .await;
    let (replayed, response) = statuses_until(&mut restarted, 4).await;
    assert!(response["result"]["configOptions"].is_array());
    let replayed: Vec<_> = replayed
        .iter()
        .map(|status| {
            assert_eq!(status["replayed"], true);
            assert_eq!(status["draftId"], draft.as_str());
            status["state"].as_str().unwrap()
        })
        .collect();
    assert_eq!(replayed, ["started", "failed"]);
    assert_eq!(replayed_prompt(&cwd, &id).await, "Stacked reviews");
    let waiting = status_in(&mut restarted, "failed").await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0]["draftId"], draft.as_str());
    assert!(waiting[0].get("replayed").is_none());

    restarted
        .send(
            json!(5),
            snout_agent::plan::PLAN_DRAFT_DISMISS_REQUEST,
            json!({"sessionId":id, "draftId":draft}),
        )
        .await;
    let (_, dismissed) = statuses_until(&mut restarted, 5).await;
    assert_eq!(dismissed["result"]["draftId"], draft.as_str());
    restarted.shutdown().await;
    let saved = cwd.join(".agenkitty/sessions/plan-drafts");
    let left: Vec<_> = std::fs::read_dir(&saved)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// The prompt the session's log keeps for its plan draft.
async fn replayed_prompt(cwd: &Path, id: &str) -> String {
    let export = session_command(cwd, None, &["export", id]).await;
    export["events"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|event| event["payload"]["plan_draft"]["prompt"].as_str())
        .expect("the session's log marks the draft's start")
        .to_owned()
}

/// A model that commits and pushes with `ship`, and finds nothing when it
/// reviews.
#[cfg(unix)]
async fn shipping_model() -> wiremock::MockServer {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let messages = body["messages"].as_array().unwrap();
            let shipping = messages
                .iter()
                .any(|message| message["content"].to_string().contains("Ship it"));
            let done = messages
                .iter()
                .filter(|message| message["role"] == "tool")
                .count();
            let call = |arguments: Value| {
                json!({"tool_calls":[{"index":0,"id":format!("ship-{done}"),"type":"function",
                    "function":{"name":"ship","arguments":arguments.to_string()}}]})
            };
            let delta = match done {
                _ if !shipping => json!({"content": "[]"}),
                0 => call(json!({"action":"commit","title":"Add a file","body":"Why.",
                    "branch":"fix/file","files":["new.txt"]})),
                1 => call(json!({"action":"push","seal":"made up"})),
                _ => json!({"content": "Shipped."}),
            };
            let event = json!({"choices":[{"delta":delta}]});
            ResponseTemplate::new(200).set_body_raw(
                format!("data: {event}\n\ndata: [DONE]\n\n"),
                "text/event-stream",
            )
        })
        .mount(&server)
        .await;
    server
}

#[cfg(unix)]
#[tokio::test]
async fn a_push_asks_even_in_auto_and_is_then_reviewed_and_watched() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let cwd = root.join("repo");
    std::fs::create_dir(&cwd).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    git(&cwd, &["init", "-q", "-b", "main"]);
    git(&cwd, &["config", "user.name", "Test"]);
    git(&cwd, &["config", "user.email", "test@example.invalid"]);
    git(&cwd, &["config", "commit.gpgsign", "false"]);
    git(&cwd, &["remote", "add", "origin", "../remote.git"]);
    git(&cwd, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(&cwd, &["push", "-q", "origin", "main"]);
    std::fs::write(cwd.join("new.txt"), "new\n").unwrap();

    let server = shipping_model().await;
    // The machine's own `gh`, and its login, stay out of it.
    let programs = root.join("bin");
    std::fs::create_dir(&programs).unwrap();
    std::fs::write(programs.join("gh"), "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(
        programs.join("gh"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let mut path = vec![programs];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut command = snout();
    command
        .arg("acp")
        .args(["--provider", "gemini", "--tools", "fs.read,ship"])
        .args(["--tool-profile", "auto"])
        .env("PATH", std::env::join_paths(path).unwrap())
        .env("GEMINI_API_KEY", "fixture-key")
        .env("GEMINI_MODEL", "gemini-4-hydrogen")
        .env("GEMINI_BASE_URL", format!("{}/v1beta/openai", server.uri()))
        .current_dir(&cwd);
    let mut client = Client::launch_command(command, TIMEOUT).await;
    let id = client.open(&cwd).await;
    client
        .send(
            json!(2),
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"Ship it"}]}),
        )
        .await;
    let mut asked = Vec::new();
    let mut answered = false;
    let mut ship = Value::Null;
    while !answered || ship["reader"].is_null() {
        let message = client.read().await;
        if message["id"] == 2 {
            assert_eq!(message["result"]["stopReason"], "end_turn", "{message}");
            answered = true;
        } else if message["method"] == "session/request_permission" {
            // Nothing is out before the person says so.
            assert_eq!(git(&root.join("remote.git"), &["branch"]), "* main");
            asked.push(message["params"].clone());
            let mut frame = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":message["id"],
                "result":{"outcome":{"outcome":"selected","optionId":"allow-once"}}}))
            .unwrap();
            frame.push(b'\n');
            client.input.write_all(&frame).await.unwrap();
        } else if message["method"] == "_snout/ship/status" {
            ship = message["params"].clone();
            assert_ne!(ship["state"], "failed", "{ship}");
        }
    }
    assert_eq!(asked.len(), 1, "{asked:?}");
    let input = &asked[0]["toolCall"]["rawInput"];
    assert_eq!(input["branch"], "fix/file");
    assert!(input.get("seal").is_none(), "{input}");
    let options = asked[0]["options"].as_array().unwrap();
    assert!(
        options
            .iter()
            .all(|option| option["kind"] != "allow_always")
    );

    assert_eq!(
        git(&root.join("remote.git"), &["show", "fix/file:new.txt"]),
        "new"
    );
    assert_eq!(ship["branch"], "fix/file");
    assert_eq!(ship["base"], "main");

    let ask = json!({"sessionId": id, "id": ship["id"]});
    client.send(json!(3), "_snout/ship/diff", ask.clone()).await;
    client.send(json!(4), "_snout/ship/stop", ask).await;
    let mut diff = Value::Null;
    while ship["state"] != "stopped" || diff.is_null() {
        let message = client.read().await;
        if message["id"] == 3 {
            diff = message["result"]["diff"].clone();
        } else if message["method"] == "_snout/ship/status" {
            ship = message["params"].clone();
        }
    }
    assert!(diff.as_str().unwrap().contains("+new"), "{diff}");
}
