#![cfg(not(target_arch = "wasm32"))]
//! Integration tests for the OpenAI-compatible provider, driven against a
//! `wiremock` server (no real API calls / credentials).

use std::time::Duration;

use futures::StreamExt;
use serde::Deserialize;
use serde_json::json;
use snout::server::{
    Agenkit, AiFlowContext, Flow, GenerateRequest, Provider, ProviderContext, StreamChunk,
};
use snout_core::{
    AgenkitResult, FlowStreamEvent, Message, ModelRef, ProviderFailure, ThinkingLevel,
    ToolDescriptor,
};
use snout_oai::{MaxTokensParam, OpenAiProvider};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn provider(server: &MockServer) -> OpenAiProvider {
    OpenAiProvider::new("openai", "test-key").with_base_url(format!("{}/v1", server.uri()))
}

/// Build one SSE `data:` line carrying a content delta (JSON-escaped via serde).
fn sse_content_chunk(content: &str) -> String {
    let body = json!({ "choices": [{ "delta": { "content": content } }] });
    format!("data: {}\n\n", serde_json::to_string(&body).unwrap())
}

fn text_request(prompt: &str) -> GenerateRequest {
    GenerateRequest {
        model: "openai/gpt-4o-mini".into(),
        messages: vec![Message::user(prompt)],
        ..GenerateRequest::default()
    }
}

#[tokio::test]
async fn maps_text_completion_and_sends_bearer_auth() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "message": {"role": "assistant", "content": "uploads use presigned URLs"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 7, "completion_tokens": 5}
        })))
        .mount(&server)
        .await;

    let response = provider(&server)
        .generate(
            text_request("how do uploads work?"),
            &ProviderContext::default(),
        )
        .await
        .unwrap();
    assert_eq!(response.text_output(), "uploads use presigned URLs");
    assert_eq!(response.usage.unwrap().total(), 12);
}

#[tokio::test]
async fn gemini_replays_only_the_signature_scoped_to_this_request() {
    let server = MockServer::start().await;
    let base_url = format!("{}/v1", server.uri());
    let signature = "fixture-thought-signature";
    let tool_call = json!({
        "id":"call-1", "type":"function", "function":{"name":"lookup", "arguments":"{}"},
        "extra_content":{"google":{"thought_signature":signature, "ignored":true}}
    });
    Mock::given(method("POST"))
        .respond_with(move |request: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] == true {
                let mut delta = tool_call.clone();
                delta["index"] = json!(0);
                delta["function"]["arguments"] = json!("{");
                let first = json!({"choices":[{"delta":{"tool_calls":[delta]}}]});
                let second = json!({"choices":[{"delta":{"tool_calls":[{
                    "index":0, "function":{"arguments":"}"}
                }]}}]});
                return ResponseTemplate::new(200).set_body_raw(
                    format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n"),
                    "text/event-stream",
                );
            }
            ResponseTemplate::new(200).set_body_json(json!({
                "choices":[{"message":{"tool_calls":[tool_call]},"finish_reason":"tool_calls"}]
            }))
        })
        .mount(&server)
        .await;

    let model = ModelRef::new("gemini/gemini-4-hydrogen");
    let request = GenerateRequest {
        model: model.clone(),
        tools: vec![ToolDescriptor::new("lookup", "Look up the fixture")],
        ..text_request("look it up")
    };
    let provider = OpenAiProvider::gemini("fixture-key").with_base_url(&base_url);
    let context = ProviderContext::default();
    let first = provider.generate(request.clone(), &context).await.unwrap();
    let mut stream = provider.generate_stream(request.clone(), &context);
    let StreamChunk::ToolCall(streamed) = stream.next().await.unwrap().unwrap() else {
        panic!("expected a tool call");
    };
    assert_eq!(first.tool_calls, [streamed]);
    assert!(!format!("{:?}", first.tool_calls).contains(signature));

    let message = Message::assistant_tool_calls("", first.tool_calls);
    let stored = serde_json::to_string(&message).unwrap();
    let mut follow_up = request;
    follow_up
        .messages
        .push(serde_json::from_str(&stored).unwrap());
    follow_up
        .messages
        .push(Message::tool_result("call-1", "42"));
    provider
        .generate(follow_up.clone(), &context)
        .await
        .unwrap();
    OpenAiProvider::gemini("other-key")
        .with_base_url(&base_url)
        .generate(follow_up.clone(), &context)
        .await
        .unwrap();
    OpenAiProvider::new("openai", "fixture-key")
        .with_base_url(&base_url)
        .generate(follow_up.clone(), &context)
        .await
        .unwrap();
    follow_up.model = ModelRef::new("gemini/gemini-3.8-flash");
    provider.generate(follow_up, &context).await.unwrap();

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    for (index, request) in requests[2..].iter().enumerate() {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let call = &body["messages"][1]["tool_calls"][0];
        assert_eq!(call["id"], "call-1");
        assert_eq!(call["function"]["arguments"], "{}");
        if index == 0 {
            assert_eq!(
                call["extra_content"],
                json!({"google":{"thought_signature":signature}})
            );
        } else {
            assert!(call.get("extra_content").is_none());
        }
    }
}

