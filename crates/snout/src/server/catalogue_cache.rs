//! The Models.dev catalogue kept on disk and refreshed with a conditional
//! request, so a host starts from the last copy and only downloads a changed
//! catalogue.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{ETAG, IF_NONE_MATCH};
use reqwest::{Client, StatusCode, Url};
use serde_json::Value;
use snout_core::{AgenkitError, AgenkitResult, ProviderFailure};

/// Time to open a connection: a liveness check, not a limit on the download.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Silence allowed while waiting for the server: a slow link that keeps
/// sending is never cut off; a stalled one is.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// The whole catalogue at one URL, cached in one file with its `ETag` beside it.
pub(crate) struct CatalogueCache {
    client: Client,
    endpoint: Url,
    file: Option<PathBuf>,
    byte_limit: Option<usize>,
    /// The last parsed document and the `ETag` it came with, so a `304`
    /// reuses it without parsing the file again.
    parsed: Mutex<Option<(Option<String>, Arc<Value>)>>,
    /// One request at a time: a caller that waited on another's request
    /// shares its result instead of asking again.
    turn: tokio::sync::Mutex<()>,
    /// Documents served so far, so a waiting caller can tell one arrived.
    served: AtomicU64,
}

enum Fetched {
    NotModified,
    Body(Vec<u8>, Option<String>),
}

impl CatalogueCache {
    pub(crate) fn new(url: &str) -> AgenkitResult<Self> {
        Self::with_timeouts(url, CONNECT_TIMEOUT, IDLE_TIMEOUT)
    }

    pub(crate) fn with_timeouts(
        url: &str,
        connect: Duration,
        idle: Duration,
    ) -> AgenkitResult<Self> {
        let endpoint = Url::parse(url).map_err(|_| error("invalid catalogue URL"))?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(error("invalid catalogue URL"));
        }
        let client = super::http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(connect)
            .read_timeout(idle)
            .build()
            .map_err(|_| error("could not initialize HTTP"))?;
        Ok(Self {
            client,
            endpoint,
            file: None,
            byte_limit: None,
            parsed: Mutex::default(),
            turn: tokio::sync::Mutex::new(()),
            served: AtomicU64::new(0),
        })
    }

    pub(crate) fn with_file(mut self, file: PathBuf) -> Self {
        self.file = Some(file);
        self
    }

    pub(crate) fn with_byte_limit(mut self, limit: usize) -> Self {
        self.byte_limit = Some(limit);
        self
    }

    /// The catalogue: downloaded when it changed, and the cached copy when it
    /// did not. When the request fails, a process that has not read the
    /// catalogue yet starts from the copy on disk; after that a failure is
    /// reported, and the caller keeps what it already has.
    ///
    /// Processes sharing the cache file take turns through a lock file beside
    /// it. One that waited while another stored a new copy reads that copy
    /// instead of asking again.
    pub(crate) async fn document(&self) -> AgenkitResult<Arc<Value>> {
        let served = self.served.load(Ordering::Acquire);
        let _turn = self.turn.lock().await;
        if self.served.load(Ordering::Acquire) != served
            && let Some(document) = self.last()
        {
            return Ok(document);
        }
        let seen = self.file.as_deref().map(stored_version);
        let _shared = match self.file.as_deref() {
            Some(file) => lock_beside(file).await,
            None => None,
        };
        let etag = self.file.as_deref().and_then(read_etag);
        let has_copy = self.file.as_deref().is_some_and(Path::is_file);
        if has_copy
            && let Some(file) = self.file.as_deref()
            && seen.is_some_and(|seen| seen != stored_version(file))
            && let Ok(document) = self.cached(etag.clone())
        {
            self.served.fetch_add(1, Ordering::Release);
            return Ok(document);
        }
        let fetched = self.fetch(etag.as_deref().filter(|_| has_copy)).await;
        let document = match fetched {
            Ok(Fetched::Body(bytes, etag)) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(document) => {
                    if let Some(file) = &self.file {
                        // A copy that cannot be written still serves this refresh.
                        let _ = store(file, &bytes, etag.as_deref());
                    }
                    Ok(self.remember(etag, document))
                }
                Err(_) => Err(error("invalid JSON response")),
            },
            Ok(Fetched::NotModified) => self.cached(etag),
            Err(failure) => Err(failure),
        };
        let document = match document {
            Err(failure) if has_copy && self.last().is_none() => {
                let etag = self.file.as_deref().and_then(read_etag);
                self.cached(etag).map_err(|_| failure)
            }
            document => document,
        };
        if document.is_ok() {
            self.served.fetch_add(1, Ordering::Release);
        }
        document
    }

    fn last(&self) -> Option<Arc<Value>> {
        self.parsed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|(_, document)| Arc::clone(document))
    }

    async fn fetch(&self, etag: Option<&str>) -> AgenkitResult<Fetched> {
        let mut request = self.client.get(self.endpoint.clone());
        if let Some(etag) = etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        let mut response = request.send().await.map_err(http_error)?;
        if response.status() == StatusCode::NOT_MODIFIED {
            return Ok(Fetched::NotModified);
        }
        if !response.status().is_success() {
            return Err(error(format!("HTTP {}", response.status().as_u16())));
        }
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.contains(['\r', '\n']))
            .map(str::to_owned);
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            if self
                .byte_limit
                .is_some_and(|limit| chunk.len() > limit.saturating_sub(body.len()))
            {
                return Err(error("response exceeds byte limit"));
            }
            body.extend(chunk);
        }
        Ok(Fetched::Body(body, etag))
    }

    /// The parsed copy for `etag`: reused from memory when it is the one last
    /// parsed, otherwise read from the file.
    fn cached(&self, etag: Option<String>) -> AgenkitResult<Arc<Value>> {
        {
            let parsed = self.parsed.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((seen, document)) = parsed.as_ref()
                && *seen == etag
            {
                return Ok(Arc::clone(document));
            }
        }
        let file = self
            .file
            .as_deref()
            .ok_or_else(|| error("no cached catalogue"))?;
        let bytes = read_limited(file, self.byte_limit)?;
        let document: Value =
            serde_json::from_slice(&bytes).map_err(|_| error("invalid cached catalogue"))?;
        Ok(self.remember(etag, document))
    }

    fn remember(&self, etag: Option<String>, document: Value) -> Arc<Value> {
        let document = Arc::new(document);
        *self.parsed.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((etag, Arc::clone(&document)));
        document
    }
}

