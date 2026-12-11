use std::io::Read;
use std::path::PathBuf;

use agk_core::{AgenkitError, AgenkitResult, ModelRef, ProviderFailure};
use async_trait::async_trait;
use reqwest::{Client, Url, header::HeaderValue};
use serde::Deserialize;
use serde_json::Value;

use super::model_registry::{MAX_MODELS, MAX_RESPONSE_BYTES, SOURCE_TIMEOUT};
use super::{ModelInfo, ModelSource, PriceSource, PriceTier, Pricing, SecretString, ThinkingStyle};

/// Shared bounded HTTP transport for provider model discovery.
#[doc(hidden)]
pub struct ModelDiscoveryHttp {
    client: Client,
    endpoint: Url,
}

impl ModelDiscoveryHttp {
    pub fn new(base: &str, append_models: bool) -> AgenkitResult<Self> {
        let mut endpoint = Url::parse(base).map_err(|_| error("invalid endpoint"))?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(error("invalid endpoint"));
        }
        if append_models {
            endpoint
                .path_segments_mut()
                .map_err(|_| error("invalid endpoint"))?
                .pop_if_empty()
                .push("models");
        }
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(SOURCE_TIMEOUT)
            .build()
            .map_err(|_| error("could not initialize HTTP"))?;
        Ok(Self { client, endpoint })
    }

    pub async fn get(
        &self,
        id: Option<&str>,
        query: &[(&str, &str)],
        key: Option<(&str, &SecretString)>,
        version: Option<&str>,
    ) -> AgenkitResult<Value> {
        let mut url = self.endpoint.clone();
        if let Some(id) = id {
            if matches!(id, "." | "..") || id.is_empty() {
                return Err(error("invalid model id"));
            }
            url.path_segments_mut()
                .map_err(|_| error("invalid endpoint"))?
                .push(id);
        }
        let mut request = self.client.get(url).query(query);
        if let Some((header, secret)) = key {
            request = if header == "authorization" {
                request.bearer_auth(secret.expose())
            } else {
                let mut value = HeaderValue::from_str(secret.expose())
                    .map_err(|_| error("invalid credential header"))?;
                value.set_sensitive(true);
                request.header(header, value)
            };
        }
        if let Some(version) = version {
            request = request.header("anthropic-version", version);
        }
        let mut response = request.send().await.map_err(discovery_http_error)?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            if matches!(status, 408 | 504) {
                return Err(AgenkitError::provider_failure(
                    ProviderFailure::RequestTimedOut,
                ));
            }
            return Err(error(format!("HTTP {status}")));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(discovery_http_error)? {
            if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
                return Err(error("response exceeds byte limit"));
            }
            body.extend(chunk);
        }
        let data = serde_json::from_slice(&body).map_err(|_| error("invalid JSON response"))?;
        if let Some((_, secret)) = key
            && !secret.expose().is_empty()
            && contains_secret(&data, secret.expose())
        {
            return Err(error("response reflected credentials"));
        }
        Ok(data)
    }
}

fn contains_secret(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(value) => value.contains(secret),
        Value::Array(values) => values.iter().any(|value| contains_secret(value, secret)),
        Value::Object(values) => values
            .iter()
            .any(|(key, value)| key.contains(secret) || contains_secret(value, secret)),
        _ => false,
    }
}

fn discovery_http_error(error: reqwest::Error) -> AgenkitError {
    if error.is_timeout() {
        AgenkitError::provider_failure(ProviderFailure::RequestTimedOut)
    } else {
        AgenkitError::provider("model discovery: request failed")
    }
}

fn error(message: impl std::fmt::Display) -> AgenkitError {
    AgenkitError::provider(format!("model discovery: {message}"))
}

#[doc(hidden)]
pub fn model_rows<'a>(
    document: &'a Value,
    field: &str,
    already_loaded: usize,
) -> AgenkitResult<&'a [Value]> {
    let rows = document[field]
        .as_array()
        .ok_or_else(|| error("missing model list"))?;
    if rows.len() > MAX_MODELS.saturating_sub(already_loaded) {
        return Err(error("response exceeds model limit"));
    }
    Ok(rows)
}