#[tokio::test]
async fn structured_request_sets_response_format_and_strips_namespace() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|req: &Request| {
            #[derive(Deserialize)]
            struct Body {
                model: String,
                response_format: Option<serde_json::Value>,
            }
            let body: Body = serde_json::from_slice(&req.body).unwrap();
            // The provider namespace is stripped and structured mode is set.
            assert_eq!(body.model, "gpt-4o-mini");
            assert_eq!(body.response_format, Some(json!({"type": "json_object"})));
            ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"message": {"content": "{\"title\":\"Uploads\"}"}, "finish_reason": "stop"}]
            }))
        })
        .mount(&server)
        .await;

    let request = GenerateRequest {
        json_schema: Some(json!({"type": "object"})),
        ..text_request("summarize")
    };
    let response = provider(&server)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
    assert_eq!(response.text_output(), "{\"title\":\"Uploads\"}");
}

#[tokio::test]
async fn json_object_fallback_conveys_schema_in_prompt() {
    // When the request can't use native strict `json_schema` (here: user tools
    // are present, which forces the `json_object` fallback), the model gets
    // validity but NOT shape — so the provider must convey the full schema in the
    // prompt, or the model guesses field names and the runtime's deserialize fails.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            assert_eq!(body["response_format"], json!({"type": "json_object"}));
            let system = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["role"] == "system")
                .and_then(|m| m["content"].as_str())
                .unwrap_or_default();
            assert!(
                system.contains("conforms to this JSON Schema") && system.contains("title"),
                "json_object fallback must carry the schema in the prompt: {system}"
            );
            ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"message": {"content": "{\"title\":\"Uploads\"}"}, "finish_reason": "stop"}]
            }))
        })
        .mount(&server)
        .await;

    let request = GenerateRequest {
        tools: vec![ToolDescriptor::new("noop", "No-op")],
        json_schema: Some(json!({"type": "object", "properties": {"title": {"type": "string"}}})),
        ..text_request("summarize")
    };
    let response = provider(&server)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
    assert_eq!(response.text_output(), "{\"title\":\"Uploads\"}");
}

#[tokio::test]
async fn tool_call_with_empty_arguments_defaults_to_empty_object() {
    // A non-streaming tool call with empty `""` arguments must surface as `{}`,
    // never `null` (which fails struct-typed tool-input deserialization).
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "ping", "arguments": ""}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })))
        .mount(&server)
        .await;

    let request = GenerateRequest {
        tools: vec![ToolDescriptor::new("ping", "Ping")],
        ..text_request("ping")
    };
    let response = provider(&server)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].args, json!({}));
}

#[tokio::test(flavor = "multi_thread")]
async fn streaming_ignores_choices_beyond_the_first() {
    // The runtime is single-completion. A chunk carrying multiple choices (n>1,
    // or a non-conformant gateway) must not interleave a second choice's text
    // into the stream.
    let server = MockServer::start().await;
    let body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices": [
            {"index": 0, "delta": {"content": "hello"}},
            {"index": 1, "delta": {"content": "OTHER"}}
        ]})
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let client = provider(&server);
    let cx = ProviderContext::default();
    let mut stream = client.generate_stream(text_request("hi"), &cx);
    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        if let StreamChunk::Text(t) = chunk.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "hello", "only the first choice should be streamed");
}

#[tokio::test]
async fn maps_tool_calls_from_the_response() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "search_docs", "arguments": "{\"query\":\"uploads\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })))
        .mount(&server)
        .await;

    let response = provider(&server)
        .generate(text_request("find docs"), &ProviderContext::default())
        .await
        .unwrap();
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].tool_id, "search_docs");
    assert_eq!(response.tool_calls[0].args, json!({"query": "uploads"}));
}

