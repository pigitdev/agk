use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use agk::server::{ModelRegistry, OpenAiModelSource, OpenRouterModelSource};
use agk_anthropic::{AnthropicModelSource, DEFAULT_ANTHROPIC_VERSION};
use agk_core::ModelRef;
use agk_oai::GeminiModelSource;

use super::{ProviderArg, ProviderEnvFile, ProviderOptions};

pub(super) const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";

pub(super) fn registry(options: &ProviderOptions, env: &ProviderEnvFile) -> Arc<ModelRegistry> {
    if let Some(registry) = &options.registry {
        return Arc::clone(registry);
    }
    let provider = options.provider();
    let mut builder = ModelRegistry::builder();
    if let Some(path) = &options.model_prices {
        builder = builder.price_source(Arc::new(agk::server::FilePrices::new(path)));
    }

    // Discovery is an optional enrichment. Generation reports key/config errors
    // through its normal path.
    if let Some(base) = provider
        .configured_base_url(env)
        .or_else(|| provider.default_base_url().map(str::to_owned))
        && let Ok(key) = env.key(provider)
    {
        let source: agk_core::AgenkitResult<Arc<dyn agk::server::ModelSource>> = match provider {
            ProviderArg::Anthropic => AnthropicModelSource::with_endpoint(
                "anthropic",
                &base,
                key,
                DEFAULT_ANTHROPIC_VERSION,
            )
            .map(|source| Arc::new(source) as _),
            ProviderArg::Gemini => {
                GeminiModelSource::with_base_url(&base, key).map(|source| Arc::new(source) as _)
            }
            ProviderArg::OpenAi | ProviderArg::Qwen => {
                OpenAiModelSource::new(provider.model_namespace(), &base, Some(key))
                    .map(|source| Arc::new(source) as _)
            }
            ProviderArg::OpenRouter => match OpenRouterModelSource::new(&base, Some(key)) {
                Ok(source) => {
                    let source = Arc::new(source);
                    builder = builder.price_source(source.clone());
                    Ok(source)
                }
                Err(error) => Err(error),
            },
            ProviderArg::Mock => unreachable!("mock has no provider endpoint"),
        };
        if let Ok(source) = source {
            builder = builder.model_source(source);
        }
    }
    if provider != ProviderArg::Mock
        && options.models_dev
        && let Ok(source) = agk::server::ModelsDev::new()
    {
        let source = Arc::new(source);
        builder = builder.model_source(source.clone()).price_source(source);
    }
    Arc::new(builder.build())
}

pub(super) async fn initialize(options: &mut ProviderOptions) {
    if options.registry.is_some() {
        return;
    }
    let Ok(env) = options.read_env_file() else {
        return;
    };
    let registry = registry(options, &env);
    let initial = registry.clone();
    let task = tokio::spawn(async move { initial.refresh().await });
    let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    registry.spawn_refresher(agk::server::DEFAULT_MODEL_REFRESH_INTERVAL);
    options.registry = Some(registry);
}

/// Enrich the interactive list when the host did not supply an explicit allowlist.
pub(super) async fn discover(options: &mut ProviderOptions) {
    initialize(options).await;
    let Ok(env) = options.read_env_file() else {
        return;
    };
    let Ok(configured) = options.models(&env) else {
        return;
    };
    let Some(registry) = &options.registry else {
        return;
    };
    let mut seen: HashSet<_> = configured.into_iter().collect();
    for model in registry.all() {
        let id = model.id.as_str();
        if model.id.provider() == Some(options.provider().model_namespace())
            && model.chat != Some(false)
            && model.image_output != Some(true)
            && model.audio_output != Some(true)
            && model.deprecated != Some(true)
            && !agenkitty_core::looks_like_secret(id)
            && agk::server::lookup_generation(&ModelRef::new(id)).is_none()
            && seen.insert(id.to_owned())
        {
            options.allow_model.push(id.to_owned());
        }
    }
}

/// Keep existing interactive defaults for official services.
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
    let base = provider
        .configured_base_url(env)
        .or_else(|| provider.default_base_url().map(str::to_owned))?;
    let endpoint = url::Url::parse(&base).ok()?;
    match (provider, endpoint.host_str()) {
        (ProviderArg::OpenAi, Some("api.openai.com")) => Some("gpt-5.4-mini"),
        (ProviderArg::OpenRouter, Some("openrouter.ai" | "eu.openrouter.ai")) => {
            Some("openai/gpt-5.4-mini")
        }
        _ => None,
    }
}
