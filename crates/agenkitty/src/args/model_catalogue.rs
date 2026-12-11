use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agk::server::{ModelRegistry, OpenAiModelSource, OpenRouterModelSource};
use agk_anthropic::{AnthropicModelSource, DEFAULT_ANTHROPIC_VERSION};
use agk_core::ModelRef;
use agk_oai::GeminiModelSource;
use agk_primitives::SecretString;

use super::{ProviderArg, ProviderEnvFile, ProviderOptions};

pub(super) const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";

pub(super) fn registry(options: &ProviderOptions, env: &ProviderEnvFile) -> Arc<ModelRegistry> {
    if let Some(registry) = &options.registry {
        return Arc::clone(registry);
    }
    build(options, env, env.key(options.provider()).ok()).registry
}

pub(super) struct Catalogue {
    pub registry: Arc<ModelRegistry>,
    pub fresh: bool,
    pub model_sources: Vec<&'static str>,
    pub price_sources: Vec<&'static str>,
    pub cache_unavailable: bool,
    pub provider_unavailable: bool,
}

pub(super) fn build(
    options: &ProviderOptions,
    env: &ProviderEnvFile,
    key: Option<SecretString>,
) -> Catalogue {
    let provider = options.provider();
    let mut builder = ModelRegistry::builder().source_timeout(Duration::from_secs(29));
    let mut model_sources = Vec::new();
    let mut price_sources = Vec::new();
    if let Some(path) = price_path(options) {
        builder = builder.price_source(Arc::new(agk::server::FilePrices::new(path).live_only()));
        price_sources.push("price file");
    }
    let base = provider
        .configured_base_url(env)
        .or_else(|| provider.default_base_url().map(str::to_owned));
    let cache = base
        .as_deref()
        .filter(|base| safe_endpoint(base, key.as_ref()))
        .and_then(|base| cache_path(provider, base));
    let cache_unavailable = base.is_some() && cache.is_none();
    if let Some(path) = &cache {
        builder = builder.with_cache_file(path);
    }
    if let Some(secret) = &key {
        builder = builder.protect_credential(secret.clone());
    }
    if let Some(base) = base.filter(|base| safe_endpoint(base, key.as_ref()))
        && let Some(key) = key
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
                    price_sources.push(provider.display_name());
                    Ok(source)
                }
                Err(error) => Err(error),
            },
            ProviderArg::Mock => unreachable!("mock has no provider endpoint"),
        };
        if let Ok(source) = source {
            builder = builder.model_source(source);
            model_sources.push(provider.display_name());
        }
    }
    let provider_unavailable = provider != ProviderArg::Mock && model_sources.is_empty();
    if provider != ProviderArg::Mock
        && (options.models_dev || std::env::var("AGK_MODELS_DEV").as_deref() == Ok("1"))
        && let Ok(source) = agk::server::ModelsDev::new()
    {
        let source = Arc::new(source);
        builder = builder.model_source(source.clone()).price_source(source);
        model_sources.push("Models.dev");
        price_sources.push("Models.dev");
    } else {
        builder = builder.exclude_cached_fallbacks();
    }
    let registry = Arc::new(builder.build());
    let fresh = registry
        .provider_listing_age(provider.model_namespace())
        .zip(cache.as_deref().and_then(cache_age))
        .is_some_and(|(listing, file)| {
            listing.max(file) < agk::server::DEFAULT_MODEL_REFRESH_INTERVAL
        });
    Catalogue {
        registry,
        fresh,
        model_sources,
        price_sources,
        cache_unavailable,
        provider_unavailable,
    }
}

fn price_path(options: &ProviderOptions) -> Option<PathBuf> {
    options
        .model_prices
        .clone()
        .or_else(|| {
            std::env::var_os("AGK_MODEL_PRICES")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            let config = super::preferences::config_directory()?;
            ["prices.toml", "prices.json"]
                .into_iter()
                .map(|name| config.join(name))
                .find(|path| path.is_file())
        })
}