#[doc(hidden)]
pub fn model_time(value: &Value) -> Option<i64> {
    let time = value.as_str()?;
    chrono::DateTime::parse_from_rfc3339(time)
        .ok()
        .map(|date| date.timestamp())
        .or_else(|| {
            chrono::NaiveDate::parse_from_str(time, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|date| date.and_utc().timestamp())
        })
}

#[doc(hidden)]
pub fn model_limit(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|limit| u32::try_from(limit).ok())
        .filter(|limit| *limit != 0)
}

/// OpenAI-compatible discovery. The model endpoint supplies IDs and dates.
pub struct OpenAiModelSource {
    provider: String,
    http: ModelDiscoveryHttp,
    key: Option<SecretString>,
}

impl OpenAiModelSource {
    pub fn new(
        provider: impl Into<String>,
        base: &str,
        key: Option<SecretString>,
    ) -> AgenkitResult<Self> {
        Ok(Self {
            provider: provider.into(),
            http: ModelDiscoveryHttp::new(base, true)?,
            key,
        })
    }
}

#[async_trait]
impl ModelSource for OpenAiModelSource {
    fn provider(&self) -> &str {
        &self.provider
    }
    async fn list(&self) -> AgenkitResult<Vec<ModelInfo>> {
        let doc = self
            .http
            .get(
                None,
                &[],
                self.key.as_ref().map(|key| ("authorization", key)),
                None,
            )
            .await?;
        Ok(model_rows(&doc, "data", 0)?
            .iter()
            .filter_map(|row| {
                let id = row["id"].as_str()?;
                Some(ModelInfo {
                    created_at: row["created"].as_i64(),
                    ..ModelInfo::new(qualified(&self.provider, id))
                })
            })
            .collect())
    }
}

fn qualified(provider: &str, id: &str) -> String {
    if id
        .split_once('/')
        .is_some_and(|(prefix, _)| prefix == provider)
    {
        id.to_owned()
    } else {
        format!("{provider}/{id}")
    }
}

/// OpenRouter's model and price feed.
pub struct OpenRouterModelSource {
    http: ModelDiscoveryHttp,
    key: Option<SecretString>,
}

impl OpenRouterModelSource {
    pub fn new(base: &str, key: Option<SecretString>) -> AgenkitResult<Self> {
        Ok(Self {
            http: ModelDiscoveryHttp::new(base, true)?,
            key,
        })
    }

    async fn rows(&self) -> AgenkitResult<Vec<Value>> {
        let mut rows = Vec::new();
        loop {
            let offset = rows.len().to_string();
            let query = if rows.is_empty() {
                Vec::new()
            } else {
                vec![("offset", offset.as_str())]
            };
            let doc = self
                .http
                .get(
                    None,
                    &query,
                    self.key.as_ref().map(|key| ("authorization", key)),
                    None,
                )
                .await?;
            let page = model_rows(&doc, "data", rows.len())?;
            if page.is_empty() && !rows.is_empty() {
                return Err(error("incomplete OpenRouter model pagination"));
            }
            rows.extend(page.iter().cloned());
            if doc["total_count"]
                .as_u64()
                .is_none_or(|total| total <= rows.len() as u64)
            {
                return Ok(rows);
            }
            if page.is_empty() || rows.len() >= MAX_MODELS {
                return Err(error("invalid OpenRouter model pagination"));
            }
        }
    }
}

fn router_id(id: &str) -> String {
    // Official IDs already contain an author. A compatible endpoint may also
    // prepend the AGK provider namespace. Keep official "openrouter/auto".
    let raw = id
        .strip_prefix("openrouter/")
        .filter(|id| id.contains('/'))
        .unwrap_or(id);
    format!("openrouter/{raw}")
}

fn has(haystack: &Value, needles: &[&str]) -> Option<bool> {
    haystack.as_array().map(|items| {
        items
            .iter()
            .any(|item| item.as_str().is_some_and(|item| needles.contains(&item)))
    })
}

