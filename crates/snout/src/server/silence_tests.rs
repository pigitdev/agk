use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use snout_core::{AgenkitError, AgenkitResult, Message, ModelRef, ProviderFailure, Role};

use super::SilenceLimit;
use crate::server::provider::{
    BoxFuture, BoxStream, GenerateRequest, GenerateResponse, MockProvider, Provider,
    ProviderContext, StreamChunk,
};

const LIMIT: Duration = Duration::from_millis(150);

fn request() -> GenerateRequest {
    GenerateRequest {
        model: ModelRef::new("drip/default"),
        messages: vec![Message::new(Role::User, "hello")],
        ..GenerateRequest::default()
    }
}

/// Streams `parts` pieces of text, `gap` apart, then ends; or, with no
/// parts, opens nothing and never ends.
struct Drip {
    parts: usize,
    gap: Duration,
}

impl Provider for Drip {
    fn id(&self) -> &str {
        "drip"
    }

    fn generate<'a>(
        &'a self,
        _request: GenerateRequest,
        _cx: &'a ProviderContext,
    ) -> BoxFuture<'a, AgenkitResult<GenerateResponse>> {
        Box::pin(async { Err(AgenkitError::config("Drip only streams")) })
    }

    fn generate_stream<'a>(
        &'a self,
        _request: GenerateRequest,
        _cx: &'a ProviderContext,
    ) -> BoxStream<'a, AgenkitResult<StreamChunk>> {
        if self.parts == 0 {
            return Box::pin(futures::stream::pending());
        }
        let gap = self.gap;
        Box::pin(
            futures::stream::iter(0..self.parts).then(move |part| async move {
                tokio::time::sleep(gap).await;
                Ok(StreamChunk::Text(part.to_string()))
            }),
        )
    }
}

fn is_silent(error: &AgenkitError) -> bool {
    matches!(
        error,
        AgenkitError::Provider {
            failure: Some(ProviderFailure::RequestTimedOut),
            message,
        } if message.starts_with("The model sent nothing for 0 seconds")
    )
}

#[tokio::test]
async fn a_stream_that_keeps_sending_runs_past_the_limit() {
    // Ten parts 30ms apart take twice the limit in all.
    let provider = SilenceLimit::wrap(
        Arc::new(Drip {
            parts: 10,
            gap: Duration::from_millis(30),
        }),
        LIMIT,
    );
    let cx = ProviderContext::default();
    let parts: Vec<_> = provider.generate_stream(request(), &cx).collect().await;
    assert_eq!(parts.len(), 10);
    assert!(parts.iter().all(Result::is_ok));
}

#[tokio::test]
async fn a_silent_stream_ends_with_an_error() {
    let cx = ProviderContext::default();
    // Nothing at all: the reply never opens.
    let never = SilenceLimit::wrap(
        Arc::new(Drip {
            parts: 0,
            gap: Duration::ZERO,
        }),
        LIMIT,
    );
    let parts: Vec<_> = never.generate_stream(request(), &cx).collect().await;
    assert_eq!(parts.len(), 1);
    assert!(parts[0].as_ref().is_err_and(is_silent), "{parts:?}");

    // A gap longer than the limit after the reply began.
    let stalls = SilenceLimit::wrap(
        Arc::new(Drip {
            parts: 3,
            gap: Duration::from_millis(400),
        }),
        LIMIT,
    );
    let parts: Vec<_> = stalls.generate_stream(request(), &cx).collect().await;
    assert_eq!(parts.len(), 1, "{parts:?}");
    assert!(parts[0].as_ref().is_err_and(is_silent));
}

#[tokio::test]
async fn a_reply_that_doesnt_stream_counts_as_silent_until_it_is_whole() {
    let cx = ProviderContext::default();
    let slow = SilenceLimit::wrap(
        Arc::new(
            MockProvider::new("local")
                .default_text("late")
                .with_delay_ms(400),
        ),
        LIMIT,
    );
    let error = slow
        .generate(request(), &cx)
        .await
        .expect_err("the reply came after the limit");
    assert!(is_silent(&error), "{error:?}");

    let quick = SilenceLimit::wrap(
        Arc::new(MockProvider::new("local").default_text("soon")),
        LIMIT,
    );
    assert_eq!(quick.id(), "local");
    let response = quick.generate(request(), &cx).await.expect("it answers");
    assert_eq!(response.text_output(), "soon");
}
