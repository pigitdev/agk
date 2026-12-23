#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;

use serde_json::{Value, json};
use snout::server::{Agenkit, BoxFuture, Principal, ProviderCredential, ProviderCredentials};
use snout_core::{AgenkitResult, DecisionRequest, ModelRef};
use snout_oai::{DecisionFormat, OpenAiProvider};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct FixtureCredentials;

impl ProviderCredentials for FixtureCredentials {
    fn resolve<'a>(
        &'a self,
        _provider: &'a str,
        _principal: &'a Principal,
    ) -> BoxFuture<'a, AgenkitResult<Option<ProviderCredential>>> {
        Box::pin(async { Ok(Some(ProviderCredential::api_key("fixture-key"))) })
    }
}

fn request(model: &str) -> DecisionRequest {
    serde_json::from_value(json!({
        "model": model,
        "input": [{"type":"text","text":"The bicycle arrived damaged."}],
        "questions": [
            {"name":"damaged","type":"predicate","instructions":"Is the item damaged?"},
            {"name":"team","type":"choice","instructions":"Who owns this issue?","choices":[
                {"value":"returns","description":"Handle a damaged item"},
                {"value":"billing","description":"Handle a charge"}
            ]},
            {"name":"severity","type":"score","instructions":"Rate severity","levels":["minor","major"]}
        ]
    })).unwrap()
}

#[tokio::test]
async fn normalizes_each_documented_decision_wire_format() {
    let keyed_response = json!({
        "answers":{
            "damaged":{"type":"noul","noul":0.9,"confidence":0.9},
            "team":{"type":"choice","choice":"returns","probabilities":{"returns":0.8,"billing":0.2},"confidence":0.8},
            "severity":{"type":"score","score":0.75,"probabilities":{"0":0.25,"1":0.75},"confidence":0.75}
        },
        "usage":{"total_input_tokens":25,"total_output_tokens":0}
    });
    let openai_response = json!({
        "answers":[
            {"name":"damaged","type":"predicate","probability":0.9},
            {"name":"team","type":"choice","choice":"returns","probabilities":[
                {"value":"returns","probability":0.8},{"value":"billing","probability":0.2}
            ],"confidence":0.8},
            {"name":"severity","type":"score","score":0.75,"probabilities":[
                {"label":"0","value":0,"probability":0.25},{"label":"1","value":1,"probability":0.75}
            ],"confidence":0.75}
        ],
        "usage":{"input_tokens":25,"input_tokens_details":{"cached_tokens":5,"cache_write_tokens":3},"output_tokens":0}
    });
    for (format, model, path_suffix) in [
        (
            DecisionFormat::Gemini,
            "gemini/gemini-decision-1",
            "/v1beta/decisions",
        ),
        (DecisionFormat::OpenAi, "openai/gpt-6-luna", "/v1/decisions"),
        (
            DecisionFormat::OpenAi,
            "vercel/typesafe-ai/jev",
            "/v1/decisions",
        ),
        (
            DecisionFormat::OpenRouter,
            "openrouter/typesafe/jev-1.13",
            "/api/alpha/decisions",
        ),
    ] {
        let server = MockServer::start().await;
        let (alias, upstream_model) = model.split_once('/').unwrap();
        let (header_name, header_value) = if format == DecisionFormat::Gemini {
            ("x-goog-api-key", "fixture-key")
        } else {
            ("authorization", "Bearer fixture-key")
        };
        Mock::given(method("POST"))
            .and(path(path_suffix))
            .and(header(header_name, header_value))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                if format == DecisionFormat::OpenAi {
                    openai_response.clone()
                } else {
                    keyed_response.clone()
                },
            ))
            .expect(1)
            .mount(&server)
            .await;
        let provider = OpenAiProvider::new(alias, "unused-key")
            .with_decisions_endpoint(format!("{}{path_suffix}", server.uri()), format);
        let runtime = Agenkit::builder()
            .provider(provider)
            .credentials(Arc::new(FixtureCredentials))
            .build()
            .unwrap();
        let result = runtime.ai().decide(request(model)).await.unwrap();
        let data = serde_json::to_value(result).unwrap();
        assert_eq!(data["answers"]["damaged"]["probability"], 0.9);
        assert_eq!(data["answers"]["team"]["probabilities"]["returns"], 0.8);
        assert_eq!(data["answers"]["severity"]["probabilities"]["1"], 0.75);
        let requests = server.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["model"], upstream_model);
        let question = &body["questions"];
        if format == DecisionFormat::OpenAi {
            assert_eq!(data["usage"]["input_tokens"], 17);
            assert_eq!(question[0]["type"], "predicate");
            assert_eq!(question[1]["choices"][0]["value"], "returns");
            assert_eq!(question[2]["levels"][1]["description"], "major");
        } else {
            assert_eq!(data["usage"]["input_tokens"], 25);
            assert_eq!(question["damaged"]["type"], "noul");
            assert_eq!(
                question["team"]["criteria"]["returns"],
                "Handle a damaged item"
            );
            assert_eq!(question["severity"]["criteria"][1], "major");
        }
        let input_field = if format == DecisionFormat::OpenRouter {
            "state"
        } else {
            "input"
        };
        assert_eq!(body[input_field], "The bicycle arrived damaged.");
    }
}

#[tokio::test]
async fn validates_questions_and_answers_at_the_runtime_boundary() {
    let server = MockServer::start().await;
    let provider =
        OpenAiProvider::new("fixture", "fixture-key").with_base_url(format!("{}/v1", server.uri()));
    let runtime = Agenkit::builder()
        .provider(provider)
        .allow_models(["fixture/decider"])
        .build()
        .unwrap();
    let mut denied = request("fixture/decider");
    denied.questions.push(denied.questions[0].clone());
    assert!(runtime.ai().decide(denied).await.is_err());
    let mut denied = request("fixture/decider");
    denied.model = ModelRef::new("fixture/outside-allowlist");
    assert!(runtime.ai().decide(denied).await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers":[
                {"name":"damaged","type":"predicate","probability":0.9},
                {"name":"team","type":"choice","choice":"unavailable"},
                {"name":"severity","type":"refusal"}
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        runtime
            .ai()
            .decide(request("fixture/decider"))
            .await
            .is_err()
    );
}