#[async_trait]
impl ModelSource for OpenRouterModelSource {
    fn provider(&self) -> &str {
        "openrouter"
    }
    async fn list(&self) -> AgenkitResult<Vec<ModelInfo>> {
        Ok(self
            .rows()
            .await?
            .iter()
            .filter_map(|row| {
                let id = row["id"].as_str()?;
                let inputs = &row["architecture"]["input_modalities"];
                let outputs = &row["architecture"]["output_modalities"];
                let params = &row["supported_parameters"];
                let budget = has(params, &["reasoning.max_tokens"]);
                Some(ModelInfo {
                    display_name: row["name"].as_str().map(str::to_owned),
                    created_at: row["created"].as_i64(),
                    context_window: model_limit(&row["context_length"])
                        .or_else(|| model_limit(&row["top_provider"]["context_length"])),
                    max_output: model_limit(&row["top_provider"]["max_completion_tokens"]),
                    vision: has(inputs, &["image"]),
                    pdf_input: has(inputs, &["file", "pdf"]),
                    audio_input: has(inputs, &["audio"]),
                    image_output: has(outputs, &["image"]),
                    audio_output: has(outputs, &["audio"]),
                    chat: has(outputs, &["text"]),
                    deprecated: row["expiration_date"]
                        .as_str()
                        .map(|date| !date.trim().is_empty()),
                    tools: has(params, &["tools", "functions"]),
                    structured_output: has(params, &["structured_outputs"]),
                    reasoning: has(
                        params,
                        &["reasoning", "include_reasoning", "reasoning_effort"],
                    ),
                    thinking_style: (budget == Some(true)).then_some(ThinkingStyle::Budget),
                    web_search: has(params, &["web_search_options"]),
                    ..ModelInfo::new(router_id(id))
                })
            })
            .collect())
    }
}

#[async_trait]
impl PriceSource for OpenRouterModelSource {
    fn provider(&self) -> Option<&str> {
        Some("openrouter")
    }

    async fn prices(&self) -> AgenkitResult<Vec<(ModelRef, Pricing)>> {
        Ok(self
            .rows()
            .await?
            .iter()
            .filter_map(|row| {
                let price = row.get("pricing")?;
                let rate = |field: &str| {
                    price[field]
                        .as_str()?
                        .parse::<f64>()
                        .ok()
                        .filter(|rate| rate.is_finite() && *rate >= 0.0)
                };
                Some((
                    ModelRef::new(router_id(row["id"].as_str()?)),
                    Pricing {
                        tiers: vec![PriceTier {
                            input: Some(rate("prompt")? * 1_000_000.0),
                            output: Some(rate("completion")? * 1_000_000.0),
                            cache_read: rate("input_cache_read").map(|rate| rate * 1_000_000.0),
                            cache_write_5m: rate("input_cache_write")
                                .map(|rate| rate * 1_000_000.0),
                            ..PriceTier::default()
                        }],
                        web_search_per_1k: rate("web_search").map(|rate| rate * 1_000.0),
                    },
                ))
            })
            .collect())
    }
}

/// Opt-in community metadata and prices. Always lower precedence than other sources.
pub struct ModelsDev {
    http: ModelDiscoveryHttp,
}

impl ModelsDev {
    pub fn new() -> AgenkitResult<Self> {
        Self::with_url("https://models.dev/api.json")
    }

    pub fn with_url(url: &str) -> AgenkitResult<Self> {
        Ok(Self {
            http: ModelDiscoveryHttp::new(url, false)?,
        })
    }

    async fn rows(&self) -> AgenkitResult<Vec<(String, Value)>> {
        let doc = self.http.get(None, &[], None, None).await?;
        let providers = doc
            .as_object()
            .ok_or_else(|| error("missing provider list"))?;
        let mut rows = Vec::new();
        for (provider, entry) in providers {
            let Some(models) = entry["models"].as_object() else {
                continue;
            };
            if models.len() > MAX_MODELS.saturating_sub(rows.len()) {
                return Err(error("response exceeds model limit"));
            }
            let provider = match provider.as_str() {
                "google" => "gemini",
                "alibaba" | "alibaba-cn" => "qwen",
                other => other,
            };
            rows.extend(
                models
                    .iter()
                    .map(|(id, model)| (format!("{provider}/{id}"), model.clone())),
            );
        }
        Ok(rows)
    }
}

#[async_trait]
impl ModelSource for ModelsDev {
    fn provider(&self) -> &str {
        "models.dev"
    }
    fn fallback(&self) -> bool {
        true
    }

