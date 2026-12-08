use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use agk::server::catalog;
use agk_core::ModelRef;
use reqwest::header::HeaderValue;
use serde_json::Value;
use url::Url;

use super::{ProviderArg, ProviderEnvFile, ProviderOptions};
use crate::settings::ModelListing;

mod lifecycle;

pub(super) const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
const CATALOGUE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_MODELS: usize = 1000;
const MAX_ID_BYTES: usize = 192;

/// Enrich the interactive account's model list before opening its ACP session.
/// An explicit allowlist is enforced by the normal session configuration path.
pub(super) async fn discover(options: &mut ProviderOptions) {
    let provider = options.provider();
    if provider == ProviderArg::Mock {
        return;
    }
    let Ok(env) = options.read_env_file() else {
        return;
    };
    let Ok(configured) = options.models(&env) else {
        return;
    };
    let models = tokio::time::timeout(CATALOGUE_TIMEOUT, fetch(provider, &env))
        .await
        .ok()
        .flatten()
        .map_or_else(
            || bundled(provider),
            |(models, listing)| {
                options.model_listing = listing;
                models
            },
        );
    let mut seen: HashSet<_> = configured.into_iter().collect();
    for model in models {
        if seen.insert(model.clone()) {
            options.allow_model.push(model);
        }
    }
}

async fn fetch(
    provider: ProviderArg,
    env: &ProviderEnvFile,
) -> Option<(Vec<String>, BTreeMap<String, ModelListing>)> {
    let key = env.key(provider).ok()?;
    let endpoint = model_endpoint(provider, provider.configured_base_url(env).as_deref())?;
    let official = official_endpoint(provider, &endpoint);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let mut request = client.get(endpoint);
    if provider == ProviderArg::Anthropic {
        let mut header = HeaderValue::from_str(key.expose()).ok()?;
        header.set_sensitive(true);
        request = request.header("x-api-key", header).header(
            "anthropic-version",
            agk_anthropic::DEFAULT_ANTHROPIC_VERSION,
        );
    } else {
        request = request.bearer_auth(key.expose());
    }
    let mut response = request.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
            return None;
        }
        body.extend(chunk);
    }
    let document = serde_json::from_slice(&body).ok()?;
    let models = listed_models(provider, &document, official)?;
    let included: HashSet<_> = models.iter().map(String::as_str).collect();
    let listing = document["data"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let id = model_alias(provider, entry["id"].as_str()?, official)?;
            if !included.contains(id.as_str()) {
                return None;
            }
            Some((id, listing_details(entry)))
        })
        .collect();
    Some((models, listing))
}

fn listing_details(entry: &Value) -> ModelListing {
    ModelListing {
        context: ["context_length", "inputTokenLimit", "max_input_tokens"]
            .iter()
            .filter_map(|key| entry[key].as_u64())
            .find(|limit| *limit > 0),
        images: entry["architecture"]["input_modalities"]
            .as_array()
            .map(|items| items.iter().any(|item| item == "image")),
        reasoning: entry["thinking"].as_bool().or_else(|| {
            entry["supported_parameters"].as_array().map(|items| {
                items
                    .iter()
                    .any(|item| item == "reasoning" || item == "include_reasoning")
            })
        }),
    }
}

fn official_endpoint(provider: ProviderArg, endpoint: &Url) -> bool {
    let host = endpoint.host_str().unwrap_or_default();
    match provider {
        ProviderArg::OpenAi => host == "api.openai.com",
        ProviderArg::Anthropic => host == "api.anthropic.com",
        ProviderArg::Gemini => host == "generativelanguage.googleapis.com",
        ProviderArg::OpenRouter => matches!(host, "openrouter.ai" | "eu.openrouter.ai"),
        ProviderArg::Qwen => host.ends_with(".aliyuncs.com"),
        ProviderArg::Mock => false,
    }
}

/// Keep legacy CLI defaults for script callers, while new interactive
/// accounts on the official services start with a supported Chat model.
pub(super) fn interactive_default(
    options: &ProviderOptions,
    env: &ProviderEnvFile,
) -> Option<&'static str> {
    let provider = options.provider();
    if options.model.is_some()
        || !options.allow_model.is_empty()
        || env.model.is_some()
        || provider
            .env_prefix()
            .is_some_and(|prefix| std::env::var_os(format!("{prefix}MODEL")).is_some())
    {
        return None;
    }
    let endpoint = model_endpoint(provider, provider.configured_base_url(env).as_deref())?;
    if !official_endpoint(provider, &endpoint) {
        return None;
    }
    match provider {
        ProviderArg::OpenAi => Some("gpt-5.4-mini"),
        ProviderArg::OpenRouter => Some("openai/gpt-5.4-mini"),
        _ => None,
    }
}

