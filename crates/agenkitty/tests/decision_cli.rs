#![cfg(not(target_arch = "wasm32"))]

use serde_json::{Value, json};
use tokio::process::Command;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn decide_uses_explicit_credentials_and_prints_the_normalized_result() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .and(header("x-goog-api-key", "fixture-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers":{"ready":{"type":"noul","noul":0.96,"confidence":0.96}},
            "usage":{"total_input_tokens":17,"total_output_tokens":0}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    let env_file = tmp.path().join("fixture.env");
    let input = tmp.path().join("decision.json");
    std::fs::write(&env_file, "GEMINI_API_KEY=fixture-key\n").unwrap();
    std::fs::write(
        &input,
        json!({
            "model":"gemini/gemini-decision-1",
            "input":[{"type":"text","text":"The fixture checks are green."}],
            "questions":[{"name":"ready","type":"predicate","instructions":"Did the checks pass?"}]
        })
        .to_string(),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_snout"))
        .args([
            "decide",
            "--endpoint",
            &format!("{}/v1beta/decisions", server.uri()),
            "--env-file",
        ])
        .arg(&env_file)
        .arg(&input)
        .env("GEMINI_API_KEY", "other-fixture-key")
        .env("SNOUT_CACHE_DIR", tmp.path().join("model-cache"))
        .env("SNOUT_MODELS_DEV", "0")
        .output()
        .await
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let decision: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        decision["answers"]["ready"],
        json!({
            "type":"predicate","probability":0.96,"confidence":0.96
        })
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains("fixture-key"));
}
