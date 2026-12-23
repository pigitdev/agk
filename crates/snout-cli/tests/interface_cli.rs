#![cfg(not(target_arch = "wasm32"))]

use std::process::{Command, Stdio};

use rmcp::{ClientHandler, ServiceExt, model::CallToolRequestParams};
use serde_json::Value;

fn snout() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_snout"));
    command
        .env(
            "SNOUT_CACHE_DIR",
            std::env::temp_dir().join("snout-interface-cli-cache"),
        )
        // Sessions opened here go on this list, not the developer's.
        .env(
            "SNOUT_CONFIG_DIR",
            std::env::temp_dir().join("snout-interface-cli-config"),
        )
        .env("SNOUT_MODELS_DEV", "0");
    command
}

#[test]
fn version_prints_the_package_version() {
    let output = snout().arg("--version").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!("snout {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn a_noninteractive_launch_prints_help_without_reading_the_default() {
    let config = tempfile::tempdir().unwrap();
    std::fs::write(config.path().join("launch-mode"), "mcp\n").unwrap();
    let output = snout()
        .env("SNOUT_CONFIG_DIR", config.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains("Usage: snout"));
    assert!(output.contains("launcher"));
}

#[tokio::test]
async fn mcp_lists_models_and_only_sessions_in_its_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let sessions = tempfile::tempdir().unwrap();
    let open_session = |path: &std::path::Path| {
        let output = snout()
            .args(["run", "--path"])
            .arg(path)
            .arg("--session-root")
            .arg(sessions.path())
            .args(["--format", "stream-jsonl", "Write a greeting"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Snout could not open a fixture session"
        );
        let event: Value =
            serde_json::from_slice(output.stdout.split(|&byte| byte == b'\n').next().unwrap())
                .unwrap();
        event["thread_id"].as_str().unwrap().to_owned()
    };
    let expected_session = open_session(workspace.path());
    open_session(other.path());

    let discovery = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::path("/v1beta/models"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"models":[{
                "name": "models/gemini-3.8-pro",
                "supportedGenerationMethods": ["generateContent"],
            }]}),
        ))
        .mount(&discovery)
        .await;
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_snout"))
        .args(["mcp", "--path"])
        .arg(workspace.path())
        .arg("--session-root")
        .arg(sessions.path())
        .args(["--provider", "gemini", "--allow-model", "gemini-3.8-flash"])
        .env("SNOUT_CACHE_DIR", sessions.path().join("model-cache"))
        // With no model chosen, the default comes from the served list, not
        // from the models the developer last used.
        .env("SNOUT_CONFIG_DIR", sessions.path().join("config"))
        .env("SNOUT_MODELS_DEV", "0")
        .env_remove("GEMINI_MODEL")
        .env(
            "GEMINI_BASE_URL",
            format!("{}/v1beta/openai", discovery.uri()),
        )
        .env("GEMINI_API_KEY", "fixture-mcp-discovery")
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
        .call_tool(CallToolRequestParams::new("snout_models"))
        .await
        .unwrap();
    let models = models.structured_content.unwrap();
    assert_eq!(models["models"][0]["id"], "gemini/gemini-3.8-pro");
    assert_eq!(models["models"][1]["id"], "gemini/gemini-3.8-flash");
    let sessions = client
        .call_tool(CallToolRequestParams::new("snout_sessions"))
        .await
        .unwrap();
    assert_eq!(
        sessions.structured_content.unwrap()["session_ids"],
        serde_json::json!([expected_session])
    );
    client.cancel().await.unwrap();
    assert!(child.wait().await.unwrap().success());
}

#[tokio::test]
async fn openai_and_openrouter_use_their_own_environment_credentials_and_model_ids() {
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let workspace = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    for (provider, prefix, model) in [
        ("openai", "OPENAI", "gpt-5-mini"),
        ("openrouter", "OPENROUTER", "openai/gpt-5-mini"),
    ] {
        let key = format!("{provider}-fixture-key");
        let route = format!("/{provider}/chat/completions");
        let models = if provider == "openrouter" {
            json!({"data":[{"id":model,"supported_parameters":["reasoning","tools"]}]})
        } else {
            json!({"data":[{"id":model}]})
        };
        Mock::given(method("GET"))
            .and(path(format!("/{provider}/models")))
            .and(header("Authorization", format!("Bearer {key}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(models))
            .mount(&server)
            .await;
        let (effort, expected) = if provider == "openrouter" {
            (
                "medium",
                json!({"model": model, "reasoning_effort": "medium"}),
            )
        } else {
            ("off", json!({"model": model}))
        };
        Mock::given(method("POST"))
            .and(path(route))
            .and(header("Authorization", format!("Bearer {key}").as_str()))
            .and(body_partial_json(expected))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "data: {\"choices\":[{\"delta\":{\"content\":\"wire fixture matched\"}}]}\n\ndata: [DONE]\n\n",
                "text/event-stream",
            ))
            .expect(1)
            .mount(&server)
            .await;
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_snout"))
            .args(["run", "--provider", provider, "--effort", effort, "--path"])
            .arg(workspace.path())
            .args(["--format", "stream-jsonl", "Test the fixture"])
            .env_clear()
            .env("SNOUT_CACHE_DIR", cache.path())
            .env("SNOUT_MODELS_DEV", "0")
            .env(format!("{prefix}_API_KEY"), &key)
            .env(
                format!("{prefix}_BASE_URL"),
                format!("{}/{provider}", server.uri()),
            )
            .output()
            .await
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(!stdout.contains(&key) && !stderr.contains(&key));
        assert!(
            output.status.success(),
            "Provider {provider} fixture failed. stdout={stdout} stderr={stderr}"
        );
        assert!(stdout.contains("wire fixture matched"));
    }
}