fn model_endpoint(provider: ProviderArg, configured_base_url: Option<&str>) -> Option<Url> {
    let base = configured_base_url.or_else(|| provider.default_base_url())?;
    let mut url = Url::parse(base).ok()?;
    // Discovery uses the provider's configured origin and never follows a
    // redirect or a URL supplied by the catalogue.
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let openrouter = provider == ProviderArg::OpenRouter
        && matches!(url.host_str(), Some("openrouter.ai" | "eu.openrouter.ai"));
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments.pop_if_empty().push("models");
        if openrouter {
            segments.push("user");
        }
    }
    if provider == ProviderArg::Anthropic {
        url.query_pairs_mut().append_pair("limit", "1000");
    }
    Some(url)
}

fn listed_models(provider: ProviderArg, document: &Value, official: bool) -> Option<Vec<String>> {
    let entries = document.get("data")?.as_array()?;
    // OpenAI's list reports IDs for multiple API surfaces without capability
    // fields. The bundled catalogue identifies its chat models.
    let known_chat: Option<HashSet<_>> = (official && provider == ProviderArg::OpenAi)
        .then(|| bundled(provider).into_iter().collect());
    let mut seen = HashSet::new();
    let models = entries
        .iter()
        .filter(|entry| !lifecycle::marked_for_retirement(provider, entry))
        .filter(|entry| {
            entry["architecture"]["output_modalities"]
                .as_array()
                .is_none_or(|modalities| modalities.iter().any(|modality| modality == "text"))
        })
        .filter_map(|entry| model_alias(provider, entry["id"].as_str()?, official))
        .filter(|id| {
            known_chat
                .as_ref()
                .is_none_or(|known| known.contains(id) || newer_openai_chat(id))
        })
        .filter(|id| seen.insert(id.clone()))
        .take(MAX_MODELS)
        .collect();
    Some(models)
}

fn model_alias(provider: ProviderArg, id: &str, official: bool) -> Option<String> {
    let namespace = provider.model_namespace();
    let id = if provider == ProviderArg::Gemini {
        id.strip_prefix("models/").unwrap_or(id)
    } else {
        id
    };
    let id = id
        .strip_prefix(namespace)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| provider != ProviderArg::OpenRouter || rest.contains('/'))
        .unwrap_or(id);
    if id.is_empty()
        || id.len() > MAX_ID_BYTES
        || id.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || agenkitty_core::looks_like_secret(id)
    {
        return None;
    }
    if provider == ProviderArg::OpenRouter
        && !id.split_once('/').is_some_and(|(author, model)| {
            !author.is_empty() && !model.is_empty() && !model.contains('/')
        })
    {
        return None;
    }
    if official && (uses_specialized_api(provider, id) || lifecycle::outdated_id(provider, id)) {
        return None;
    }
    let alias = format!("{namespace}/{id}");
    if official
        && catalog::model_capabilities(&ModelRef::new(&alias)).is_some_and(|caps| caps.deprecated)
    {
        return None;
    }
    catalog::lookup_generation(&ModelRef::new(alias.as_str()))
        .is_none()
        .then_some(alias)
}

fn newer_openai_chat(id: &str) -> bool {
    // These current families expose Chat Completions. Some models in the
    // registry (including Pro variants) only expose the Responses API.
    let model = ModelRef::new(id);
    let is_chat = matches!(
        model.model(),
        "gpt-5.4-mini" | "gpt-5.4" | "gpt-5.5" | "gpt-6.2-sol"
    );
    is_chat && catalog::model_capabilities(&model).is_some()
}

/// Gemini and Model Studio include models for other APIs in their listings.
/// Apply their published model family conventions only on their own endpoints.
fn uses_specialized_api(provider: ProviderArg, id: &str) -> bool {
    match provider {
        ProviderArg::Gemini => {
            [
                "nano-banana",
                "gemini-nano-banana",
                "gemini-omni-",
                "imagen-",
                "veo-",
                "lyria-",
                "deep-research-",
                "antigravity-",
                "genie-",
            ]
            .iter()
            .any(|family| id.starts_with(family))
                || matches!(id, "aqa" | "gemini-decision-1")
                || id.starts_with("gemini-")
                    && id.split('-').any(|part| {
                        matches!(
                            part,
                            "image"
                                | "tts"
                                | "embedding"
                                | "live"
                                | "transcribe"
                                | "audio"
                                | "streaming"
                        )
                    })
        }
        ProviderArg::Qwen => {
            id == "decision-model"
                || id.split('-').any(|part| {
                    matches!(
                        part,
                        "image" | "tts" | "asr" | "embedding" | "realtime" | "livetranslate"
                    )
                })
        }
        _ => false,
    }
}