#[tokio::test]
async fn gateway_base_url_sends_legacy_max_tokens() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            // A non-official base URL defaults to the legacy field.
            assert_eq!(body["max_tokens"], 128);
            assert!(body.get("max_completion_tokens").is_none());
            ResponseTemplate::new(200)
                .set_body_json(json!({"choices": [{"message": {"content": "ok"}}]}))
        })
        .mount(&server)
        .await;

    let request = GenerateRequest {
        max_tokens: Some(128),
        ..text_request("hi")
    };
    provider(&server)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn max_completion_tokens_override_is_sent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            // The override forces the new field (what o-series / gpt-5 require).
            assert_eq!(body["max_completion_tokens"], 128);
            assert!(body.get("max_tokens").is_none());
            ResponseTemplate::new(200)
                .set_body_json(json!({"choices": [{"message": {"content": "ok"}}]}))
        })
        .mount(&server)
        .await;

    let request = GenerateRequest {
        max_tokens: Some(128),
        ..text_request("hi")
    };
    provider(&server)
        .with_max_tokens_param(MaxTokensParam::MaxCompletionTokens)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn retries_a_transient_server_error_then_succeeds() {
    let server = MockServer::start().await;
    // First a 503 (retryable), then a 200. `up_to_n_times` + ordering: mount the
    // 503 mock with a hit cap so the second attempt falls through to the 200.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({
            "error": {"type": "server_error"}
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{"message": {"content": "recovered"}, "finish_reason": "stop"}]
        })))
        .mount(&server)
        .await;

    let response = provider(&server)
        .generate(text_request("hi"), &ProviderContext::default())
        .await
        .unwrap();
    assert_eq!(response.text_output(), "recovered");
}

#[tokio::test]
async fn gives_up_after_max_retries_without_leaking_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "error": {"message": "internal boom sk-proj-LEAK", "type": "server_error"}
        })))
        .mount(&server)
        .await;

    let error = provider(&server)
        .with_max_retries(1)
        .generate(text_request("hi"), &ProviderContext::default())
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "provider");
    assert_eq!(error.failure(), Some(ProviderFailure::Unavailable));
    let rendered = error.to_string();
    assert!(rendered.contains("500"));
    assert!(
        !rendered.contains("sk-proj-LEAK"),
        "leaked body: {rendered}"
    );
}

#[tokio::test]
async fn a_stream_that_does_not_open_reports_a_timeout_instead_of_an_outage() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(250))
                .set_body_raw("data: [DONE]\n\n", "text/event-stream"),
        )
        .mount(&server)
        .await;
    let provider = OpenAiProvider::gemini("fixture-key")
        .with_base_url(format!("{}/v1", server.uri()))
        .with_request_timeout(Duration::from_millis(40));
    let request = GenerateRequest {
        model: ModelRef::new("gemini/gemini-4-neon"),
        ..text_request("Reply with OK.")
    };
    let context = ProviderContext::default();
    let mut stream = provider.generate_stream(request, &context);
    let error = stream.next().await.unwrap().unwrap_err();
    assert_eq!(error.failure(), Some(ProviderFailure::RequestTimedOut));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn a_refused_connection_is_not_a_provider_service_error() {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    drop(listener);

    let error = OpenAiProvider::gemini("fixture-key")
        .with_base_url(endpoint)
        .with_max_retries(0)
        .generate(text_request("Reply with OK."), &ProviderContext::default())
        .await
        .unwrap_err();
    assert_eq!(error.failure(), Some(ProviderFailure::ConnectionFailed));
}

#[tokio::test]
async fn sanitizes_tool_names_outbound_and_maps_them_back() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            // The dotted tool id was sanitized for the wire.
            assert_eq!(body["tools"][0]["function"]["name"], "weather_lookup");
            // The model replies using that sanitized name.
            ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "weather_lookup", "arguments": "{}"}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            }))
        })
        .mount(&server)
        .await;

    let request = GenerateRequest {
        tools: vec![ToolDescriptor::new("weather.lookup", "Look up weather")],
        ..text_request("weather?")
    };
    let response = provider(&server)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
    // ...and the response maps it back to the real tool id so dispatch works.
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].tool_id, "weather.lookup");
}

