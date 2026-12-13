use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agk::server::{ModelRegistry, OpenAiModelSource, OpenRouterModelSource};
use agk_anthropic::{AnthropicModelSource, DEFAULT_ANTHROPIC_VERSION};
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
    /// The cache already holds a listing to start from, so startup need not
    /// wait for the network.
    pub cached: bool,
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
    // A keyless server gets an empty key; it is no credential to protect.
    let key = key.filter(|key| !key.expose().is_empty());
    let mut builder = ModelRegistry::builder();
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
    if provider == ProviderArg::Compatible
        && key.is_none()
        && let Some(base) = base.as_deref().filter(|base| safe_endpoint(base, None))
        && let Ok(source) = OpenAiModelSource::new(provider.model_namespace(), base, None)
    {
        builder = builder.model_source(Arc::new(source));
        model_sources.push(provider.display_name());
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
            ProviderArg::OpenAi | ProviderArg::Qwen | ProviderArg::Compatible => {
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
    let mut community = false;
    let catalogue_url = catalogue_url(options);
    if provider != ProviderArg::Mock
        && models_dev(options)
        && let Ok(source) = agk::server::ModelsDev::with_url(&catalogue_url)
    {
        community = true;
        let mut source = source.only([provider.model_namespace()]);
        if let Some(file) = catalogue_path(&catalogue_url) {
            source = source.with_cache_file(file);
        }
        let source = Arc::new(source);
        builder = builder
            .model_source(source.clone())
            .price_source(source)
            .catalogue_first();
        // Nothing else describes a self-hosted server's models.
        if provider_limits(options) || provider == ProviderArg::Compatible {
            builder = builder.provider_limits();
        }
        model_sources.push("Models.dev");
        price_sources.push("Models.dev");
    } else {
        builder = builder.exclude_cached_fallbacks();
    }
    let registry = Arc::new(builder.build());
    // Without a key there is no provider listing to wait for.
    let cached = (registry
        .provider_listing_age(provider.model_namespace())
        .is_some()
        || provider_unavailable)
        // A cache written before Models.dev was on lacks its rows.
        && (!community || registry.has_fallback_listing());
    Catalogue {
        registry,
        cached,
        model_sources,
        price_sources,
        cache_unavailable,
        provider_unavailable,
    }
}

/// Models.dev fills in what a provider's own model list leaves out, such as
/// Qwen's context sizes and reasoning levels. It is on unless the host turns
/// it off with `--no-models-dev` or `AGK_MODELS_DEV=0`.
fn models_dev(options: &ProviderOptions) -> bool {
    !options.no_models_dev
        && !matches!(
            std::env::var("AGK_MODELS_DEV").as_deref(),
            Ok("0" | "false" | "off" | "no")
        )
}

/// Agenkitty's mirror of the Models.dev catalogue, refreshed from Models.dev
/// every 15 minutes and served unchanged (`infra/models-mirror`).
const MIRROR_URL: &str = "https://models.agenkitty.com/api.json";

/// The model catalogue: `--models-url`, else `AGK_MODELS_URL`, else
/// Agenkitty's mirror of Models.dev.
fn catalogue_url(options: &ProviderOptions) -> String {
    options
        .models_url
        .clone()
        .or_else(|| std::env::var("AGK_MODELS_URL").ok())
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| MIRROR_URL.to_owned())
}

fn provider_limits(options: &ProviderOptions) -> bool {
    options.provider_limits
        || matches!(
            std::env::var("AGK_PROVIDER_LIMITS").as_deref(),
            Ok("1" | "true" | "on" | "yes")
        )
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

/// What Anthropic models at `base` were found to refuse, shared by every
/// process that uses that endpoint.
pub(super) fn learned_path(base: &str) -> Option<PathBuf> {
    endpoint_file("anthropic-refused", base)
}

/// Which models at `base` were seen searching the web, shared by every
/// process that uses that endpoint.
pub(super) fn web_search_path(base: &str) -> Option<PathBuf> {
    endpoint_file("web-search", base)
}

fn endpoint_file(name: &str, base: &str) -> Option<PathBuf> {
    let root = cache_directory()?;
    let models = root.join("models");
    private_directory(&root)?;
    private_directory(&models)?;
    let hash = agk_primitives::sha256_hex(base.as_bytes());
    let path = models.join(format!("{name}-{}.json", &hash[..12]));
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => None,
        _ => Some(path),
    }
}

/// One copy of the catalogue for every provider and process, kept per URL.
fn catalogue_path(url: &str) -> Option<PathBuf> {
    let root = cache_directory()?;
    let models = root.join("models");
    private_directory(&root)?;
    private_directory(&models)?;
    let hash = agk_primitives::sha256_hex(url.as_bytes());
    let path = models.join(format!("catalogue-{}.json", &hash[..12]));
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => None,
        _ => Some(path),
    }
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
    if options.no_models_dev {
        command.arg("--no-models-dev");
    }
    if let Some(url) = &options.models_url {
        command.arg("--models-url").arg(url);
    }
    if options.provider_limits {
        command.arg("--provider-limits");
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = command.spawn() else {
        initialize(options).await;
        return;
    };
    // With nothing cached, wait for the first listing: without it there are
    // no limits and no default model. The refresh stops stalled requests.
    let registry =
        if !catalogue.cached && matches!(child.wait().await, Ok(status) if status.success()) {
            build(options, &env, key).registry
        } else {
            catalogue.registry
        };
    options.registry = Some(registry);
}

