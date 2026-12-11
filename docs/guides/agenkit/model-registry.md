# Live model registry

The host owns an `Arc<ModelRegistry>` and supplies it to `Agenkit::builder().model_registry(...)`. The default registry starts empty. A `ModelRef` remains a string alias such as `"anthropic/claude-opus-5-5"`. Generation resolves metadata once per request and reuses it for media and tool checks, reasoning controls, context windows, and usage accounting. Missing limits and capabilities leave those decisions to the provider.

```rust
use std::sync::Arc;
use agk::server::{
    Agenkit, DEFAULT_MODEL_REFRESH_INTERVAL, FilePrices, Model, ModelRegistry,
};
use agk_anthropic::AnthropicProvider;

// The host creates state_dir before building the registry.
let provider = AnthropicProvider::from_env("anthropic")?;
let registry = Arc::new(
    ModelRegistry::builder()
        .model_source(Arc::new(provider.model_source()?))
        .price_source(Arc::new(FilePrices::new("model-prices.toml")))
        .with_cache_file(state_dir.join("model-registry.json"))
        .build(),
);
registry.register(Model::new("local/coder", 65_536, 8_192))?;
let report = registry.refresh().await;
let refresher = registry.spawn_refresher(DEFAULT_MODEL_REFRESH_INTERVAL);
let agenkit = Agenkit::builder()
    .provider(provider)
    .model_registry(registry.clone())
    .default_model("anthropic/claude-opus-5-5")
    .build()?;
# let _ = (report, refresher, agenkit);
```

Anthropic discovery is exposed by `AnthropicProvider::model_source()` and `AnthropicModelSource`. The latter also has `get` for one native model ID. `agk_oai::GeminiModelSource` reads Google's native model listing. `OpenAiModelSource` supplies IDs and creation dates from compatible endpoints. `OpenRouterModelSource` implements both `ModelSource` and `PriceSource`. `ModelsDev` implements both traits as an opt-in community fallback. Hosts can implement either async trait for their own feeds.

`lookup(&ModelRef)` returns an `Option<Arc<Model>>` from memory. It checks the full alias and supports a bare name such as `"gpt-4o"`. If multiple aliases share a bare name, source entries take precedence over manual-only aliases. Manual metadata takes precedence. Provider sources fill unknown fields in builder order, followed by community sources. Manual pricing overrides source prices. Price sources match full aliases, with earlier sources taking precedence and community rates last. A price file can describe a model whose limits and capabilities are still unknown.

`refresh()` reports model and price counts, failures, and newly seen IDs. Successful feeds replace their previous rows. Failed feeds retain their last good data. Built-in HTTP sources cap the body size, paginate within model-count limits, and send credentials in sensitive headers. A miss can refresh the selected provider at most once per model per ten minutes. The caller waits up to two seconds while that refresh can continue in the background. The periodic refresh interval defaults to six hours. The cache file restores the last successful source data at startup and is replaced atomically. Apply manual registrations from host configuration at each startup.

`newer_than(&ModelRef)` reports later models in the same provider and family when creation dates are available. It uses a provider-supplied family where available, then derives a family from Claude's named line, Gemini's variant, or the prefix before a hyphenated numeric version. Routed models also match their upstream namespace. OpenRouter entries can use explicitly advertised upstream reasoning controls when their own listing omits those fields. The host chooses whether to change models.

## Host prices

`FilePrices` reloads the file on each refresh. JSON uses a top-level `models` object mapping full aliases to price records. TOML uses the same structure. Rates in each tier are USD per million tokens. `up_to_prompt_tokens` is inclusive and counts uncached input, cache reads, and cache writes. Omit the limit for the final tier. `web_search_per_1k` is USD per thousand requests. Omitted rates remain unknown. The values below are illustrative.

```toml
[models."local/coder"]
web_search_per_1k = 10.0

[[models."local/coder".tiers]]
up_to_prompt_tokens = 100000
input = 1.0
output = 5.0
cache_read = 0.1
cache_write_5m = 1.25
cache_write_1h = 2.0

[[models."local/coder".tiers]]
input = 2.0
output = 8.0
cache_read = 0.2
cache_write_5m = 2.5
cache_write_1h = 4.0
```

`Pricing::cost_micros(&Usage)` returns the charge for one model call in integer USD micro-dollars, rounded up. `Model::estimate_cost(&Usage)` converts it to the runtime's `CostEstimate` type. Either returns `None` if a rate needed by that call is unknown. Use `Usage::cache_write_5m_tokens()` for writes whose lifetime is five minutes or unspecified. The one-hour subset is `Usage::cache_write_1h_tokens` and the aggregate remains `Usage::cache_creation_tokens`. Price each call before summing across a turn, since calls can fall into different tiers.

## CLI discovery and cache

`agk models --provider <provider>` writes JSON to stdout. Each entry's `newer` array lists IDs returned by `ModelRegistry::newer_than`. Use `--all` to include every model in the provider's listing, with dated models newest first. `--table` shows ID, context, max output, thinking style, vision, PDF, input and output prices in USD per million tokens, and creation date. It drops columns from the right as width decreases. Slash-separated rates follow the configured tier order.

`--refresh` waits up to 30 seconds for a fetch and saves successful results. It writes the model count, priced count, new IDs, and source failures to stderr. A missing key error names the provider and gives the matching `agk auth set <provider>` command.

AGK stores each listing in `models/<provider>-<first 12 hex digits of SHA-256 of the base URL>.json` under the cache directory. It uses `AGK_CACHE_DIR` when set. On Unix it otherwise uses `$XDG_CACHE_HOME/agk` for an absolute XDG path, then `~/.cache/agk`. On Windows the default is `%LOCALAPPDATA%\agk\cache`. Unix cache directories and files use modes `0700` and `0600`. Cache names depend on the provider and endpoint. Credentials stay in the provider's credential store or configured credential source.

A listing younger than six hours loads immediately and refreshes in the background. For an older or missing list, startup waits up to two seconds while the fetch continues. The TUI, ACP, and MCP also refresh every six hours. If a provider is offline, AGK uses the last successful list. The TUI remembers newer-model notices in `newer-model-notices.json` in the config directory and shows at most one per selected model per UTC day. The user chooses when to switch models.

The CLI looks for prices in this order.

1. `--model-prices PATH`
2. `AGK_MODEL_PRICES`
3. `prices.toml` in the AGK config directory
4. `prices.json` in the AGK config directory

The config directory is `AGK_CONFIG_DIR` when set. Otherwise it is `$XDG_CONFIG_HOME/agk` for an absolute XDG path or `~/.config/agk` on Unix, and `%APPDATA%\agk` on Windows. CLI price files are read at startup and reloaded on refresh. Enable Models.dev with `--models-dev` or `AGK_MODELS_DEV=1`.