#[tokio::test]
async fn http_error_maps_to_provider_error_without_leaking_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": {
                "message": "Incorrect API key provided: sk-proj-LEAK",
                "type": "invalid_request_error",
                "code": "invalid_api_key"
            }
        })))
        .mount(&server)
        .await;

    let error = provider(&server)
        .generate(text_request("hi"), &ProviderContext::default())
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "provider");
    let rendered = error.to_string();
    assert!(rendered.contains("401"));
    assert!(
        !rendered.contains("sk-proj-LEAK"),
        "error leaked the key: {rendered}"
    );
}

#[tokio::test]
async fn integrates_as_an_agenkit_provider() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{"message": {"content": "hello from gpt"}, "finish_reason": "stop"}]
        })))
        .mount(&server)
        .await;

    let agenkit = Agenkit::builder()
        .provider(provider(&server))
        .default_model("openai/gpt-4o-mini")
        .build()
        .unwrap();

    let answer = agenkit.ai().prompt("hi").generate_text().await.unwrap();
    assert_eq!(answer, "hello from gpt");
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_text_deltas_and_usage_from_sse() {
    let server = MockServer::start().await;
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"uploads \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"use presigned URLs\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n",
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&server)
        .await;

    let client = provider(&server);
    let cx = ProviderContext::default();
    let mut stream = client.generate_stream(text_request("how do uploads work?"), &cx);
    let mut text = String::new();
    let mut usage = None;
    let mut delta_count = 0;
    while let Some(chunk) = stream.next().await {
        match chunk.unwrap() {
            StreamChunk::Text(fragment) => {
                delta_count += 1;
                text.push_str(&fragment);
            }
            StreamChunk::Usage(reported) => usage = Some(reported),
            StreamChunk::ToolCall(_)
            | StreamChunk::Thinking { .. }
            | StreamChunk::ThoughtSummary(_)
            | StreamChunk::ToolInputStarted { .. }
            | StreamChunk::ToolInputDelta { .. }
            | StreamChunk::Media(_) => {}
        }
    }
    assert_eq!(text, "uploads use presigned URLs");
    assert!(
        delta_count >= 2,
        "expected incremental deltas, got {delta_count}"
    );
    assert_eq!(usage.unwrap().total(), 5);
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
struct Summary {
    title: String,
    words: u32,
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_structured_object_deltas_across_sse_chunks() {
    let server = MockServer::start().await;
    // The model streams the JSON object split across SSE chunks mid-token; the
    // facade parses each accumulated prefix into a partial object (ObjectDelta).
    // Reassembled: {"title":"Object storage","words":12}
    let sse = format!(
        "{}{}{}data: [DONE]\n\n",
        sse_content_chunk("{\"title\":\"Obj"),
        sse_content_chunk("ect storage\",\""),
        sse_content_chunk("words\":12}"),
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&server)
        .await;

    async fn summarize(_input: (), ctx: AiFlowContext) -> AgenkitResult<Summary> {
        ctx.ai()
            .prompt("summarize")
            .schema::<Summary>()
            .stream_structured()
            .await
    }

    let agenkit = Agenkit::builder()
        .provider(provider(&server))
        .default_model("openai/gpt-4o-mini")
        .flow(Flow::new("summarize", summarize).public())
        .build()
        .unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let value = agenkit
        .flow("summarize")
        .input(serde_json::Value::Null)
        .stream_into(tx)
        .await
        .unwrap();
    let result: Summary = serde_json::from_value(value).unwrap();
    assert_eq!(
        result,
        Summary {
            title: "Object storage".to_string(),
            words: 12
        }
    );

    let mut partials = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let FlowStreamEvent::ObjectDelta { partial } = event {
            partials.push(partial);
        }
    }
    // The SSE arrives in several chunks, so the client sees the object
    // progressively complete and converge to the validated result.
    assert!(
        partials.len() > 1,
        "expected incremental partials, got {partials:?}"
    );
    assert!(
        partials[0].get("words").is_none(),
        "trailing field should arrive after the title: {:?}",
        partials[0]
    );
    let converged: Summary = serde_json::from_value(partials.last().unwrap().clone()).unwrap();
    assert_eq!(converged, result);
}

