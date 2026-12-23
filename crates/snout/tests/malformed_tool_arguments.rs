#![cfg(not(target_arch = "wasm32"))]
//! A model sometimes sends tool arguments that are not valid JSON. The call
//! must never run, but the turn must not end either: the model is told what
//! was wrong and sends the call again.

mod common;

use common::block_on;
use serde::{Deserialize, Serialize};
use snout::server::{
    Agenkit, AgentConfig, AgentEvent, AgentSession, AiTool, AiToolContext, BoxFuture, BoxStream,
    GenerateRequest, GenerateResponse, Provider, ProviderCapabilities, ProviderContext,
    StreamChunk,
};
use snout_core::{AgenkitResult, ModelRef, ToolCall, ToolDescriptor};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio_stream::StreamExt;

#[derive(Deserialize, schemars::JsonSchema)]
struct Path {
    #[allow(dead_code)]
    path: String,
}

#[derive(Serialize, schemars::JsonSchema)]
struct Read {
    text: String,
}

/// Counts its runs, so the test sees that only the corrected call ran.
struct ReadFile(Arc<AtomicUsize>);

impl AiTool for ReadFile {
    const ID: &'static str = "read";
    type Input = Path;
    type Output = Read;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new("read", "Read a file")
    }

    fn call(&self, _input: Path, _ctx: AiToolContext) -> BoxFuture<'_, AgenkitResult<Read>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            Ok(Read {
                text: "contents".to_owned(),
            })
        })
    }
}

/// Sends a malformed call, then the same call with valid arguments, then an
/// answer. It keeps every request, so the test can read what the model saw.
struct Retries {
    requests: Mutex<Vec<GenerateRequest>>,
}

impl Provider for Retries {
    fn id(&self) -> &str {
        "anthropic"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: false,
            json_schema: true,
            tools: true,
        }
    }

    fn generate<'a>(
        &'a self,
        request: GenerateRequest,
        _cx: &'a ProviderContext,
    ) -> BoxFuture<'a, AgenkitResult<GenerateResponse>> {
        let turn = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request);
            requests.len()
        };
        Box::pin(async move {
            Ok(match turn {
                1 => GenerateResponse {
                    tool_calls: vec![ToolCall::malformed(
                        "call-1",
                        "read",
                        "trailing characters at line 1 column 19",
                    )],
                    ..GenerateResponse::text("")
                },
                2 => GenerateResponse {
                    tool_calls: vec![ToolCall::new(
                        "call-2",
                        "read",
                        serde_json::json!({"path": "a.txt"}),
                    )],
                    ..GenerateResponse::text("")
                },
                _ => GenerateResponse::text("The file says contents."),
            })
        })
    }

    fn generate_stream<'a>(
        &'a self,
        _request: GenerateRequest,
        _cx: &'a ProviderContext,
    ) -> BoxStream<'a, AgenkitResult<StreamChunk>> {
        Box::pin(futures::stream::empty())
    }
}

#[test]
fn a_malformed_call_is_answered_with_an_error_and_the_turn_goes_on() {
    let runs = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Retries {
        requests: Mutex::new(Vec::new()),
    });
    let agenkit = Agenkit::builder()
        .provider_arc(provider.clone())
        .default_model(ModelRef::new("anthropic/claude-sonnet-4-6"))
        .tool(ReadFile(runs.clone()))
        .build()
        .unwrap();

    let events = block_on(async {
        let session = AgentSession::builder(&agenkit)
            .config(AgentConfig::new().tools(["read"]))
            .open(None)
            .await
            .unwrap();
        let mut stream = session.prompt("read a.txt");
        let mut seen = Vec::new();
        while let Some(event) = stream.next().await {
            seen.push(event);
        }
        seen
    });

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Failed { .. })),
        "a malformed call must not fail the turn: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolBlocked { reason, .. } if reason.contains("not valid JSON")
        )),
        "the malformed call should show as blocked: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::AssistantText { text } if text.contains("contents")
        )),
        "the model should answer after its retry: {events:?}"
    );
    // Only the corrected call ran.
    assert_eq!(runs.load(Ordering::Relaxed), 1);

    // The model was told what was wrong, by position.
    let requests = provider.requests.lock().unwrap();
    let second = serde_json::to_string(&requests[1].messages).unwrap();
    assert!(second.contains("not valid JSON"), "{second}");
    assert!(second.contains("line 1 column 19"), "{second}");
}

/// Sends the same malformed call every time.
struct NeverLearns {
    requests: AtomicUsize,
}

impl Provider for NeverLearns {
    fn id(&self) -> &str {
        "anthropic"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: false,
            json_schema: true,
            tools: true,
        }
    }

    fn generate<'a>(
        &'a self,
        _request: GenerateRequest,
        _cx: &'a ProviderContext,
    ) -> BoxFuture<'a, AgenkitResult<GenerateResponse>> {
        let turn = self.requests.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            Ok(GenerateResponse {
                tool_calls: vec![ToolCall::malformed(
                    format!("call-{turn}"),
                    "read",
                    "EOF while parsing an object at line 1 column 8",
                )],
                ..GenerateResponse::text("")
            })
        })
    }

    fn generate_stream<'a>(
        &'a self,
        _request: GenerateRequest,
        _cx: &'a ProviderContext,
    ) -> BoxStream<'a, AgenkitResult<StreamChunk>> {
        Box::pin(futures::stream::empty())
    }
}

#[test]
fn a_model_that_sends_the_broken_call_again_ends_the_turn() {
    let runs = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(NeverLearns {
        requests: AtomicUsize::new(0),
    });
    let agenkit = Agenkit::builder()
        .provider_arc(provider.clone())
        .default_model(ModelRef::new("anthropic/claude-sonnet-4-6"))
        .tool(ReadFile(runs.clone()))
        .build()
        .unwrap();

    let events = block_on(async {
        let session = AgentSession::builder(&agenkit)
            .config(AgentConfig::new().tools(["read"]).without_step_limit())
            .open(None)
            .await
            .unwrap();
        let mut stream = session.prompt("read a.txt");
        let mut seen = Vec::new();
        while let Some(event) = stream.next().await {
            seen.push(event);
        }
        seen
    });

    // One correction, then the turn ends with the typed error.
    assert_eq!(provider.requests.load(Ordering::Relaxed), 2);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Failed { .. })),
        "{events:?}"
    );
    assert_eq!(runs.load(Ordering::Relaxed), 0);
}
