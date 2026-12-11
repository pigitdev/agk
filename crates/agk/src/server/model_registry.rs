use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use agk_core::{AgenkitError, AgenkitResult, ModelRef};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::{Model, ModelInfo, Pricing};

pub const DEFAULT_MODEL_REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
pub(crate) const MAX_MODELS: usize = 20_000;
pub(crate) const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const SOURCE_TIMEOUT: Duration = Duration::from_secs(5);
const MISS_WAIT: Duration = Duration::from_secs(2);
const MISS_INTERVAL: Duration = Duration::from_secs(600);
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;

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
    TooManyEntries,
    InvalidEntry,
    CacheWrite,
}

#[derive(Default)]
pub struct ModelRegistryBuilder {
    models: Vec<Arc<dyn ModelSource>>,
    prices: Vec<Arc<dyn PriceSource>>,
    cache_file: Option<PathBuf>,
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

    pub fn build(self) -> ModelRegistry {
        let saved = self
            .cache_file
            .as_deref()
            .and_then(load_cache)
            .unwrap_or_default();
        let state = State {
            saved,
            ..State::default()
        };
        ModelRegistry {
            sources: self,
            snapshot: RwLock::new(state.snapshot()),
            state: Mutex::new(state),
            ..ModelRegistry::default()
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Saved {
    models: BTreeMap<String, Vec<ModelInfo>>,
    prices: BTreeMap<String, Vec<(ModelRef, Pricing)>>,
}

#[derive(Default)]
struct State {
    saved: Saved,
    manual: BTreeMap<String, Model>,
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
        for info in self.saved.models.values().flatten() {
            bare_names
                .entry(info.id.model().to_owned())
                .or_insert_with(|| info.id.to_string());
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

    fn publish(&self, snapshot: Arc<Snapshot>) {
        *self
            .snapshot
            .write()
            .unwrap_or_else(PoisonError::into_inner) = snapshot;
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
                if misses.len() >= MAX_MODELS {
                    return None;
                }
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
                let rows = bounded(source.list(), |row| {
                    valid_id(&row.id)
                        && (source.fallback() || row.id.provider() == Some(source.provider()))
                })
                .await;
                (
                    index,
                    source_key(source.fallback(), index, source.provider()),
                    rows,
                )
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
                let rows = bounded(source.prices(), |(id, _)| valid_id(id)).await;
                (
                    index,
                    source_key(
                        source.fallback(),
                        index,
                        source.provider().unwrap_or_default(),
                    ),
                    rows,
                )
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
                .map(|path| (path.clone(), state.saved.clone()))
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

async fn bounded<T>(
    future: impl Future<Output = AgenkitResult<Vec<T>>>,
    valid: impl Fn(&T) -> bool,
) -> Result<Vec<T>, RefreshFailureReason> {
    let rows = tokio::time::timeout(SOURCE_TIMEOUT, future)
        .await
        .map_err(|_| RefreshFailureReason::Timeout)?
        .map_err(|_| RefreshFailureReason::SourceError)?;
    if rows.len() > MAX_MODELS {
        return Err(RefreshFailureReason::TooManyEntries);
    }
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
    if file
        .take(MAX_CACHE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .is_ok()
        && bytes.len() <= MAX_CACHE_BYTES
        && let Ok(saved) = serde_json::from_slice::<Saved>(&bytes)
        && saved.models.values().all(|models| {
            models.len() <= MAX_MODELS && models.iter().all(|model| valid_id(&model.id))
        })
        && saved
            .prices
            .values()
            .all(|prices| prices.len() <= MAX_MODELS && prices.iter().all(|(id, _)| valid_id(id)))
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
    if bytes.len() > MAX_CACHE_BYTES {
        return None;
    }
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