    async fn list(&self) -> AgenkitResult<Vec<ModelInfo>> {
        Ok(self
            .rows()
            .await?
            .into_iter()
            .map(|(id, row)| {
                let inputs = &row["modalities"]["input"];
                let outputs = &row["modalities"]["output"];
                let reasoning = row["reasoning_options"].as_array();
                let option = |kind: &str| {
                    reasoning.and_then(|items| items.iter().find(|item| item["type"] == kind))
                };
                ModelInfo {
                    display_name: row["name"].as_str().map(str::to_owned),
                    family: row["family"].as_str().map(str::to_owned),
                    created_at: model_time(&row["release_date"]),
                    context_window: model_limit(&row["limit"]["context"]),
                    max_output: model_limit(&row["limit"]["output"]),
                    vision: has(inputs, &["image"]),
                    pdf_input: has(inputs, &["pdf"]),
                    audio_input: has(inputs, &["audio"]),
                    image_output: has(outputs, &["image"]),
                    audio_output: has(outputs, &["audio"]),
                    chat: has(outputs, &["text"]),
                    deprecated: row["status"]
                        .as_str()
                        .map(|status| matches!(status, "deprecated" | "retired")),
                    tools: row["tool_call"].as_bool(),
                    structured_output: row["structured_output"].as_bool(),
                    reasoning: row["reasoning"].as_bool(),
                    thinking_style: option("budget_tokens").map(|_| ThinkingStyle::Budget),
                    thinking_can_disable: option("toggle").map(|_| true),
                    effort_levels: option("effort")
                        .and_then(|option| option["values"].as_array())
                        .map(|values| {
                            values
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        }),
                    ..ModelInfo::new(id)
                }
            })
            .collect())
    }
}

#[async_trait]
impl PriceSource for ModelsDev {
    fn fallback(&self) -> bool {
        true
    }
    async fn prices(&self) -> AgenkitResult<Vec<(ModelRef, Pricing)>> {
        Ok(self
            .rows()
            .await?
            .into_iter()
            .filter_map(|(id, row)| {
                let price = row.get("cost")?;
                Some((
                    ModelRef::new(id),
                    Pricing {
                        tiers: vec![PriceTier {
                            input: Some(price["input"].as_f64()?),
                            output: Some(price["output"].as_f64()?),
                            cache_read: price["cache_read"].as_f64(),
                            cache_write_5m: price["cache_write"].as_f64(),
                            ..PriceTier::default()
                        }],
                        web_search_per_1k: None,
                    },
                ))
            })
            .collect())
    }
}

/// Reads a host-owned JSON or TOML document on each refresh.
pub struct FilePrices {
    path: PathBuf,
    live_only: bool,
}

impl FilePrices {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            live_only: false,
        }
    }

    /// Load the current file at startup and omit its contents from the registry cache.
    pub fn live_only(mut self) -> Self {
        self.live_only = true;
        self
    }

    fn read(&self) -> AgenkitResult<Vec<(ModelRef, Pricing)>> {
        let file =
            std::fs::File::open(&self.path).map_err(|_| error("could not open price file"))?;
        let mut bytes = Vec::new();
        file.take(MAX_RESPONSE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error("could not read price file"))?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(error("price file exceeds byte limit"));
        }
        let parsed: Option<PriceFile> = if self.path.extension().is_some_and(|ext| ext == "toml") {
            std::str::from_utf8(&bytes)
                .ok()
                .and_then(|content| toml::from_str(content).ok())
        } else {
            serde_json::from_slice(&bytes).ok()
        };
        let parsed = parsed.ok_or_else(|| error("invalid price file"))?;
        if parsed.models.len() > MAX_MODELS {
            return Err(error("price file exceeds model limit"));
        }
        Ok(parsed
            .models
            .into_iter()
            .map(|(id, price)| (ModelRef::new(id), price))
            .collect())
    }
}

#[derive(Deserialize)]
struct PriceFile {
    models: std::collections::BTreeMap<String, Pricing>,
}

#[async_trait]
impl PriceSource for FilePrices {
    fn initial_prices(&self) -> Option<AgenkitResult<Vec<(ModelRef, Pricing)>>> {
        self.live_only.then(|| self.read())
    }

    fn cacheable(&self) -> bool {
        !self.live_only
    }

    async fn prices(&self) -> AgenkitResult<Vec<(ModelRef, Pricing)>> {
        let prices = Self::new(&self.path);
        tokio::task::spawn_blocking(move || prices.read())
            .await
            .map_err(|_| error("could not load price file"))?
    }
}
