#![cfg(not(target_arch = "wasm32"))]

use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{
    Json, Router,
    routing::{get, post},
};
use serde_json::{Value, json};
use snout::server::{Agenkit, ModelRegistry, ModelSource, ThinkingStyle};
use snout_anthropic::AnthropicProvider;
use snout_core::ThinkingLevel;

#[derive(Clone)]
struct Fixture {
    mode: Arc<AtomicU8>,
    key: String,
}

fn entry() -> Value {
    // Same fields and capability leaves as the Anthropic Models API reference.
    json!({
        "id":"moon-model", "type":"model", "created_at":"2026-09-21T00:00:00Z",
        "display_name":"Fixture Moon", "lifecycle":"active", "line":"opus",
        "max_input_tokens":250_000, "max_tokens":24_000,
        "capabilities":{
            "image_input":{"supported":true}, "pdf_input":{"supported":false},
            "structured_outputs":{"supported":true},
            "thinking":{"supported":true,"types":{"adaptive":{"supported":true},
                "enabled":{"supported":false},"disabled":{"supported":false}}},
            "effort":{"supported":true,"high":{"supported":true},"xhigh":{"supported":false}},
            "server_tools":{"web_search":{"supported":true}},
            "future_capability":{"supported":true}
        },
        "future_field":123
    })
}

fn check_auth(headers: &HeaderMap, uri: &axum::http::Uri, fixture: &Fixture) {
    assert!(
        headers
            .get("x-api-key")
            .is_some_and(|value| value.to_str().ok() == Some(fixture.key.as_str()))
    );
    assert!(headers.get("anthropic-version").is_some());
    assert!(!uri.to_string().contains(&fixture.key));
}

async fn models(
    State(fixture): State<Fixture>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    check_auth(&headers, &uri, &fixture);
    match fixture.mode.load(Ordering::Relaxed) {
        1 => return (StatusCode::UNAUTHORIZED, fixture.key).into_response(),
        2 => return (StatusCode::INTERNAL_SERVER_ERROR, fixture.key).into_response(),
        3 => return " ".repeat(9 * 1024 * 1024).into_response(),
        4 => tokio::time::sleep(Duration::from_secs(15)).await,
        _ => {}
    }
    if uri.path() == "/v1/models/moon-model" {
        return Json(entry()).into_response();
    }
    let body = if uri
        .query()
        .is_some_and(|query| query.contains("after_id=moon-model"))
    {
        json!({"data":[{"id":"older-model","created_at":"2025-01-01T00:00:00Z"}],"has_more":false})
    } else {
        json!({"data":[entry()],"has_more":true,"last_id":"moon-model"})
    };
    Json(body).into_response()
}

async fn messages(
    State(fixture): State<Fixture>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    check_auth(&headers, &uri, &fixture);
    assert_eq!(body["model"], "moon-model");
    assert_eq!(
        body["thinking"],
        json!({"type":"adaptive","display":"summarized"})
    );
    assert_eq!(body["output_config"]["effort"], "high");
    Json(json!({
        "content":[{"type":"text","text":"fixture"}],"stop_reason":"end_turn",
        "usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":17,
            "cache_read_input_tokens":7,"cache_creation":{"ephemeral_5m_input_tokens":10,
                "ephemeral_1h_input_tokens":7},"server_tool_use":{"web_search_requests":2}}
    }))
}

struct Writer(Arc<Mutex<Vec<u8>>>);
impl Write for Writer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(data)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn native_listing_drives_adaptive_thinking_and_keeps_good_data_on_failures() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let output = captured.clone();
    let _trace_guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Writer(output.clone()))
            .finish(),
    );
    let key = format!("fixture-anthropic-{}", std::process::id());
    let mode = Arc::new(AtomicU8::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/models", get(models))
        .route("/v1/models/moon-model", get(models))
        .route("/v1/messages", post(messages))
        .with_state(Fixture {
            mode: mode.clone(),
            key: key.clone(),
        });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let provider = AnthropicProvider::new("anthropic", &key).with_base_url(&base);
    let source = Arc::new(
        provider
            .model_source()
            .and_then(|source| source.with_timeouts(Duration::from_secs(5), Duration::from_secs(1)))
            .unwrap(),
    );
    let detail = source.get("moon-model").await.unwrap();
    assert_eq!(detail.display_name.as_deref(), Some("Fixture Moon"));
    assert_eq!(detail.family.as_deref(), Some("opus"));
    assert!(detail.created_at.is_some());
    assert_eq!(detail.context_window, Some(250_000));
    assert_eq!(detail.max_output, Some(24_000));
    assert_eq!(detail.vision, Some(true));
    assert_eq!(detail.pdf_input, Some(false));
    assert_eq!(detail.tools, None);
    assert_eq!(detail.structured_output, Some(true));
    assert_eq!(detail.reasoning, Some(true));
    assert_eq!(detail.thinking_style, Some(ThinkingStyle::Adaptive));
    assert_eq!(detail.thinking_can_disable, Some(false));
    assert_eq!(detail.effort_levels, Some(vec!["high".into()]));
    assert_eq!(detail.web_search, Some(true));

    // The generation request itself triggers a refresh for the missing model.
    let registry = Arc::new(
        ModelRegistry::builder()
            .model_source(source.clone())
            .build(),
    );
    let runtime = Agenkit::builder()
        .provider(provider)
        .model_registry(registry.clone())
        .default_model("anthropic/moon-model")
        .build()
        .unwrap();
    let (text, usage) = runtime
        .ai()
        .prompt("fixture")
        .thinking(ThinkingLevel::High)
        .generate_text_with_usage()
        .await
        .unwrap();
    assert_eq!(text, "fixture");
    let usage = usage.unwrap();
    assert_eq!(usage.cache_read_tokens, 7);
    assert_eq!(usage.cache_creation_tokens, 17);
    assert_eq!(usage.cache_write_5m_tokens(), 10);
    assert_eq!(usage.cache_write_1h_tokens, 7);
    assert_eq!(usage.web_search_requests, 2);
    assert_eq!(registry.all().len(), 2);

    let id = detail.id.clone();
    for code in [1, 2, 3, 4] {
        mode.store(code, Ordering::Relaxed);
        assert_eq!(registry.refresh().await.failures.len(), 1);
        assert_eq!(registry.lookup(&id).unwrap().info, detail);
    }
    mode.store(2, Ordering::Relaxed);
    let failure = source.list().await.unwrap_err();
    assert!(failure.to_string().contains("500"));
    assert!(!format!("{failure:?}").contains(&key));
    assert!(!String::from_utf8_lossy(&captured.lock().unwrap()).contains(&key));
    server.abort();
}