fn bundled(provider: ProviderArg) -> Vec<String> {
    catalog::all()
        .iter()
        .filter(|model| model.id.provider() == Some(provider.model_namespace()))
        .filter(|model| !model.image_output && !model.audio_output)
        .filter(|model| !lifecycle::outdated_id(provider, model.id.model()))
        .filter(|model| catalog::model_capabilities(&model.id).is_none_or(|caps| !caps.deprecated))
        .map(|model| model.id.as_str().to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn discovery_uses_provider_and_gateway_endpoints() {
        let endpoint = |provider, base| model_endpoint(provider, base).unwrap().to_string();
        assert_eq!(
            endpoint(ProviderArg::Gemini, None),
            "https://generativelanguage.googleapis.com/v1beta/openai/models"
        );
        assert_eq!(
            endpoint(ProviderArg::OpenRouter, None),
            "https://openrouter.ai/api/v1/models/user"
        );
        assert_eq!(
            endpoint(ProviderArg::OpenRouter, Some("https://gateway.example/v1/")),
            "https://gateway.example/v1/models"
        );
        assert_eq!(
            endpoint(ProviderArg::Anthropic, None),
            "https://api.anthropic.com/v1/models?limit=1000"
        );
        assert!(
            model_endpoint(ProviderArg::OpenAi, Some("https://user@gateway.example")).is_none()
        );
    }

    #[test]
    fn router_ids_are_normalized_and_non_text_models_are_excluded() {
        let document = json!({
            "data": [
                {"id": "vendor/coder", "architecture": {"output_modalities": ["text"]}},
                {"id": "openrouter/vendor/coder"},
                {"id": "openrouter/auto"},
                {"id": "vendor/image", "architecture": {"output_modalities": ["image"]}},
                {"id": "vendor/invalid\nid"},
                {"id": "missing-author"}
            ]
        });
        assert_eq!(
            listed_models(ProviderArg::OpenRouter, &document, false).unwrap(),
            ["openrouter/vendor/coder", "openrouter/openrouter/auto"]
        );
        assert_eq!(
            listed_models(
                ProviderArg::Gemini,
                &json!({"data": [{"id": "models/gemini-3.8-flash"}]}),
                false
            )
            .unwrap(),
            ["gemini/gemini-3.8-flash"]
        );
    }

    #[test]
    fn official_openai_listing_uses_chat_metadata_and_custom_gateways_keep_model_ids() {
        let document = json!({
            "data": [
                {"id":"gpt-5-mini"},
                {"id":"gpt-5.4-mini"},
                {"id":"text-embedding-3-small"},
                {"id":"vendor/coder"}
            ]
        });
        assert_eq!(
            listed_models(ProviderArg::OpenAi, &document, true).unwrap(),
            ["openai/gpt-5.4-mini"]
        );
        assert!(
            listed_models(ProviderArg::OpenAi, &document, false)
                .unwrap()
                .contains(&"openai/vendor/coder".to_owned())
        );
        assert!(!bundled(ProviderArg::OpenAi).contains(&"openai/gpt-4.1".to_owned()));
    }

    #[test]
    fn direct_catalogues_keep_chat_models_and_exclude_specialized_variants() {
        let gemini = json!({"data": [
            {"id":"models/gemini-3.8-flash"},
            {"id":"models/gemini-3.5-flash-lite"},
            {"id":"models/gemini-3.7-flash"},
            {"id":"models/gemini-3.1-flash-lite-preview"},
            {"id":"models/gemini-2.5-pro"},
            {"id":"models/gemini-3.8-flash-tts"},
            {"id":"models/gemini-3-pro-image-preview"},
            {"id":"models/gemini-nano-banana-2.1"},
            {"id":"models/gemini-embedding-2"}
        ]});
        assert_eq!(
            listed_models(ProviderArg::Gemini, &gemini, true).unwrap(),
            ["gemini/gemini-3.8-flash", "gemini/gemini-3.5-flash-lite"]
        );
        let qwen = json!({"data": [
            {"id":"qwen3.8-omni-flash"},
            {"id":"qwen3.5-plus"},
            {"id":"qwen3.8-omni-flash-realtime"},
            {"id":"qwen-image-3.0"},
            {"id":"qwen-audio-3.0-asr-flash"},
            {"id":"text-embedding-v4"}
        ]});
        assert_eq!(
            listed_models(ProviderArg::Qwen, &qwen, true).unwrap(),
            ["qwen/qwen3.8-omni-flash"]
        );
        assert!(
            listed_models(ProviderArg::Qwen, &qwen, false)
                .unwrap()
                .contains(&"qwen/qwen3.8-omni-flash-realtime".to_owned())
        );
    }

    #[test]
    fn provider_lifecycle_overrides_a_listed_model() {
        let anthropic = json!({"data": [
            {"id":"claude-still-active","lifecycle":"active"},
            {"id":"claude-older","lifecycle":"deprecated"},
            {"id":"claude-very-old","lifecycle":"retired"}
        ]});
        assert_eq!(
            listed_models(ProviderArg::Anthropic, &anthropic, true).unwrap(),
            ["anthropic/claude-still-active"]
        );
        let router = json!({"data": [
            {"id":"vendor/active","expiration_date":null},
            {"id":"vendor/older","expiration_date":"2027-01-01"}
        ]});
        assert_eq!(
            listed_models(ProviderArg::OpenRouter, &router, true).unwrap(),
            ["openrouter/vendor/active"]
        );
    }
}
