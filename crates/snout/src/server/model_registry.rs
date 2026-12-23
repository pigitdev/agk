use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use snout_core::{AgenkitError, AgenkitResult, ModelRef, ProviderFailure};
use snout_primitives::SecretString;
use tokio::time::Instant;

use super::{Model, ModelInfo, Pricing};

/// How often a host refreshes in the background. Cheap: an unchanged
/// catalogue answers a conditional request without a download.
pub const DEFAULT_MODEL_REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);
const MISS_WAIT: Duration = Duration::from_secs(2);
const MISS_INTERVAL: Duration = Duration::from_secs(600);

#[async_trait]
pub trait ModelSource: Send + Sync {
    fn provider(&self) -> &str;
    async fn list(&self) -> AgenkitResult<Vec<ModelInfo>>;

    /// Community sources may fill fields left unknown by provider sources.
    fn fallback(&self) -> bool {
        false
    }
}

#[async_trait]
pub trait PriceSource: Send + Sync {
    /// Scope provider-specific prices so another provider's miss skips this feed.
    fn provider(&self) -> Option<&str> {
        None
    }

    async fn prices(&self) -> AgenkitResult<Vec<(ModelRef, Pricing)>>;

    /// Local sources can supply their current rows at startup without saving them in the cache.
    fn initial_prices(&self) -> Option<AgenkitResult<Vec<(ModelRef, Pricing)>>> {
        None
    }

    fn cacheable(&self) -> bool {
        true
    }

    fn fallback(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, Default)]
pub struct RefreshReport {
    pub model_count: usize,
    pub priced_count: usize,
    pub new_models: Vec<ModelRef>,
    pub failures: Vec<RefreshFailure>,
}

#[derive(Clone, Debug)]
pub struct RefreshFailure {
    /// Source index in its respective builder list. None denotes the cache file.
    pub index: Option<usize>,
    pub kind: RefreshSourceKind,
    pub reason: RefreshFailureReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshSourceKind {
    Model,
    Price,
    Cache,
}

/// Refresh errors are classified without retaining source errors or response bodies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshFailureReason {
    Timeout,
    SourceError,
    InvalidEntry,
    CacheWrite,
}

#[derive(Default)]
pub struct ModelRegistryBuilder {
    models: Vec<Arc<dyn ModelSource>>,
    prices: Vec<Arc<dyn PriceSource>>,
    cache_file: Option<PathBuf>,
    exclude_cached_fallbacks: bool,
    credential: Option<SecretString>,
    merge: Merge,
}

/// Which source a merged model takes each field from.
#[derive(Clone, Copy, Default)]
struct Merge {
    catalogue_first: bool,
    provider_limits: bool,
}

impl ModelRegistryBuilder {
    pub fn model_source(mut self, source: Arc<dyn ModelSource>) -> Self {
        self.models.push(source);
        self
    }

    pub fn price_source(mut self, source: Arc<dyn PriceSource>) -> Self {
        self.prices.push(source);
        self
    }

