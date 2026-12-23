# Live model registry

The host owns an `Arc<ModelRegistry>` and supplies it to `Agenkit::builder().model_registry(...)`. The default registry starts empty. A `ModelRef` remains a string alias such as `"anthropic/claude-opus-5-5"`. Generation resolves metadata once per request and reuses it for media and tool checks, reasoning controls, context windows, and usage accounting. Missing limits and capabilities leave those decisions to the provider.

```rust
use std::sync::Arc;
use snout::server::{
    Agenkit, DEFAULT_MODEL_REFRESH_INTERVAL, FilePrices, Model, ModelRegistry,
};
use snout_anthropic::AnthropicProvider;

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

Anthropic discovery is exposed by `AnthropicProvider::model_source()` and `AnthropicModelSource`. The latter also has `get` for one native model ID. `snout_oai::GeminiModelSource` reads Google's native model listing. `OpenAiModelSource` supplies IDs and creation dates from compatible endpoints. `OpenRouterModelSource` implements both `ModelSource` and `PriceSource`. `ModelsDev` implements both traits as a community fallback. `ModelsDev::only` keeps the rows for the namespaces a host reads. Hosts can implement either async trait for their own feeds.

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

`snout models --provider <provider>` writes JSON to stdout. Each entry's `newer` array lists IDs returned by `ModelRegistry::newer_than`. Use `--all` to include every model in the provider's listing, with dated models newest first. `--table` shows ID, context, max output, thinking style, vision, PDF, input and output prices in USD per million tokens, and creation date. It drops columns from the right as width decreases. Slash-separated rates follow the configured tier order.

`--refresh` fetches now and saves successful results. It writes the model count, priced count, new IDs, and source failures to stderr. A missing key error names the provider and gives the matching `snout auth set <provider>` command.

Snout stores each listing in `models/<provider>-<first 12 hex digits of SHA-256 of the base URL>.json` under the cache directory. It uses `SNOUT_CACHE_DIR` when set. On Unix it otherwise uses `$XDG_CACHE_HOME/snout` for an absolute XDG path, then `~/.cache/snout`. On Windows the default is `%LOCALAPPDATA%\snout\cache`. Unix cache directories and files use modes `0700` and `0600`. Cache names depend on the provider and endpoint. Credentials stay in the provider's credential store or configured credential source.

A saved listing loads immediately, however old, and every launch refreshes it in the background. Only a first run with nothing saved waits for the fetch. The TUI, ACP, and MCP also refresh every hour. If a provider is offline, Snout uses the last successful list. The TUI remembers newer-model notices in `newer-model-notices.json` in the config directory and shows at most one per selected model per UTC day. The user chooses when to switch models.

The CLI looks for prices in this order.

1. `--model-prices PATH`
2. `SNOUT_MODEL_PRICES`
3. `prices.toml` in the Snout config directory
4. `prices.json` in the Snout config directory

The config directory is `SNOUT_CONFIG_DIR` when set. Otherwise it is `$XDG_CONFIG_HOME/snout` for an absolute XDG path or `~/.config/snout` on Unix, and `%APPDATA%\snout` on Windows. CLI price files are read at startup and reloaded on refresh.

Snout was called AGK before. The `AGK_` form of each variable still works when the `SNOUT_` one is unset. If a config, cache, or data folder named `agk` exists and one named `snout` doesn't, Snout keeps using `agk`.

The CLI also reads the Models.dev catalogue, which supplies model limits and details: context, input and output limits, reasoning options, modalities, release dates, and prices, including long-context price tiers. The provider's own list says which models the key can use and wins for the request shapes its API reports, such as thinking style, effort levels, and web search. Limits come from the catalogue only. Pass `--provider-limits` or set `SNOUT_PROVIDER_LIMITS=1` to fill limits the catalogue lacks from the provider's list; an OpenAI-compatible server always uses its own. Turn the catalogue off with `--no-models-dev` or `SNOUT_MODELS_DEV=0`, and the provider's list then supplies everything.

The CLI downloads the catalogue from `https://models.agenkitty.com/api.json`, Snout's mirror of Models.dev. The mirror checks Models.dev for changes every 15 minutes and serves the catalogue unchanged. To use another source in the Models.dev format, such as `https://models.dev/api.json`, pass `--models-url URL` or set `SNOUT_MODELS_URL`.

The CLI stores one copy of the catalogue in `models/catalogue-<first 12 hex digits of SHA-256 of the URL>.json` and keeps its `ETag` beside it. Each refresh sends the `ETag` back, so an unchanged catalogue costs no download. A changed catalogue replaces the file whole. If a refresh fails, the CLI keeps using the copy on disk. Snout processes that share the cache take turns through a lock file beside the copy. When one process downloads a new copy, the others read it from disk instead of asking again.

Catalogue downloads and provider model lists have no size or row limit and no overall time limit. A request stops only when its connection takes more than 15 seconds to open or receives nothing for 60 seconds. Library users can change these limits with `with_timeouts` on each model source, and can cap the download size with `with_byte_limit`.

With no model given by `--model` or `<PROVIDER>_MODEL`, a session uses the model last used with that provider, from `model-history.json` in the config directory, while the provider still lists it. Otherwise it uses the newest chat model in the provider's list, by catalogue release date, preferring models known to use tools.

Anthropic replies may use the model's whole output limit. A model with no known limit gets 32,000 tokens. Requests have no overall time limit unless a library user sets one with `with_request_timeout`. Thinking budgets scale with the model's output limit. `Low` is a sixteenth of the limit, and each level up to `ExtraHigh` doubles the budget, so `ExtraHigh` is half of the limit. `Max` is three quarters, and `Minimal` is the API minimum of 1,024 tokens. The same scale sets the room added for an adaptive model's thinking. The thinking request follows the catalogue: an effort-based model is asked adaptively, a budget-only model with a budget, and a model with no off switch is never told to stop thinking. When Anthropic refuses part of a request, such as adaptive thinking, `display`, or `effort`, Snout sends it again without that part and remembers the lesson in `models/anthropic-refused-<hash of the base URL>.json`, so later requests to that model start in the accepted shape.