#[tokio::test]
async fn real_schema_uses_strict_json_schema_mode() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            let format = &body["response_format"];
            assert_eq!(format["type"], "json_schema");
            assert_eq!(format["json_schema"]["strict"], true);
            // The strict transform locked the schema down.
            assert_eq!(
                format["json_schema"]["schema"]["additionalProperties"],
                false
            );
            assert_eq!(
                format["json_schema"]["schema"]["required"],
                json!(["title"])
            );
            ResponseTemplate::new(200).set_body_json(
                json!({"choices": [{"message": {"content": "{\"title\":\"Uploads\"}"}}]}),
            )
        })
        .mount(&server)
        .await;

    let request = GenerateRequest {
        json_schema: Some(json!({"type": "object", "properties": {"title": {"type": "string"}}})),
        ..text_request("summarize")
    };
    let response = provider(&server)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
    assert_eq!(response.text_output(), "{\"title\":\"Uploads\"}");
}

// ── W4: reasoning ("thinking") content ───────────────────────────────────────

fn reasoning_request(prompt: &str) -> GenerateRequest {
    GenerateRequest {
        model: "openai/o4-mini".into(),
        model_info: Some(std::sync::Arc::new(
            snout::server::ModelInfo {
                reasoning: Some(true),
                effort_levels: Some(vec!["high".into()]),
                ..snout::server::ModelInfo::new("openai/o4-mini")
            }
            .into(),
        )),
        messages: vec![Message::user(prompt)],
        ..GenerateRequest::default()
    }
}

#[tokio::test]
async fn reasoning_effort_set_for_reasoning_model() {
    // A reasoning-capable model (o4-mini) maps `ThinkingLevel::High` to
    // `reasoning_effort: "high"`.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            assert_eq!(body["reasoning_effort"], "high");
            ResponseTemplate::new(200)
                .set_body_json(json!({"choices": [{"message": {"content": "ok"}}]}))
        })
        .mount(&server)
        .await;

    let request = GenerateRequest {
        thinking: ThinkingLevel::High,
        ..reasoning_request("think hard")
    };
    let response = provider(&server)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
    assert_eq!(response.text_output(), "ok");
}

#[tokio::test]
async fn reasoning_effort_omitted_for_non_reasoning_model() {
    // A non-reasoning model (gpt-4o-mini) ignores the thinking level entirely.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            assert!(
                body.get("reasoning_effort").is_none(),
                "non-reasoning model must not request reasoning effort"
            );
            ResponseTemplate::new(200)
                .set_body_json(json!({"choices": [{"message": {"content": "ok"}}]}))
        })
        .mount(&server)
        .await;

    let request = GenerateRequest {
        thinking: ThinkingLevel::High,
        ..text_request("hi")
    };
    let _ = provider(&server)
        .generate(request, &ProviderContext::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn parses_reasoning_content_into_a_server_side_part() {
    // A response with `reasoning_content` surfaces a Thinking part (no signature
    // — OpenAI exposes none) that `text_output()` skips (§D10).
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "reasoning_content": "let me work through this",
                    "content": "the answer is 42"
                },
                "finish_reason": "stop"
            }]
        })))
        .mount(&server)
        .await;

    let response = provider(&server)
        .generate(reasoning_request("q"), &ProviderContext::default())
        .await
        .unwrap();
    assert_eq!(response.text_output(), "the answer is 42");
    let thinking = response.content.parts.iter().find_map(|p| p.as_thinking());
    assert_eq!(thinking, Some(("let me work through this", None)));
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_reasoning_content_as_an_internal_chunk() {
    // `reasoning_content` deltas accumulate and surface as one internal Thinking
    // chunk at the terminal — never as a client text delta (W4).
    let server = MockServer::start().await;
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"let me \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"reason\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"the answer\"}}]}\n\n",
        "data: [DONE]\n\n",
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&server)
        .await;

    let client = provider(&server);
    let cx = ProviderContext::default();
    let mut stream = client.generate_stream(reasoning_request("q"), &cx);
    let mut text = String::new();
    let mut thinking = None;
    while let Some(chunk) = stream.next().await {
        match chunk.unwrap() {
            StreamChunk::Text(t) => text.push_str(&t),
            StreamChunk::Thinking { text, signature } => thinking = Some((text, signature)),
            _ => {}
        }
    }
    // Reasoning is surfaced separately from the user-visible text.
    assert_eq!(text, "the answer");
    assert_eq!(thinking, Some(("let me reason".to_string(), None)));
}