pub(super) async fn refresh_cache(options: ProviderOptions) -> anyhow::Result<()> {
    let env = options.read_env_file()?;
    let catalogue = build(&options, &env, env.key(options.provider()).ok());
    catalogue.registry.refresh().await;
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
    // Refresh at every launch; only a host with nothing cached waits for it.
    let task = tokio::spawn(async move { initial.refresh().await });
    if !catalogue.cached {
        let _ = task.await;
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
            && model.video_output != Some(true)
            && model.deprecated != Some(true)
            && !agenkitty_core::looks_like_secret(id)
            && seen.insert(id.to_owned())
        {
            options.allow_model.push(id.to_owned());
        }
    }
}

/// Ask the provider whether it accepts `key`, by listing its models with it.
/// OpenRouter lists models without a key, so it is asked about the key
/// itself. Only the status of the answer is kept.
/// Ask an endpoint for its models with a key, so a key is saved only when
/// the endpoint takes it. Accepted keys come back with the chat models listed,
/// the provider's default first.
pub(super) async fn check_key(
    provider: ProviderArg,
    base: &str,
    key: Option<SecretString>,
) -> agk_tui::KeyCheck {
    use agk_tui::KeyCheck;
    if provider == ProviderArg::Mock {
        return KeyCheck::Accepted(Vec::new());
    }
    let key = key.filter(|key| !key.expose().is_empty());
    if (key.is_none() && !provider.key_optional()) || !safe_endpoint(base, key.as_ref()) {
        return KeyCheck::Unchecked;
    }
    let answer = async {
        if provider == ProviderArg::OpenRouter
            && let Some(key) = &key
        {
            // OpenRouter lists models without a key, so ask about the key itself.
            let endpoint = format!("{}/key", base.trim_end_matches('/'));
            agk::server::ModelDiscoveryHttp::new(&endpoint, false)?
                .get(None, &[], Some(("authorization", key)), None)
                .await?;
        }
        let source: Arc<dyn agk::server::ModelSource> = match (provider, &key) {
            (ProviderArg::Anthropic, Some(key)) => Arc::new(AnthropicModelSource::with_endpoint(
                "anthropic",
                base,
                key.clone(),
                DEFAULT_ANTHROPIC_VERSION,
            )?),
            (ProviderArg::Gemini, Some(key)) => {
                Arc::new(GeminiModelSource::with_base_url(base, key.clone())?)
            }
            (ProviderArg::OpenRouter, _) => {
                Arc::new(OpenRouterModelSource::new(base, key.clone())?)
            }
            _ => Arc::new(OpenAiModelSource::new(
                provider.model_namespace(),
                base,
                key.clone(),
            )?),
        };
        source.list().await
    };
    // The requests stop themselves when the connection goes quiet, which
    // leaves the key unchecked.
    match answer.await {
        Ok(models) => KeyCheck::Accepted(chat_models(models)),
        Err(error) => match refused_status(&error.to_string()) {
            Some(status) => KeyCheck::Rejected(status),
            None => KeyCheck::Unchecked,
        },
    }
}

/// The chat models in a listing as bare ids, the newest first.
fn chat_models(mut models: Vec<agk::server::ModelInfo>) -> Vec<String> {
    models.retain(|model| {
        model.chat != Some(false)
            && model.image_output != Some(true)
            && model.audio_output != Some(true)
            && model.video_output != Some(true)
            && !agenkitty_core::looks_like_secret(model.id.as_str())
    });
    models.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.id.as_str().cmp(b.id.as_str()))
    });
    let mut ids: Vec<String> = Vec::new();
    for model in models {
        let id = model.id.model().to_owned();
        if !id.is_empty() && !id.chars().any(char::is_control) && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// The newest chat model in a provider's listing: models known to use tools
/// first, then those not known either way, then those without; newest first
/// within each.
pub(super) fn newest(models: &[Arc<agk::server::Model>]) -> Option<String> {
    models
        .iter()
        .filter(|model| {
            model.chat != Some(false)
                && model.image_output != Some(true)
                && model.audio_output != Some(true)
                && model.video_output != Some(true)
                && model.deprecated != Some(true)
                && !agenkitty_core::looks_like_secret(model.id.as_str())
        })
        .max_by(|a, b| {
            let tools = |tools: Option<bool>| match tools {
                Some(true) => 2,
                None => 1,
                Some(false) => 0,
            };
            (tools(a.tools), a.created_at)
                .cmp(&(tools(b.tools), b.created_at))
                .then_with(|| b.id.as_str().cmp(a.id.as_str()))
        })
        .map(|model| model.id.to_string())
}

/// The HTTP status in a discovery error, when it says the key was refused.
fn refused_status(message: &str) -> Option<u16> {
    let status: u16 = message
        .rsplit_once("HTTP ")?
        .1
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()?;
    matches!(status, 400 | 401 | 403).then_some(status)
}

#[cfg(test)]
mod key_check_tests {
    use super::refused_status;

    #[test]
    fn only_statuses_that_refuse_a_key_count_as_refusals() {
        assert_eq!(refused_status("model discovery: HTTP 401"), Some(401));
        assert_eq!(refused_status("model discovery: HTTP 403"), Some(403));
        assert_eq!(refused_status("model discovery: HTTP 500"), None);
        assert_eq!(refused_status("model discovery: request failed"), None);
    }
}
