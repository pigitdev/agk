//! A limit on how long a model may send nothing. A provider that never
//! answers a request would otherwise hold its turn forever. Unset, Snout waits
//! as long as the model takes; the host sets the limit from its settings.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use snout_core::{AgenkitError, AgenkitResult, DecisionRequest, DecisionResponse, ProviderFailure};

use super::provider::{
    BoxFuture, BoxStream, GenerateRequest, GenerateResponse, Provider, ProviderCapabilities,
    ProviderContext, StreamChunk,
};

/// `inner`, with each request failing once its model has sent nothing for
/// `limit`: before a streamed reply opens, and between its parts. A reply that
/// doesn't stream sends nothing until it is whole, so the limit holds for all
/// of it.
pub(crate) struct SilenceLimit {
    inner: Arc<dyn Provider>,
    limit: Duration,
}

impl SilenceLimit {
    pub(crate) fn wrap(inner: Arc<dyn Provider>, limit: Duration) -> Arc<dyn Provider> {
        Arc::new(Self { inner, limit })
    }
}

fn silent(limit: Duration) -> AgenkitError {
    AgenkitError::classified_provider(
        ProviderFailure::RequestTimedOut,
        format!(
            "The model sent nothing for {} seconds, the limit set for a silent model",
            limit.as_secs()
        ),
    )
}

async fn within<T>(
    limit: Duration,
    work: impl Future<Output = AgenkitResult<T>>,
) -> AgenkitResult<T> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err(silent(limit)))
}

impl Provider for SilenceLimit {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.inner.capabilities()
    }

    fn generate<'a>(
        &'a self,
        request: GenerateRequest,
        cx: &'a ProviderContext,
    ) -> BoxFuture<'a, AgenkitResult<GenerateResponse>> {
        Box::pin(within(self.limit, self.inner.generate(request, cx)))
    }

    fn decide<'a>(
        &'a self,
        request: &'a DecisionRequest,
        cx: &'a ProviderContext,
    ) -> BoxFuture<'a, AgenkitResult<DecisionResponse>> {
        Box::pin(within(self.limit, self.inner.decide(request, cx)))
    }

    fn generate_stream<'a>(
        &'a self,
        request: GenerateRequest,
        cx: &'a ProviderContext,
    ) -> BoxStream<'a, AgenkitResult<StreamChunk>> {
        let limit = self.limit;
        let stream = self.inner.generate_stream(request, cx);
        // After a silent stretch the stream ends with its error.
        Box::pin(futures::stream::unfold(
            Some(stream),
            move |stream| async move {
                let mut stream = stream?;
                match tokio::time::timeout(limit, stream.next()).await {
                    Ok(Some(chunk)) => Some((chunk, Some(stream))),
                    Ok(None) => None,
                    Err(_) => Some((Err(silent(limit)), None)),
                }
            },
        ))
    }
}

#[cfg(test)]
#[path = "silence_tests.rs"]
mod tests;
