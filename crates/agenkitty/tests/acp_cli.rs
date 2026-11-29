#![cfg(not(target_arch = "wasm32"))]

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const AGK: &str = env!("CARGO_BIN_EXE_agk");
const TIMEOUT: Duration = Duration::from_secs(10);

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
        let mut command = Command::new(AGK);
        command.arg("acp").args(args).current_dir(cwd);
        if let Some(session_root) = session_root {
            command.arg("--session-root").arg(session_root);
        }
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
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            )
            .await;
        let response = client.read().await;
        assert_eq!(response["id"], "init");
        assert_eq!(response["result"]["protocolVersion"], 1);
        assert_eq!(response["result"]["agentCapabilities"]["loadSession"], true);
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
            assert_eq!(message["method"], "session/update");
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
    let provider = std::env::var("AGK_LIVE_PROVIDER")
        .expect("select qwen or anthropic with AGK_LIVE_PROVIDER");
    assert!(matches!(provider.as_str(), "qwen" | "anthropic"));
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

    let mut command = Command::new(AGK);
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
    assert_eq!(answer, "hello from agenkitty mock");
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

    let run = Command::new(AGK)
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

    let mut restarted = Client::launch(&cwd, None).await;
    restarted.send(json!(8), "session/list", json!({})).await;
    assert_eq!(
        restarted.read().await["result"]["sessions"],
        json!([{"sessionId":id,"cwd":cwd}])
    );
    restarted
        .send(
            json!(3),
            "session/load",
            json!({"sessionId":id, "cwd":cwd, "mcpServers":[]}),
        )
        .await;
    let (history, response) = restarted.collect_until(3).await;
    assert_eq!(response["result"], json!({}));
    let messages: Vec<_> = history
        .iter()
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
            ("agent_message_chunk", "hello from agenkitty mock"),
            ("user_message_chunk", "second headless turn"),
            ("agent_message_chunk", "hello from agenkitty mock"),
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
    assert!(history.is_empty(), "resume must not replay the transcript");
    assert_eq!(response["result"], json!({}));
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
    let mut command = Command::new(AGK);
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
        let result = Command::new(AGK)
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
    let run = Command::new(AGK)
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

    let missing = Command::new(AGK)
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