    pub fn with_cache_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.cache_file = Some(path.into());
        self
    }

    /// Take limits and model facts from community catalogue sources, such as
    /// [`ModelsDev`](super::ModelsDev), ahead of the providers' own lists. A
    /// provider's list still says which models exist, and what its API
    /// reports about request shapes (thinking style, effort levels, web
    /// search) still wins. Its context, input and output limits are not used
    /// unless [`Self::provider_limits`] is also set.
    pub fn catalogue_first(mut self) -> Self {
        self.merge.catalogue_first = true;
        self
    }

    /// With [`Self::catalogue_first`], fill limits the catalogue lacks from the
    /// provider's own list.
    pub fn provider_limits(mut self) -> Self {
        self.merge.provider_limits = true;
        self
    }

    /// Ignore cached community rows when the host has opted out of community feeds.
    pub fn exclude_cached_fallbacks(mut self) -> Self {
        self.exclude_cached_fallbacks = true;
        self
    }

    /// Reject rows that contain the discovery credential, even if a feed echoes it.
    pub fn protect_credential(mut self, credential: SecretString) -> Self {
        self.credential = Some(credential);
        self
    }

    pub fn build(self) -> ModelRegistry {
        let mut saved = self
            .cache_file
            .as_deref()
            .and_then(load_cache)
            .unwrap_or_default();
        if self.exclude_cached_fallbacks {
            saved.models.retain(|key, _| !key.starts_with("1:"));
            saved.prices.retain(|key, _| !key.starts_with("1:"));
        }
        saved.models.values_mut().for_each(|rows| {
            rows.retain(|row| self.safe_model(row));
        });
        saved.prices.values_mut().for_each(|rows| {
            rows.retain(|(id, _)| self.safe_text(id.as_str()));
        });
        for (index, source) in self.prices.iter().enumerate() {
            if let Some(Ok(rows)) = source.initial_prices() {
                let key = self.price_key(index);
                saved.prices.insert(
                    key,
                    rows.into_iter()
                        .filter(|(id, _)| valid_id(id) && self.safe_text(id.as_str()))
                        .collect(),
                );
            }
        }
        let state = State {
            saved,
            merge: self.merge,
            ..State::default()
        };
        ModelRegistry {
            sources: self,
            snapshot: RwLock::new(state.snapshot()),
            state: Mutex::new(state),
            ..ModelRegistry::default()
        }
    }

    fn price_key(&self, index: usize) -> String {
        let source = &self.prices[index];
        if !source.cacheable() {
            return format!("0-local:{index:020}");
        }
        let cache_index = self.prices[..index]
            .iter()
            .filter(|price| price.cacheable() && price.fallback() == source.fallback())
            .count();
        source_key(
            source.fallback(),
            cache_index,
            source.provider().unwrap_or_default(),
        )
    }

    fn model_key(&self, index: usize) -> String {
        let source = &self.models[index];
        let cache_index = self.models[..index]
            .iter()
            .filter(|model| model.fallback() == source.fallback())
            .count();
        source_key(source.fallback(), cache_index, source.provider())
    }

    fn safe_text(&self, value: &str) -> bool {
        self.credential
            .as_ref()
            .is_none_or(|key| key.expose().is_empty() || !value.contains(key.expose()))
    }

    fn safe_model(&self, row: &ModelInfo) -> bool {
        self.safe_text(row.id.as_str())
            && row
                .display_name
                .as_deref()
                .is_none_or(|value| self.safe_text(value))
            && row
                .family
                .as_deref()
                .is_none_or(|value| self.safe_text(value))
            && row
                .effort_levels
                .iter()
                .flatten()
                .all(|value| self.safe_text(value))
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Saved {
    models: BTreeMap<String, Vec<ModelInfo>>,
    prices: BTreeMap<String, Vec<(ModelRef, Pricing)>>,
    #[serde(default)]
    model_updates: BTreeMap<String, u64>,
}

#[derive(Default)]
struct State {
    saved: Saved,
    manual: BTreeMap<String, Model>,
    merge: Merge,
}

#[derive(Default)]
struct Snapshot {
    models: BTreeMap<String, Arc<Model>>,
    bare_names: BTreeMap<String, String>,
}

impl State {
    fn snapshot(&self) -> Arc<Snapshot> {
        let mut models = BTreeMap::<String, Model>::new();
        let mut bare_names = BTreeMap::new();
        // Keys start `0:` for provider sources and `1:` for community ones, so
        // map order already puts providers first.
        let mut rows: Vec<(bool, &ModelInfo)> = self
            .saved
            .models
            .iter()
            .flat_map(|(key, rows)| rows.iter().map(move |row| (key.starts_with("1:"), row)))
            .collect();
        if self.merge.catalogue_first {
            rows.sort_by_key(|(community, _)| !community);
        }
        for (community, info) in rows {
            bare_names
                .entry(info.id.model().to_owned())
                .or_insert_with(|| info.id.to_string());
            if self.merge.catalogue_first && !community {
                let mut provider = info.clone();
                if !self.merge.provider_limits {
                    provider.context_window = None;
                    provider.max_input = None;
                    provider.max_output = None;
                }
                match models.get_mut(info.id.as_str()) {
                    Some(model) => merge_provider(&mut model.info, &provider),
                    None => {
                        models.insert(info.id.to_string(), provider.into());
                    }
                }
                continue;
            }
            let model = models
                .entry(info.id.to_string())
                .or_insert_with(|| info.clone().into());
            merge_info(&mut model.info, info);
        }
        let routed_controls: Vec<_> = models
            .values()
            .filter(|model| {
                model.id.provider() == Some("openrouter") && model.reasoning != Some(false)
            })
            .filter_map(|model| {
                let upstream = model.id.model();
                let upstream = upstream
                    .strip_prefix("google/")
                    .map_or_else(|| upstream.to_owned(), |id| format!("gemini/{id}"));
                let upstream = models
                    .get(&upstream)
                    .filter(|upstream| upstream.reasoning != Some(false))?;
                Some((
                    model.id.to_string(),
                    upstream.thinking_style,
                    upstream.effort_levels.clone(),
                    upstream.thinking_can_disable,
                ))
            })
            .collect();
        for (id, style, levels, can_disable) in routed_controls {
            if let Some(model) = models.get_mut(&id) {
                model.info.thinking_style = model.thinking_style.or(style);
                model.info.thinking_can_disable = model.thinking_can_disable.or(can_disable);
                if model.effort_levels.is_none() {
                    model.info.effort_levels = levels;
                }
            }
        }
        let mut prices = BTreeMap::new();
        for (id, price) in self.saved.prices.values().flatten() {
            prices.entry(id.as_str()).or_insert(price);
            models
                .entry(id.to_string())
                .or_insert_with(|| ModelInfo::new(id.clone()).into());
        }
        models.extend(self.manual.clone());
        for (id, model) in &mut models {
            if model.pricing.is_none() {
                model.pricing = prices.get(id.as_str()).map(|price| (*price).clone());
            }
        }
        for (id, model) in &models {
            bare_names
                .entry(model.id.model().to_owned())
                .or_insert_with(|| id.clone());
        }
        Arc::new(Snapshot {
            models: models
                .into_iter()
                .map(|(id, model)| (id, Arc::new(model)))
                .collect(),
            bare_names,
        })
    }
}

/// A provider's row over a catalogue row: what the provider's API reports it
/// accepts wins, and the rest only fills gaps.
fn merge_provider(primary: &mut ModelInfo, provider: &ModelInfo) {
    if provider.thinking_style.is_some() {
        primary.thinking_style = provider.thinking_style;
    }
    if provider.thinking_can_disable.is_some() {
        primary.thinking_can_disable = provider.thinking_can_disable;
    }
    if provider.effort_levels.is_some() {
        primary.effort_levels.clone_from(&provider.effort_levels);
    }
    if provider.web_search.is_some() {
        primary.web_search = provider.web_search;
    }
    merge_info(primary, provider);
}

fn merge_info(primary: &mut ModelInfo, fallback: &ModelInfo) {
    macro_rules! fill {
        ($($field:ident),* $(,)?) => {
            $(if primary.$field.is_none() { primary.$field = fallback.$field.clone(); })*
        }
    }
    fill!(
        display_name,
        family,
        created_at,
        context_window,
        max_input,
        max_output,
        vision,
        pdf_input,
        tools,
        structured_output,
        reasoning,
        thinking_style,
        effort_levels,
        thinking_can_disable,
        web_search,
        image_output,
        audio_input,
        audio_output,
        video_output,
        chat,
        deprecated
    );
}

/// Host-owned live model metadata with synchronous, network-free reads.
#[derive(Default)]
pub struct ModelRegistry {
    sources: ModelRegistryBuilder,
    state: Mutex<State>,
    snapshot: RwLock<Arc<Snapshot>>,
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
    misses: Mutex<HashMap<ModelRef, Miss>>,
}

struct Miss {
    attempted: Instant,
    completion: tokio::sync::watch::Receiver<bool>,
}

impl ModelRegistry {
    pub fn builder() -> ModelRegistryBuilder {
        ModelRegistryBuilder::default()
    }

    pub fn lookup(&self, id: &ModelRef) -> Option<Arc<Model>> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(model) = snapshot.models.get(id.as_str()) {
            return Some(model.clone());
        }
        if id.provider().is_some() {
            return None;
        }
        let qualified = snapshot.bare_names.get(id.as_str())?;
        snapshot.models.get(qualified).cloned()
    }

    pub fn all(&self) -> Vec<Arc<Model>> {
        let snapshot = self
            .snapshot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        snapshot.models.values().cloned().collect()
    }

    /// Models reported directly by the provider, with the merged metadata and prices.
    pub fn provider_models(&self, provider: &str) -> Vec<Arc<Model>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        state
            .saved
            .models
            .iter()
            .filter(|(key, _)| key.starts_with("0:"))
            .flat_map(|(_, rows)| rows)
            .filter(|row| row.id.provider() == Some(provider))
            .filter_map(|row| snapshot.models.get(row.id.as_str()).cloned())
            .collect()
    }

    /// Time since the last successful provider listing stored by this registry.
    pub fn provider_listing_age(&self, provider: &str) -> Option<Duration> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = unix_seconds()?;
        state
            .saved
            .model_updates
            .get(provider)
            .map(|updated| Duration::from_secs(now.saturating_sub(*updated)))
    }

    fn publish(&self, snapshot: Arc<Snapshot>) {
        *self
            .snapshot
            .write()
            .unwrap_or_else(PoisonError::into_inner) = snapshot;
    }

    /// Whether the cache already holds a listing from a lower-precedence
    /// source, such as Models.dev, even an empty one.
    pub fn has_fallback_listing(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .saved
            .models
            .keys()
            .any(|key| key.starts_with("1:"))
    }

    pub fn register(&self, model: impl Into<Model>) -> AgenkitResult<()> {
        let model = model.into();
        if !valid_id(&model.id)
            || model.context_window == Some(0)
            || model.max_output == Some(0)
            || model
                .context_window
                .zip(model.max_output)
                .is_some_and(|(window, output)| output > window)
        {
            return Err(AgenkitError::config("invalid model id or token limit"));
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.manual.get(model.id.as_str()) != Some(&model) {
            state.manual.insert(model.id.to_string(), model);
            self.publish(state.snapshot());
        }
        Ok(())
    }

    /// Prefers a provider-reported family. Claude falls back to its first
    /// named component, Gemini uses its variant (e.g. Flash), and other
    /// models use the name before the first hyphenated numeric version.
    /// Routed models are grouped within their upstream namespace.
    pub fn newer_than(&self, id: &ModelRef) -> Vec<ModelInfo> {
        let Some(current) = self.lookup(id) else {
            return Vec::new();
        };
        let Some(created) = current.created_at else {
            return Vec::new();
        };
        let mut newer: Vec<_> = self
            .all()
            .into_iter()
            .filter(|model| {
                model.id.provider() == current.id.provider()
                    && family(model) == family(&current)
                    && model.created_at.is_some_and(|date| date > created)
            })
            .map(|model| model.info.clone())
            .collect();
        newer.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.as_str().cmp(b.id.as_str()))
        });
        newer
    }

    pub async fn resolve(self: &Arc<Self>, id: &ModelRef) -> Option<Arc<Model>> {
        if let Some(model) = self.lookup(id) {
            return Some(model);
        }
        let provider = match id.provider() {
            Some(provider) => provider,
            None => {
                let mut providers = self
                    .sources
                    .models
                    .iter()
                    .filter(|source| !source.fallback())
                    .map(|source| source.provider());
                let provider = providers.next()?;
                if !providers.all(|other| other == provider) {
                    return None;
                }
                provider
            }
        };
        if !self
            .sources
            .models
            .iter()
            .any(|source| source.provider() == provider || source.fallback())
            && !self
                .sources
                .prices
                .iter()
                .any(|source| source.provider().is_none_or(|name| name == provider))
        {
            return None;
        }
        let key = if id.provider().is_some() {
            id.clone()
        } else {
            ModelRef::new(format!("{provider}/{}", id.model()))
        };
        if !valid_id(&key) {
            return None;
        }
        let mut completion = {
            let mut misses = self.misses.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            misses.retain(|_, miss| now.duration_since(miss.attempted) < MISS_INTERVAL);
            if let Some(miss) = misses.get(&key) {
                miss.completion.clone()
            } else {
                let (done, completion) = tokio::sync::watch::channel(false);
                let registry = Arc::clone(self);
                let provider = provider.to_owned();
                tokio::spawn(async move {
                    registry.refresh_matching(Some(&provider)).await;
                    let _ = done.send(true);
                });
                misses.insert(
                    key,
                    Miss {
                        attempted: now,
                        completion: completion.clone(),
                    },
                );
                completion
            }
        };
        let _ = tokio::time::timeout(MISS_WAIT, completion.wait_for(|done| *done)).await;
        self.lookup(id)
    }

    pub async fn refresh(&self) -> RefreshReport {
        self.refresh_matching(None).await
    }

    /// Refreshes after each interval until the task is aborted or the registry is dropped.
    pub fn spawn_refresher(self: &Arc<Self>, every: Duration) -> tokio::task::JoinHandle<()> {
        let registry = Arc::downgrade(self);
        tokio::spawn(async move {
            let every = if every.is_zero() {
                DEFAULT_MODEL_REFRESH_INTERVAL
            } else {
                every
            };
            loop {
                tokio::time::sleep(every).await;
                let Some(registry) = registry.upgrade() else {
                    break;
                };
                registry.refresh().await;
            }
        })
    }

    async fn refresh_matching(&self, provider: Option<&str>) -> RefreshReport {
        let guard = self.refresh_lock.clone().lock_owned().await;
        let models = self
            .sources
            .models
            .iter()
            .enumerate()
            .filter(|(_, source)| {
                provider.is_none_or(|p| p == source.provider() || source.fallback())
            })
            .map(|(index, source)| async move {
                let rows = checked(source.list().await, |row| {
                    valid_id(&row.id)
                        && self.sources.safe_model(row)
                        && (source.fallback() || row.id.provider() == Some(source.provider()))
                });
                (index, self.sources.model_key(index), rows)
            });
        let prices = self
            .sources
            .prices
            .iter()
            .enumerate()
            .filter(|(_, source)| {
                provider
                    .is_none_or(|provider| source.provider().is_none_or(|name| name == provider))
            })
            .map(|(index, source)| async move {
                let rows = checked(source.prices().await, |(id, _)| {
                    valid_id(id) && self.sources.safe_text(id.as_str())
                });
                (index, self.sources.price_key(index), rows)
            });
        let (models, prices) = futures::join!(
            futures::future::join_all(models),
            futures::future::join_all(prices)
        );
        let mut report = RefreshReport::default();
        let mut changed = false;
        let cache = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let before = self
                .snapshot
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            for (index, key, rows) in models {
                match rows {
                    Ok(rows) => {
                        if let Some((_, provider)) = key.rsplit_once(':')
                            && key.starts_with("0:")
                            && let Some(now) = unix_seconds()
                        {
                            state.saved.model_updates.insert(provider.to_owned(), now);
                        }
                        state.saved.models.insert(key, rows);
                        changed = true;
                    }
                    Err(reason) => report.failures.push(RefreshFailure {
                        index: Some(index),
                        kind: RefreshSourceKind::Model,
                        reason,
                    }),
                }
            }
            for (index, key, rows) in prices {
                match rows {
                    Ok(rows) => {
                        state.saved.prices.insert(key, rows);
                        changed = true;
                    }
                    Err(reason) => report.failures.push(RefreshFailure {
                        index: Some(index),
                        kind: RefreshSourceKind::Price,
                        reason,
                    }),
                }
            }
            let snapshot = if changed {
                let snapshot = state.snapshot();
                self.publish(snapshot.clone());
                snapshot
            } else {
                before.clone()
            };
            report.model_count = snapshot.models.len();
            report.priced_count = snapshot
                .models
                .values()
                .filter(|model| model.pricing.is_some())
                .count();
            report.new_models = snapshot
                .models
                .iter()
                .filter(|(id, _)| !before.models.contains_key(*id))
                .map(|(_, model)| model.id.clone())
                .collect();
            self.sources
                .cache_file
                .as_ref()
                .filter(|_| changed)
                .map(|path| {
                    let mut saved = state.saved.clone();
                    for (index, source) in self.sources.prices.iter().enumerate() {
                        if !source.cacheable() {
                            saved.prices.remove(&self.sources.price_key(index));
                        }
                    }
                    (path.clone(), saved)
                })
        };
        if let Some((path, saved)) = cache
            && !matches!(
                tokio::task::spawn_blocking(move || {
                    let _guard = guard;
                    write_cache(&path, &saved)
                })
                .await,
                Ok(Some(()))
            )
        {
            tracing::warn!("could not save model registry cache");
            report.failures.push(RefreshFailure {
                index: None,
                kind: RefreshSourceKind::Cache,
                reason: RefreshFailureReason::CacheWrite,
            });
        }
        report
    }
}

