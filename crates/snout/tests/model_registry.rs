#![cfg(not(target_arch = "wasm32"))]

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde_json::json;
use snout::server::{
    Agenkit, FilePrices, MockProvider, Model, ModelInfo, ModelRegistry, ModelSource, ModelsDev,
    OpenAiModelSource, OpenRouterModelSource, PriceTier, Pricing, SecretString, async_trait,
};
use snout_core::{AgenkitResult, Content, ContentPart, MediaPart, Message, ModelRef, Role, Usage};

#[derive(Clone)]
struct Feed {
    mode: Arc<AtomicU8>,
    key: String,
}

async fn feed(
    State(feed): State<Feed>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if uri.path() != "/community" {
        assert!(headers.get("authorization").is_some_and(|header| {
            header
                .to_str()
                .ok()
                .and_then(|value| value.strip_prefix("Bearer "))
                == Some(feed.key.as_str())
        }));
    }
    assert!(!uri.to_string().contains(&feed.key));
    match feed.mode.load(Ordering::Relaxed) {
        1 => return (StatusCode::UNAUTHORIZED, feed.key).into_response(),
        2 => return (StatusCode::INTERNAL_SERVER_ERROR, feed.key).into_response(),
        3 => return " ".repeat(9 * 1024 * 1024).into_response(),
        4 => tokio::time::sleep(Duration::from_secs(15)).await,
        _ => {}
    }
    let body = match (uri.path(), uri.query()) {
        ("/compatible/models", _) => json!({
            "data":[{"id":"fixture", "created":1_700_000_000, "context_window":999, "extra":true}]
        }),
        ("/router/models", None) => json!({
            "total_count":2,
            "data":[{"id":"vendor/fixture", "name":"Router fixture", "created":1_700_000_001,
                "context_length":64_000, "top_provider":{"max_completion_tokens":4000},
                "architecture":{"input_modalities":["text","image","file"],"output_modalities":["text"]},
                "supported_parameters":["tools","structured_outputs","reasoning","web_search_options"],
                "pricing":{"prompt":"0.000002","completion":"0.000004","input_cache_read":"0.0000005",
                    "input_cache_write":"0.000003","web_search":"0.01"}, "extra": true}]
        }),
        ("/router/models", Some("offset=1")) => json!({
            "total_count":2,"data":[{"id":"other/future","architecture":{"output_modalities":["text"]}}]
        }),
        ("/community", _) => json!({
            "openai":{"models":{"fixture":{"name":"Community fixture","release_date":"2025-01-01",
                "limit":{"context":32000,"output":8000},"tool_call":true,
                "structured_output":false,"reasoning":true,
                "reasoning_options":[{"type":"budget_tokens"},{"type":"toggle"},{"type":"effort","values":["high"]}],
                "modalities":{"input":["text","image","pdf"],"output":["text"]},
                "cost":{"input":3,"output":6,"cache_read":0.4,"cache_write":4},"extra":null}}}
        }),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(body).into_response()
}

fn tracing_capture() -> (
    tracing::subscriber::DefaultGuard,
    Arc<std::sync::Mutex<Vec<u8>>>,
) {
    struct Writer(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Writer {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(data)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer = Arc::clone(&output);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || Writer(Arc::clone(&writer)))
        .finish();
    (tracing::subscriber::set_default(subscriber), output)
}

#[tokio::test]
async fn http_sources_map_live_fields_and_retain_data_after_failures() {
    let (_trace_guard, logs) = tracing_capture();
    let mode = Arc::new(AtomicU8::default());
    let key = format!("fixture-discovery-{}", std::process::id());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/compatible/models", get(feed))
        .route("/router/models", get(feed))
        .route("/community", get(feed))
        .with_state(Feed {
            mode: mode.clone(),
            key: key.clone(),
        });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let compatible = Arc::new(
        OpenAiModelSource::new(
            "openai",
            &format!("{base}/compatible"),
            Some(SecretString::new(&key)),
        )
        .and_then(|source| source.with_timeouts(Duration::from_secs(5), Duration::from_secs(1)))
        .unwrap(),
    );
    let router = Arc::new(
        OpenRouterModelSource::new(&format!("{base}/router"), Some(SecretString::new(&key)))
            .and_then(|source| source.with_timeouts(Duration::from_secs(5), Duration::from_secs(1)))
            .unwrap(),
    );
    let community = Arc::new(
        ModelsDev::with_url_and_timeouts(
            &format!("{base}/community"),
            Duration::from_secs(5),
            Duration::from_secs(1),
        )
        .unwrap(),
    );
    let row = &compatible.list().await.unwrap()[0];
    assert_eq!(row.created_at, Some(1_700_000_000));
    assert_eq!(row.context_window, None);
    assert_eq!(row.reasoning, None);

    let registry = ModelRegistry::builder()
        .model_source(community.clone())
        .price_source(community.clone())
        .model_source(compatible.clone())
        .model_source(router.clone())
        .price_source(router.clone())
        .build();
    let report = registry.refresh().await;
    assert!(report.failures.is_empty());
    assert_eq!(report.model_count, 3);
    assert_eq!(report.priced_count, 2);
    assert_eq!(report.new_models.len(), 3);
    let community_entry = registry.lookup(&"fixture".into()).unwrap();
    assert_eq!(community_entry.id.as_str(), "openai/fixture");
    assert_eq!(community_entry.created_at, Some(1_700_000_000));
    assert_eq!(community_entry.context_window, Some(32_000));
    assert_eq!(community_entry.pdf_input, Some(true));
    // Effort levels mean adaptive thinking, even beside budgets.
    assert_eq!(
        community_entry.thinking_style,
        Some(snout::server::ThinkingStyle::Adaptive)
    );
    assert_eq!(community_entry.effort_levels, Some(vec!["high".into()]));
    assert_eq!(community_entry.thinking_can_disable, Some(true));

    let routed_id = ModelRef::new("openrouter/vendor/fixture");
    let routed = registry.lookup(&routed_id).unwrap();
    assert_eq!(routed.display_name.as_deref(), Some("Router fixture"));
    assert_eq!(routed.context_window, Some(64_000));
    assert_eq!(routed.max_output, Some(4_000));
    assert_eq!(routed.vision, Some(true));
    assert_eq!(routed.pdf_input, Some(true));
    assert_eq!(routed.tools, Some(true));
    assert_eq!(routed.structured_output, Some(true));
    assert_eq!(routed.reasoning, Some(true));
    assert_eq!(routed.web_search, Some(true));
    let pricing = routed.pricing.as_ref().unwrap();
    assert_eq!(pricing.tiers[0].input, Some(2.0));
    assert_eq!(pricing.tiers[0].output, Some(4.0));
    assert_eq!(pricing.tiers[0].cache_read, Some(0.5));
    assert_eq!(pricing.tiers[0].cache_write_5m, Some(3.0));
    assert_eq!(pricing.web_search_per_1k, Some(10.0));

    for code in [1, 2, 3, 4] {
        mode.store(code, Ordering::Relaxed);
        let report = registry.refresh().await;
        assert_eq!(report.failures.len(), 5);
        assert!(report.new_models.is_empty());
        assert_eq!(registry.lookup(&routed_id).unwrap(), routed);
    }
    mode.store(1, Ordering::Relaxed);
    let failure = compatible.list().await.unwrap_err();
    assert!(failure.to_string().contains("401"));
    assert!(!format!("{failure:?}").contains(&key));
    assert!(!String::from_utf8_lossy(&logs.lock().unwrap()).contains(&key));
    server.abort();
}

struct Listing {
    provider: &'static str,
    entries: Vec<ModelInfo>,
    calls: AtomicUsize,
    delay: Duration,
    fallback: bool,
}

impl Listing {
    fn new(provider: &'static str, entries: Vec<ModelInfo>) -> Self {
        Self {
            provider,
            entries,
            calls: AtomicUsize::default(),
            delay: Duration::ZERO,
            fallback: false,
        }
    }
}

#[async_trait]
impl ModelSource for Listing {
    fn provider(&self) -> &str {
        self.provider
    }
    fn fallback(&self) -> bool {
        self.fallback
    }

    async fn list(&self) -> AgenkitResult<Vec<ModelInfo>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(self.delay).await;
        Ok(self.entries.clone())
    }
}

fn model(id: &str, window: u32, created: i64) -> ModelInfo {
    ModelInfo {
        context_window: Some(window),
        created_at: Some(created),
        ..ModelInfo::new(id)
    }
}

#[tokio::test]
async fn precedence_newer_models_and_offline_cache() {
    let directory = tempfile::tempdir().unwrap();
    let cache = directory.path().join("registry.json");
    let old = "anthropic/claude-opus-1";
    let newer = "anthropic/claude-opus-2";
    let primary = Arc::new(Listing::new(
        "anthropic",
        vec![
            model(old, 80_000, 10),
            model(newer, 100_000, 20),
            model("anthropic/claude-sonnet-2", 150_000, 30),
        ],
    ));
    let community = Arc::new(Listing {
        fallback: true,
        ..Listing::new("models.dev", vec![model(old, 60_000, 5)])
    });
    let registry = ModelRegistry::builder()
        .with_cache_file(&cache)
        .model_source(community)
        .model_source(primary)
        .build();
    let report = registry.refresh().await;
    assert!(report.failures.is_empty());
    let previous = registry.lookup(&old.into()).unwrap();
    assert_eq!(previous.context_window, Some(80_000));
    registry.register(model(old, 50_000, 10)).unwrap();
    let manual = registry.lookup(&old.into()).unwrap();
    registry.register(model(old, 50_000, 10)).unwrap();
    assert!(Arc::ptr_eq(&manual, &registry.lookup(&old.into()).unwrap()));
    registry
        .register(model("a-gateway/claude-opus-1", 10_000, 10))
        .unwrap();
    assert_eq!(
        registry
            .lookup(&"claude-opus-1".into())
            .unwrap()
            .id
            .as_str(),
        old
    );
    assert!(
        registry
            .register(Model::new("local/invalid-output", 10, 11))
            .is_err()
    );
    assert!(registry.register(Model::new("bare-only", 100, 10)).is_err());
    assert_eq!(
        registry
            .newer_than(&old.into())
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        [newer]
    );

    assert_eq!(
        registry
            .lookup(&"claude-opus-1".into())
            .unwrap()
            .context_window,
        Some(50_000)
    );
    assert_eq!(previous.context_window, Some(80_000));
    assert_eq!(registry.lookup(&"another/claude-opus-1".into()), None);

    let offline = ModelRegistry::builder().with_cache_file(&cache).build();
    assert_eq!(
        offline.lookup(&old.into()).unwrap().context_window,
        Some(80_000)
    );
    std::fs::write(&cache, b"{corrupt").unwrap();
    let (_trace_guard, logs) = tracing_capture();
    let corrupt = ModelRegistry::builder().with_cache_file(&cache).build();
    assert!(corrupt.all().is_empty());
    assert!(
        String::from_utf8_lossy(&logs.lock().unwrap()).contains("invalid model registry cache")
    );
}

#[tokio::test]
async fn concurrent_misses_refresh_once_and_skip_other_providers() {
    let source = Arc::new(Listing {
        delay: Duration::from_millis(20),
        ..Listing::new("local", vec![model("local/new", 4_000, 1)])
    });
    let other = Arc::new(Listing::new("other", Vec::new()));
    let registry = Arc::new(
        ModelRegistry::builder()
            .model_source(source.clone())
            .model_source(other.clone())
            .build(),
    );
    let id = ModelRef::new("local/new");
    assert!(registry.lookup(&id).is_none());
    let (a, b) = tokio::join!(registry.resolve(&id), registry.resolve(&id));
    assert_eq!(a.unwrap().context_window, Some(4_000));
    assert_eq!(b.unwrap().context_window, Some(4_000));
    let missing = ModelRef::new("local/missing");
    assert!(registry.resolve(&missing).await.is_none());
    assert!(registry.resolve(&missing).await.is_none());
    assert_eq!(source.calls.load(Ordering::Relaxed), 2);
    assert_eq!(other.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn misses_stop_waiting_while_the_refresh_continues() {
    let source = Arc::new(Listing {
        delay: Duration::from_millis(2_500),
        ..Listing::new("local", vec![model("local/new", 4_000, 1)])
    });
    let registry = Arc::new(
        ModelRegistry::builder()
            .model_source(source.clone())
            .build(),
    );
    let id = ModelRef::new("new");
    assert!(registry.resolve(&id).await.is_none());
    tokio::time::timeout(Duration::from_secs(2), async {
        while registry.lookup(&id).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(source.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn refresher_fetches_a_snapshot_in_the_background() {
    let source = Arc::new(Listing::new("local", vec![model("local/new", 4_000, 1)]));
    let registry = Arc::new(ModelRegistry::builder().model_source(source).build());
    let task = registry.spawn_refresher(Duration::from_millis(10));
    let id = ModelRef::new("local/new");
    tokio::time::timeout(Duration::from_secs(2), async {
        while registry.lookup(&id).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
}

#[tokio::test]
async fn file_prices_reload_and_price_only_entries_are_usable() {
    let directory = tempfile::tempdir().unwrap();
    let json_file = directory.path().join("prices.json");
    let toml_file = directory.path().join("prices.toml");
    std::fs::write(
        &json_file,
        r#"{"models":{"local/coder":{"tiers":[{"input":0.125,"output":0.25}]}}}"#,
    )
    .unwrap();
    std::fs::write(
        &toml_file,
        r#"
        [[models."local/helper".tiers]]
        up_to_prompt_tokens = 100000
        input = 1.0
        output = 4.0

        [[models."local/helper".tiers]]
        input = 2.0
        output = 6.0
    "#,
    )
    .unwrap();
    let registry = ModelRegistry::builder()
        .price_source(Arc::new(FilePrices::new(&json_file)))
        .price_source(Arc::new(FilePrices::new(&toml_file)))
        .build();
    assert!(registry.refresh().await.failures.is_empty());
    let id = ModelRef::new("local/coder");
    let found = registry.lookup(&id).unwrap();
    assert_eq!(found.context_window, None);
    assert_eq!(
        found
            .pricing
            .as_ref()
            .unwrap()
            .cost_micros(&Usage::new(1, 1)),
        Some(1)
    );
    assert_eq!(
        registry
            .lookup(&"local/helper".into())
            .unwrap()
            .pricing
            .as_ref()
            .unwrap()
            .tiers
            .len(),
        2
    );

    std::fs::write(&json_file, b"invalid").unwrap();
    assert_eq!(registry.refresh().await.failures.len(), 1);
    assert_eq!(registry.lookup(&id).unwrap(), found);
    std::fs::write(
        &json_file,
        r#"{"models":{"local/coder":{"tiers":[{"input":1.0,"output":2.0}]}}}"#,
    )
    .unwrap();
    assert!(registry.refresh().await.failures.is_empty());
    assert_eq!(
        registry
            .lookup(&id)
            .unwrap()
            .pricing
            .as_ref()
            .unwrap()
            .cost_micros(&Usage::new(1, 1)),
        Some(3)
    );
}

#[test]
fn tier_boundaries_cache_lifetimes_search_and_rounding() {
    let tier = PriceTier {
        up_to_prompt_tokens: Some(100_000),
        input: Some(1.0),
        output: Some(5.5),
        cache_read: Some(0.1),
        cache_write_5m: Some(1.25),
        cache_write_1h: Some(2.0),
    };
    let prices = Pricing {
        tiers: vec![
            PriceTier {
                up_to_prompt_tokens: None,
                input: Some(2.0),
                ..tier.clone()
            },
            tier,
        ],
        web_search_per_1k: Some(10.0),
    };
    assert_eq!(prices.cost_micros(&Usage::new(100_000, 0)), Some(100_000));
    assert_eq!(prices.cost_micros(&Usage::new(100_001, 0)), Some(200_002));
    let mut usage = Usage::new(99_995, 1).with_cache(2, 3);
    usage.cache_write_1h_tokens = 1;
    usage.web_search_requests = 2;
    assert_eq!(usage.cache_write_5m_tokens(), 2);
    assert_eq!(prices.cost_micros(&usage), Some(120_006));
    usage.input_tokens += 1;
    assert_eq!(prices.cost_micros(&usage), Some(220_003));
    assert_eq!(
        Model::new("local/unpriced", 4000, 100).estimate_cost(&usage),
        None
    );
}

#[tokio::test]
async fn runtime_rejects_pdf_for_a_registered_model_in_both_generate_paths() {
    let registry = Arc::new(ModelRegistry::default());
    registry
        .register(ModelInfo {
            pdf_input: Some(false),
            ..ModelInfo::new("local/text")
        })
        .unwrap();
    let runtime = Agenkit::builder()
        .model_registry(registry)
        .provider(MockProvider::new("local").default_text("fixture"))
        .default_model("local/text")
        .build()
        .unwrap();
    let message = || {
        Message::new(
            Role::User,
            Content::from_parts(vec![ContentPart::Media(MediaPart {
                media_type: "application/pdf".into(),
                data_base64: Some("JVBERg==".into()),
                url: None,
                name: None,
            })]),
        )
    };
    let error = runtime
        .ai()
        .message(message())
        .generate_text()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("does not accept PDF"));
    let error = runtime
        .ai()
        .message(message())
        .stream_text()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("does not accept PDF"));
}

#[derive(Clone, Default)]
struct Catalogue {
    requests: Arc<AtomicUsize>,
    revalidated: Arc<AtomicUsize>,
    failing: Arc<AtomicU8>,
    /// Milliseconds to wait before answering.
    delay: Arc<AtomicUsize>,
}

async fn catalogue(State(catalogue): State<Catalogue>, headers: HeaderMap) -> Response {
    catalogue.requests.fetch_add(1, Ordering::Relaxed);
    let delay = catalogue.delay.load(Ordering::Relaxed) as u64;
    tokio::time::sleep(Duration::from_millis(delay)).await;
    if catalogue.failing.load(Ordering::Relaxed) == 1 {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if headers
        .get("if-none-match")
        .is_some_and(|value| value == "\"v1\"")
    {
        catalogue.revalidated.fetch_add(1, Ordering::Relaxed);
        return StatusCode::NOT_MODIFIED.into_response();
    }
    let body = json!({
        "anthropic":{"models":{
            "listed":{"release_date":"2026-01-01","tool_call":true,
                "limit":{"context":1_000_000,"input":900_000,"output":128_000},
                "reasoning":true,"reasoning_options":[{"type":"effort","values":["low","high"]}],
                "cost":{"input":5,"output":25,"cache_read":0.5,"cache_write":6.25,
                    "tiers":[
                        {"input":20,"output":50,"tier":{"type":"context","size":500_000}},
                        {"input":10,"output":40,"tier":{"type":"context","size":200_000}}
                    ]}},
            "toggled":{"limit":{"context":200_000,"output":64_000},"reasoning":true,
                "reasoning_options":[{"type":"toggle"},{"type":"budget_tokens","min":1024}]}
        }}
    });
    ([("etag", "\"v1\"")], Json(body)).into_response()
}

async fn catalogue_server(state: Catalogue) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/api.json", get(catalogue))
        .with_state(state);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("{base}/api.json"), server)
}

#[tokio::test]
async fn catalogue_is_cached_revalidated_and_read_once_per_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("models.dev").join("api.json");
    let state = Catalogue::default();
    let (url, server) = catalogue_server(state.clone()).await;
    let source = || Arc::new(ModelsDev::with_url(&url).unwrap().with_cache_file(&file));
    let community = source();
    let registry = ModelRegistry::builder()
        .model_source(community.clone())
        .price_source(community)
        .build();

    let report = registry.refresh().await;
    assert!(report.failures.is_empty());
    // The model list and the prices share one request.
    assert_eq!(state.requests.load(Ordering::Relaxed), 1);
    assert!(file.is_file());
    let etag = directory.path().join("models.dev").join("api.json.etag");
    assert_eq!(std::fs::read_to_string(&etag).unwrap(), "\"v1\"");

    let listed = registry.lookup(&"anthropic/listed".into()).unwrap();
    assert_eq!(listed.context_window, Some(1_000_000));
    assert_eq!(listed.max_input, Some(900_000));
    assert_eq!(listed.max_output, Some(128_000));
    assert_eq!(
        listed.thinking_style,
        Some(snout::server::ThinkingStyle::Adaptive)
    );
    // Options without a toggle: the model always reasons.
    assert_eq!(listed.thinking_can_disable, Some(false));
    let tiers = &listed.pricing.as_ref().unwrap().tiers;
    assert_eq!(tiers.len(), 3);
    assert_eq!(
        (tiers[0].up_to_prompt_tokens, tiers[0].input),
        (Some(200_000), Some(5.0))
    );
    assert_eq!(
        (tiers[1].up_to_prompt_tokens, tiers[1].input),
        (Some(500_000), Some(10.0))
    );
    assert_eq!(
        (tiers[2].up_to_prompt_tokens, tiers[2].input),
        (None, Some(20.0))
    );
    let toggled = registry.lookup(&"anthropic/toggled".into()).unwrap();
    assert_eq!(
        toggled.thinking_style,
        Some(snout::server::ThinkingStyle::Budget)
    );
    assert_eq!(toggled.thinking_can_disable, Some(true));

    // An unchanged catalogue is revalidated, not downloaded again.
    let report = registry.refresh().await;
    assert!(report.failures.is_empty());
    assert_eq!(state.revalidated.load(Ordering::Relaxed), 1);
    assert_eq!(
        registry
            .lookup(&"anthropic/listed".into())
            .unwrap()
            .max_output,
        Some(128_000)
    );

    // A new process that cannot reach the catalogue starts from the copy on
    // disk, then reports later failures.
    state.failing.store(1, Ordering::Relaxed);
    let offline = source();
    let registry = ModelRegistry::builder().model_source(offline).build();
    assert!(registry.refresh().await.failures.is_empty());
    assert_eq!(
        registry
            .lookup(&"anthropic/listed".into())
            .unwrap()
            .context_window,
        Some(1_000_000)
    );
    assert_eq!(registry.refresh().await.failures.len(), 1);
    assert!(registry.lookup(&"anthropic/listed".into()).is_some());
    server.abort();
}

#[tokio::test]
async fn processes_sharing_the_catalogue_file_download_it_once() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("api.json");
    let state = Catalogue::default();
    state.delay.store(300, Ordering::Relaxed);
    let (url, server) = catalogue_server(state.clone()).await;
    // Two sources stand in for two processes: each keeps its own copy in
    // memory, and they share only the file. The one that waits for the other
    // reads the copy it stored.
    let first = ModelsDev::with_url(&url).unwrap().with_cache_file(&file);
    let second = ModelsDev::with_url(&url).unwrap().with_cache_file(&file);
    let (first, second) = tokio::join!(first.list(), second.list());
    assert_eq!(first.unwrap().len(), 2);
    assert_eq!(second.unwrap().len(), 2);
    assert_eq!(state.requests.load(Ordering::Relaxed), 1);
    assert!(directory.path().join("api.json.lock").is_file());
    server.abort();
}

#[tokio::test]
async fn catalogue_first_takes_limits_from_the_catalogue_and_shapes_from_the_provider() {
    let provider_row = |id: &str| ModelInfo {
        context_window: Some(100),
        max_output: Some(10),
        thinking_style: Some(snout::server::ThinkingStyle::Budget),
        ..ModelInfo::new(id)
    };
    let provider = Arc::new(Listing::new(
        "anthropic",
        vec![
            provider_row("anthropic/both"),
            provider_row("anthropic/provider-only"),
        ],
    ));
    let community = Arc::new(Listing {
        fallback: true,
        ..Listing::new(
            "models.dev",
            vec![
                ModelInfo {
                    context_window: Some(1_000_000),
                    max_output: Some(128_000),
                    thinking_style: Some(snout::server::ThinkingStyle::Adaptive),
                    ..ModelInfo::new("anthropic/both")
                },
                ModelInfo {
                    context_window: Some(5),
                    ..ModelInfo::new("anthropic/catalogue-only")
                },
            ],
        )
    });
    let build = |limits: bool| {
        let builder = ModelRegistry::builder()
            .model_source(community.clone())
            .model_source(provider.clone())
            .catalogue_first();
        if limits {
            builder.provider_limits().build()
        } else {
            builder.build()
        }
    };

    let registry = build(false);
    assert!(registry.refresh().await.failures.is_empty());
    let both = registry.lookup(&"anthropic/both".into()).unwrap();
    assert_eq!(both.context_window, Some(1_000_000));
    assert_eq!(both.max_output, Some(128_000));
    // The provider's API says which request shape it accepts.
    assert_eq!(
        both.thinking_style,
        Some(snout::server::ThinkingStyle::Budget)
    );
    let provider_only = registry.lookup(&"anthropic/provider-only".into()).unwrap();
    assert_eq!(provider_only.context_window, None);
    assert_eq!(provider_only.max_output, None);
    // Only the provider's list says which models it serves.
    let served: Vec<_> = registry
        .provider_models("anthropic")
        .iter()
        .map(|model| model.id.to_string())
        .collect();
    assert_eq!(served, ["anthropic/both", "anthropic/provider-only"]);

    let registry = build(true);
    assert!(registry.refresh().await.failures.is_empty());
    let both = registry.lookup(&"anthropic/both".into()).unwrap();
    assert_eq!(both.context_window, Some(1_000_000));
    let provider_only = registry.lookup(&"anthropic/provider-only".into()).unwrap();
    assert_eq!(provider_only.context_window, Some(100));
    assert_eq!(provider_only.max_output, Some(10));
}
