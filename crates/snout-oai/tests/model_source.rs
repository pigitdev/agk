#![cfg(not(target_arch = "wasm32"))]

use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde_json::json;
use snout::server::{ModelRegistry, ModelSource, SecretString};
use snout_oai::GeminiModelSource;
use tracing_subscriber::{filter::LevelFilter, util::SubscriberInitExt};

#[derive(Clone)]
struct Fixture {
    mode: Arc<AtomicU8>,
    key: String,
}

async fn models(
    State(fixture): State<Fixture>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    assert!(
        headers
            .get("x-goog-api-key")
            .is_some_and(|value| value.to_str().ok() == Some(fixture.key.as_str()))
    );
    assert!(!headers.contains_key("authorization"));
    assert!(!uri.to_string().contains(&fixture.key));
    match fixture.mode.load(Ordering::Relaxed) {
        1 => return (StatusCode::UNAUTHORIZED, fixture.key).into_response(),
        2 => return (StatusCode::INTERNAL_SERVER_ERROR, fixture.key).into_response(),
        3 => return " ".repeat(9 * 1024 * 1024).into_response(),
        4 => tokio::time::sleep(Duration::from_secs(15)).await,
        _ => {}
    }
    let body = if uri
        .query()
        .is_some_and(|query| query.contains("pageToken=next"))
    {
        json!({"models":[{"name":"models/embed","supportedGenerationMethods":["embedContent"]}]})
    } else {
        json!({"nextPageToken":"next","models":[{"name":"models/custom-flash","displayName":"Flash fixture",
            "inputTokenLimit":900_000,"outputTokenLimit":30_000,
            "supportedGenerationMethods":["generateContent"],"thinking":true,"unknown":"ignored"}]})
    };
    Json(body).into_response()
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
async fn gemini_uses_native_paged_discovery_and_preserves_known_data() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let output = captured.clone();
    let _trace_guard = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::TRACE)
        .with_ansi(false)
        .with_writer(move || Writer(output.clone()))
        .finish()
        .set_default();
    let key = format!("fixture-gemini-{}", std::process::id());
    let mode = Arc::new(AtomicU8::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1beta/openai", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1beta/models", get(models))
        .with_state(Fixture {
            mode: mode.clone(),
            key: key.clone(),
        });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let source = Arc::new(
        GeminiModelSource::with_base_url(&base, SecretString::new(&key))
            .and_then(|source| source.with_timeouts(Duration::from_secs(5), Duration::from_secs(1)))
            .unwrap(),
    );
    let registry = ModelRegistry::builder()
        .model_source(source.clone())
        .build();
    let report = registry.refresh().await;
    assert!(report.failures.is_empty());
    assert_eq!(report.model_count, 2);
    let id = "gemini/custom-flash".into();
    let found = registry.lookup(&id).unwrap();
    assert_eq!(found.display_name.as_deref(), Some("Flash fixture"));
    assert_eq!(found.context_window, Some(900_000));
    assert_eq!(found.max_output, Some(30_000));
    assert_eq!(found.reasoning, Some(true));
    assert_eq!(found.thinking_style, None);
    assert_eq!(found.chat, Some(true));
    assert_eq!(found.vision, None);
    let embed = registry.lookup(&"gemini/embed".into()).unwrap();
    assert_eq!(embed.chat, Some(false));
    assert_eq!(embed.reasoning, None);

    for code in [1, 2, 3, 4] {
        mode.store(code, Ordering::Relaxed);
        assert_eq!(registry.refresh().await.failures.len(), 1);
        assert_eq!(registry.lookup(&id).unwrap(), found);
    }
    mode.store(1, Ordering::Relaxed);
    let failure = source.list().await.unwrap_err();
    assert!(failure.to_string().contains("401"));
    assert!(!format!("{failure:?}").contains(&key));
    assert!(!String::from_utf8_lossy(&captured.lock().unwrap()).contains(&key));
    server.abort();
}
