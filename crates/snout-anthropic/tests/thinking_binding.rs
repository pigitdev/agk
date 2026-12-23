#![cfg(not(target_arch = "wasm32"))]

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use futures::StreamExt;
use serde_json::{Value, json};
use snout::server::{GenerateRequest, Provider, ProviderContext};
use snout_anthropic::{AnthropicProvider, PrefixMismatch};
use snout_core::{Content, ContentPart, MediaPart, Message, ThinkingLevel};

type Captures = Arc<Mutex<Vec<(HeaderMap, Value)>>>;

async fn fake(
    State(captures): State<Captures>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    captures.lock().unwrap().push((headers, body.clone()));
    let prompt = body["messages"][0]["content"][0]["text"].as_str().unwrap();
    if prompt == "mismatch" || prompt == "other error" {
        let detail = if prompt == "mismatch" {
            "private data: block is bound to a different conversation"
        } else {
            "private data: invalid parameter"
        };
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": {"type": "invalid_request_error", "message": detail}
            })),
        )
            .into_response();
    }
    let transformations = json!([
        {"type":"thinking_dropped", "reason":"prefix_binding_mismatch", "path":"messages.1.content.0", "content":"private data"},
        {"type":"thinking_mismatch_allowed", "reason":"prefix_binding_mismatch", "path":"messages.3.content.2"},
        {"type":"future_transform", "reason":"prefix_binding_mismatch", "path":"messages.9.content.0"},
        {"type":"thinking_dropped", "reason":"future_reason", "path":"messages.10.content.0"},
        {"type":"thinking_dropped", "reason":"prefix_binding_mismatch", "path":"private data"},
        false
    ]);
    if body["stream"] == true {
        let events = [
            json!({"type":"message_start", "message":{"input_transformations":transformations}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
            json!({"type":"message_stop"}),
        ];
        let stream: String = events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect();
        return ([("content-type", "text/event-stream")], stream).into_response();
    }
    Json(json!({"content":[{"type":"text","text":"ok"}], "input_transformations":transformations}))
        .into_response()
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn binding_media_transformations_and_safe_errors() {
    let logs = Logs::default();
    let writer = logs.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    )
    .unwrap();
    let captures = Captures::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/messages", post(fake))
        .with_state(captures.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let default = AnthropicProvider::new("anthropic", "fake-key").with_base_url(url);
    let bound = default
        .clone()
        .with_thinking_block_binding(PrefixMismatch::DropBlock);
    let cx = ProviderContext::default();
    // What the model list says of each model: the request shape comes from it.
    let info = |model: &str| {
        use snout::server::ThinkingStyle::{Adaptive, Budget};
        let (reasoning, style, can_disable) = match model {
            "claude-opus-5-5" => (true, Some(Adaptive), Some(false)),
            "claude-opus-4-6" => (true, Some(Adaptive), Some(true)),
            "claude-opus-4-5" => (true, Some(Budget), Some(true)),
            _ => (false, None, None),
        };
        snout::server::ModelInfo {
            reasoning: Some(reasoning),
            thinking_style: style,
            thinking_can_disable: can_disable,
            ..snout::server::ModelInfo::new(format!("anthropic/{model}"))
        }
    };
    let request = |model: &str, prompt: &str, thinking| GenerateRequest {
        model: format!("anthropic/{model}").into(),
        model_info: Some(std::sync::Arc::new(info(model).into())),
        thinking,
        messages: vec![Message::user(prompt)],
        ..GenerateRequest::default()
    };

    let media = |media_type: &str, url: Option<&str>| {
        ContentPart::Media(MediaPart {
            media_type: media_type.into(),
            url: url.map(str::to_owned),
            data_base64: url.is_none().then(|| "AAAA".into()),
            name: None,
        })
    };
    let mut adaptive = request("claude-opus-5-5", "hello", ThinkingLevel::Off);
    adaptive.messages[0].content = Content::from_parts(vec![
        ContentPart::text("hello"),
        media("application/pdf", None),
        media("application/pdf", Some("https://example.test/price.pdf")),
        media("image/png", None),
    ]);
    bound.generate(adaptive.clone(), &cx).await.unwrap();
    let chunks = bound
        .generate_stream(adaptive.clone(), &cx)
        .collect::<Vec<_>>()
        .await;
    assert!(chunks.iter().all(Result::is_ok));
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for field in [
        "thinking_dropped",
        "thinking_mismatch_allowed",
        "prefix_binding_mismatch",
        "messages.1.content.0",
        "messages.3.content.2",
    ] {
        assert_eq!(
            text.matches(field).count(),
            if field == "prefix_binding_mismatch" {
                4
            } else {
                2
            },
            "{field}"
        );
    }
    for field in [
        "future_transform",
        "future_reason",
        "messages.9",
        "messages.10",
        "private data",
    ] {
        assert!(!text.contains(field), "{field}");
    }

    default.generate(adaptive, &cx).await.unwrap();
    bound
        .generate(request("claude-opus-4-5", "hello", ThinkingLevel::Low), &cx)
        .await
        .unwrap();
    bound
        .generate(
            request("claude-3-haiku-20240307", "hello", ThinkingLevel::Low),
            &cx,
        )
        .await
        .unwrap();
    default
        .clone()
        .with_thinking_block_binding(PrefixMismatch::Error)
        .generate(request("claude-opus-4-6", "hello", ThinkingLevel::Low), &cx)
        .await
        .unwrap();
    for (prompt, hint) in [
        (
            "mismatch",
            " (a saved reasoning block no longer matches this conversation)",
        ),
        ("other error", ""),
    ] {
        let error = bound
            .generate(request("claude-opus-5-5", prompt, ThinkingLevel::Off), &cx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.ends_with(&format!(
            "Anthropic API error 400 (type=invalid_request_error){hint}"
        )));
        assert!(!error.contains("private data"));
    }
    // A model that can turn thinking off is told to, with no binding beta.
    bound
        .generate(request("claude-opus-4-6", "hello", ThinkingLevel::Off), &cx)
        .await
        .unwrap();
    let calls = captures.lock().unwrap();
    for (headers, body) in &calls[..2] {
        assert_eq!(
            headers["anthropic-beta"],
            "thinking-binding-controls-2026-08-01"
        );
        assert_eq!(
            body["thinking"],
            json!({"type":"adaptive","block_binding":{"prefix_mismatch_behavior":"drop_block"}})
        );
        assert_eq!(
            body["messages"][0]["content"],
            json!([
                {"type":"text","text":"hello"},
                {"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"AAAA"}},
                {"type":"document","source":{"type":"url","url":"https://example.test/price.pdf"}},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}
            ])
        );
    }
    for (headers, body) in &calls[2..5] {
        assert!(!headers.contains_key("anthropic-beta"));
        assert!(body["thinking"].get("block_binding").is_none());
    }
    assert!(calls[2].1.get("thinking").is_none());
    assert_eq!(calls[3].1["thinking"]["type"], "enabled");
    assert!(calls[4].1.get("thinking").is_none());
    assert_eq!(
        calls[5].1["thinking"]["block_binding"]["prefix_mismatch_behavior"],
        "error"
    );
    assert!(!calls[8].0.contains_key("anthropic-beta"));
    assert_eq!(calls[8].1["thinking"], json!({"type":"disabled"}));
    server.abort();
}