fn etag_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".etag");
    PathBuf::from(name)
}

fn read_etag(file: &Path) -> Option<String> {
    let etag = std::fs::read_to_string(etag_path(file)).ok()?;
    let etag = etag.trim();
    (!etag.is_empty() && !etag.contains(['\r', '\n'])).then(|| etag.to_owned())
}

fn read_limited(file: &Path, limit: Option<usize>) -> AgenkitResult<Vec<u8>> {
    let bytes = std::fs::read(file).map_err(|_| error("could not read cached catalogue"))?;
    if limit.is_some_and(|limit| bytes.len() > limit) {
        return Err(error("cached catalogue exceeds byte limit"));
    }
    Ok(bytes)
}

/// What identifies the stored copy: its `ETag` and when it was written.
fn stored_version(file: &Path) -> (Option<String>, Option<std::time::SystemTime>) {
    let modified = std::fs::metadata(file)
        .and_then(|metadata| metadata.modified())
        .ok();
    (read_etag(file), modified)
}

/// Hold the lock file beside `file` until the returned handle is dropped.
/// `None` when the file system cannot lock it; the cache still works, with
/// each process asking for itself.
async fn lock_beside(file: &Path) -> Option<std::fs::File> {
    let mut path = file.as_os_str().to_owned();
    path.push(".lock");
    let path = PathBuf::from(path);
    tokio::task::spawn_blocking(move || {
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory).ok()?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let handle = options.open(&path).ok()?;
        handle.lock().ok()?;
        Some(handle)
    })
    .await
    .ok()
    .flatten()
}

/// Replace the cached copy whole: write a temporary file beside it, then
/// rename it into place, so another process never reads half a catalogue.
fn store(file: &Path, bytes: &[u8], etag: Option<&str>) -> std::io::Result<()> {
    let directory = file.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(directory)?;
    let etag_file = etag_path(file);
    // A stale ETag must never pair with a new body.
    let _ = std::fs::remove_file(&etag_file);
    write_atomic(file, bytes)?;
    if let Some(etag) = etag {
        write_atomic(&etag_file, etag.as_bytes())?;
    }
    Ok(())
}

fn write_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut temporary = target.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(temporary);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        use std::io::Write;
        let mut handle = options.open(&temporary)?;
        handle.write_all(bytes)?;
        handle.sync_all()?;
        std::fs::rename(&temporary, target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn http_error(error: reqwest::Error) -> AgenkitError {
    if error.is_timeout() {
        AgenkitError::provider_failure(ProviderFailure::RequestTimedOut)
    } else {
        AgenkitError::provider("model catalogue: request failed")
    }
}

fn error(message: impl std::fmt::Display) -> AgenkitError {
    AgenkitError::provider(format!("model catalogue: {message}"))
}