fn safe_endpoint(base: &str, key: Option<&SecretString>) -> bool {
    url::Url::parse(base).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && key.is_none_or(|key| {
                !percent_encoding::percent_decode_str(base)
                    .decode_utf8_lossy()
                    .contains(key.expose())
            })
    })
}

fn cache_directory() -> Option<PathBuf> {
    use std::env::var_os;
    if let Some(path) = var_os("AGK_CACHE_DIR").filter(|path| !path.is_empty()) {
        return Some(path.into());
    }
    if cfg!(windows) {
        return Some(
            PathBuf::from(var_os("LOCALAPPDATA")?)
                .join("agk")
                .join("cache"),
        );
    }
    var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .map(|root| root.join("agk"))
}

fn cache_path(provider: ProviderArg, base: &str) -> Option<PathBuf> {
    let root = cache_directory()?;
    let models = root.join("models");
    private_directory(&root)?;
    private_directory(&models)?;
    let hash = agk_primitives::sha256_hex(base.as_bytes());
    let path = models.join(format!(
        "{}-{}.json",
        provider.model_namespace(),
        &hash[..12]
    ));
    if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok()?;
        }
    }
    Some(path)
}

fn private_directory(path: &Path) -> Option<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).ok()?;
    if !std::fs::symlink_metadata(path).ok()?.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).ok()?;
    }
    Some(())
}

fn cache_age(path: &Path) -> Option<Duration> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .ok()
}

/// Keep discovery alive after a one-shot command has printed its result.
pub(super) async fn initialize_short(options: &mut ProviderOptions) {
    if options.registry.is_some() {
        return;
    }
    let Ok(env) = options.read_env_file() else {
        return;
    };
    let provider = options.provider();
    let key = env.key(provider).ok();
    let catalogue = build(options, &env, key.clone());
    if catalogue.model_sources.is_empty()
        || catalogue.cache_unavailable
        || options.api_key.is_some()
    {
        initialize(options).await;
        return;
    }
    let Ok(executable) = std::env::current_exe() else {
        initialize(options).await;
        return;
    };
    // Credentials resolve from the inherited environment, the configured env file,
    // or the keyring. The worker receives only options needed for discovery.
    let mut command = tokio::process::Command::new(executable);
    command.args([
        "__refresh-model-cache",
        "--provider",
        provider.model_namespace(),
    ]);
    if let Some(path) = &options.env_file {
        command.arg("--env-file").arg(path);
    }
    if options.models_dev {
        command.arg("--models-dev");
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = command.spawn() else {
        initialize(options).await;
        return;
    };
    let registry = if !catalogue.fresh
        && matches!(tokio::time::timeout(Duration::from_secs(2), child.wait()).await, Ok(Ok(status)) if status.success())
    {
        build(options, &env, key).registry
    } else {
        catalogue.registry
    };
    options.registry = Some(registry);
}

pub(super) async fn refresh_cache(options: ProviderOptions) -> anyhow::Result<()> {
    let env = options.read_env_file()?;
    let catalogue = build(&options, &env, env.key(options.provider()).ok());
    let _ = tokio::time::timeout(Duration::from_secs(30), catalogue.registry.refresh()).await;
    Ok(())
}

pub(super) async fn initialize(options: &mut ProviderOptions) {
    if options.registry.is_some() {
        return;
    }
    let Ok(env) = options.read_env_file() else {
        return;
    };
    let catalogue = build(options, &env, env.key(options.provider()).ok());
    let registry = catalogue.registry;
    let initial = registry.clone();
    let task = tokio::spawn(async move { initial.refresh().await });
    if !catalogue.fresh {
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }
    registry.spawn_refresher(agk::server::DEFAULT_MODEL_REFRESH_INTERVAL);
    options.registry = Some(registry);
}

/// Enrich the interactive list when the host did not supply an explicit allowlist.
pub(super) async fn discover(options: &mut ProviderOptions) {
    initialize(options).await;
    add_discovered(options);
}

pub(super) fn add_discovered(options: &mut ProviderOptions) {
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