fn unix_seconds() -> Option<u64> {
    Some(std::time::UNIX_EPOCH.elapsed().ok()?.as_secs())
}

fn valid_id(id: &ModelRef) -> bool {
    id.provider().is_some_and(|provider| !provider.is_empty())
        && !id.model().is_empty()
        && id.as_str().len() <= 512
        && !id
            .as_str()
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

fn source_key(fallback: bool, index: usize, provider: &str) -> String {
    format!("{:01}:{index:020}:{provider}", u8::from(fallback))
}

/// A source's rows, or why they were refused. A source bounds its own
/// requests: HTTP sources stop a connection that goes quiet, so a slow but
/// live download is never cut off.
fn checked<T>(
    rows: AgenkitResult<Vec<T>>,
    valid: impl Fn(&T) -> bool,
) -> Result<Vec<T>, RefreshFailureReason> {
    let rows = rows.map_err(|error| {
        if error.failure() == Some(ProviderFailure::RequestTimedOut) {
            RefreshFailureReason::Timeout
        } else {
            RefreshFailureReason::SourceError
        }
    })?;
    if !rows.iter().all(valid) {
        return Err(RefreshFailureReason::InvalidEntry);
    }
    Ok(rows)
}

fn family(model: &ModelInfo) -> (&str, &str) {
    let id = model.id.model();
    let (namespace, name) = id.rsplit_once('/').unwrap_or(("", id));
    if let Some(family) = &model.family {
        return (namespace, family);
    }
    if let Some(claude) = name.strip_prefix("claude-") {
        return (
            namespace,
            claude
                .split('-')
                .find(|part| part.starts_with(char::is_alphabetic))
                .unwrap_or(name),
        );
    }
    if let Some(gemini) = name.strip_prefix("gemini-")
        && let Some((version, variant)) = gemini.split_once('-')
        && version.starts_with(|ch: char| ch.is_ascii_digit())
    {
        return (namespace, variant.split('-').next().unwrap_or(variant));
    }
    let boundary = name.char_indices().find(|(index, ch)| {
        *ch == '-' && name[*index + 1..].starts_with(|ch: char| ch.is_ascii_digit())
    });
    (
        namespace,
        boundary.map_or(name, |(index, _)| &name[..index]),
    )
}

fn load_cache(path: &Path) -> Option<Saved> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => {
            tracing::warn!("could not open model registry cache");
            return None;
        }
    };
    let mut bytes = Vec::new();
    if (&file).read_to_end(&mut bytes).is_ok()
        && let Ok(saved) = serde_json::from_slice::<Saved>(&bytes)
        && saved
            .models
            .values()
            .all(|models| models.iter().all(|model| valid_id(&model.id)))
        && saved
            .prices
            .values()
            .all(|prices| prices.iter().all(|(id, _)| valid_id(id)))
    {
        return Some(saved);
    }
    tracing::warn!("ignored invalid model registry cache");
    None
}

fn write_cache(path: &Path, saved: &Saved) -> Option<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let bytes = serde_json::to_vec(saved).ok()?;
    let mut file = tempfile::NamedTempFile::new_in(parent).ok()?;
    file.write_all(&bytes).ok()?;
    file.as_file().sync_all().ok()?;
    file.persist(path).ok()?;
    Some(())
}

impl std::fmt::Debug for ModelRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelRegistry")
            .field("model_sources", &self.sources.models.len())
            .field("price_sources", &self.sources.prices.len())
            .finish_non_exhaustive()
    }
}
