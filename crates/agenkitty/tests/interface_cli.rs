#![cfg(not(target_arch = "wasm32"))]

use std::process::{Command, Stdio};

use rmcp::{ClientHandler, ServiceExt, model::CallToolRequestParams};
use serde_json::Value;

fn agk() -> Command {
    Command::new(env!("CARGO_BIN_EXE_agk"))
}

#[test]
fn a_noninteractive_launch_prints_help_without_reading_the_default() {
    let config = tempfile::tempdir().unwrap();
    std::fs::write(config.path().join("launch-mode"), "mcp\n").unwrap();
    let output = agk()
        .env("AGK_CONFIG_DIR", config.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains("Usage: agk"));
    assert!(output.contains("launcher"));
}

#[tokio::test]
async fn mcp_lists_models_and_only_sessions_in_its_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let sessions = tempfile::tempdir().unwrap();
    let open_session = |path: &std::path::Path| {
        let output = agk()
            .args(["run", "--path"])
            .arg(path)
            .arg("--session-root")
            .arg(sessions.path())
            .args(["--format", "stream-jsonl", "Write a greeting"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "AGK could not open a fixture session"
        );
        let event: Value =
            serde_json::from_slice(output.stdout.split(|&byte| byte == b'\n').next().unwrap())
                .unwrap();
        event["thread_id"].as_str().unwrap().to_owned()
    };
    let expected_session = open_session(workspace.path());
    open_session(other.path());

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_agk"))
        .args(["mcp", "--path"])
        .arg(workspace.path())
        .arg("--session-root")
        .arg(sessions.path())
        .args(["--provider", "gemini", "--allow-model", "gemini-3.8-flash"])
        .env_remove("GEMINI_MODEL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    struct TestClient;
    impl ClientHandler for TestClient {}

    let (reader, writer) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let client = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        TestClient.serve((reader, writer)),
    )
    .await
    .unwrap()
    .unwrap();
    let tools = client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 2);
    let models = client
        .call_tool(CallToolRequestParams::new("agk_models"))
        .await
        .unwrap();
    assert_eq!(
        models.structured_content.unwrap()["models"][1]["id"],
        "gemini/gemini-3.8-flash"
    );
    let sessions = client
        .call_tool(CallToolRequestParams::new("agk_sessions"))
        .await
        .unwrap();
    assert_eq!(
        sessions.structured_content.unwrap()["session_ids"],
        serde_json::json!([expected_session])
    );
    client.cancel().await.unwrap();
    assert!(child.wait().await.unwrap().success());
}
