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
}

impl Client {
    async fn launch() -> Self {
        let mut process = Command::new(AGK)
            .arg("acp")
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
        let line = tokio::time::timeout(TIMEOUT, self.output.next_line())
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
            tokio::time::timeout(TIMEOUT, self.process.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[tokio::test]
async fn native_acp_and_headless_cli_share_a_durable_thread() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut client = Client::launch().await;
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
    client.shutdown().await;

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

    let mut restarted = Client::launch().await;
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

#[tokio::test]
async fn invalid_requests_do_not_create_or_replace_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut client = Client::launch().await;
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
