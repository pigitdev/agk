//! Host runtime for providers, flows, agents, tools, and conversation sessions.

pub mod agenkit;
pub mod agent;
pub mod artifact;
pub mod bridge;
pub mod catalog;
mod catalogue_cache;
mod code_mode;
pub mod context;
pub mod credentials;
pub mod embed;
pub mod flow;
pub mod generate;
mod http;
mod identity;
/// Shared model↔tool loop primitives (the model call + tool dispatch + a trace
/// observer) used by both the single-shot typed agent loop and the long-lived
/// runtime, so the engine lives once and both lifecycles emit the same trace.
mod loop_core;
mod model;
mod model_registry;
mod model_sources;
pub mod oauth;
pub mod observe;
pub mod overflow;
pub mod parallel;
mod partial_json;
pub mod provider;
pub mod reduce;
pub mod retrieval;
pub mod run;
/// The long-lived, multi-turn agent runtime (Layer 2): a conversational
/// `AgentSession` over the W7 session layer, with a typed event firehose and
/// (L3) steering hooks.
pub mod runtime;
mod schema;
/// Durable, branchable conversation sessions (roadmap W7) — a single-writer
/// append-only event log with parent-pointer forks and compaction checkpoints.
pub mod session;
/// A limit on how long a model may send nothing, when the host sets one.
mod silence;
mod spans;
pub mod thread;
pub mod tool;

pub use agenkit::{
    Agenkit, AgenkitBuilder, FlowCall, FlowKey, PublicFlowStream, TypedFlowCall, with_principal,
};
pub use agent::{AgentRun, AiAgent, AiAgentBuilder};
pub use artifact::{
    ArtifactCx, ArtifactFuture, ArtifactGroup, ArtifactOrigin, ArtifactSink,
    ArtifactSinkCapabilities, Artifacts, BlobArtifactSink, MediaStream, MediaStreamMode,
    MediaStreamSpec, MemoryArtifactSink, NewArtifact, verify_artifact_sink,
};
pub use async_trait::async_trait;
pub use bridge::{PublicFlowError, stream_filter};
pub use catalog::{
    GenerationKind, GenerationModel, ImageGenerationConfig, VideoGenerationConfig,
    generation_models,
};
pub use code_mode::{
    CODE_MODE_TOOL_ID, CodeCellHost, CodeModeInput, CodeModeTool, serve_code_cell,
};
pub use context::{AiContext, AiToolContext, AppState, EmbedContext, RetrievalContext};
pub use credentials::{EnvCredentials, ProviderCredential, ProviderCredentials, SecretString};
pub use embed::{AiEmbedder, DynEmbedder, EmbedderRegistry};
pub use flow::{AiFlowContext, Flow, FlowDef, FlowHandler, FlowRegistry, RetrieveBuilder};
pub use generate::{Ai, AiStructured};
pub use http::http_client_builder;
pub use identity::{AuthUser, AuthenticationRequired, Permission, Principal, Role};
pub use model::{Model, ModelInfo, PriceTier, Pricing, ThinkingStyle};
pub use model_registry::{
    DEFAULT_MODEL_REFRESH_INTERVAL, ModelRegistry, ModelRegistryBuilder, ModelSource, PriceSource,
    RefreshFailure, RefreshFailureReason, RefreshReport, RefreshSourceKind,
};
pub use model_sources::{
    FilePrices, MODELS_DEV_URL, ModelsDev, OpenAiModelSource, OpenRouterModelSource,
};
#[doc(hidden)]
pub use model_sources::{ModelDiscoveryHttp, model_limit, model_rows, model_time};
pub use oauth::{
    Authorization, OAuthConfig, OAuthCredentials, OAuthError, OAuthToken, OAuthTokenStore,
    StoreFuture, begin_authorization, complete_authorization, refresh,
};
pub use observe::{emit_trace_event, to_observed_event};
pub use overflow::{ContextHeadroom, context_headroom, estimate_input_tokens, is_context_overflow};
pub use parallel::ParallelBuilder;
pub use provider::{
    BoxFuture, BoxStream, FinishReason, GenerateRequest, GenerateResponse, MockProvider, Provider,
    ProviderCapabilities, ProviderContext, ProviderRegistry, StreamChunk,
};
pub use reduce::ReduceBuilder;
pub use retrieval::{AiRetriever, DynRetriever, RetrieverRegistry, retriever_as_tool};
pub use runtime::{
    AbortHandle, AgentConfig, AgentEvent, AgentEventRedactor, AgentSession, AgentSessionBuilder,
    CapturePolicy, GoalCheck, StopReason, ToolDecision, ToolEnded, ToolOutcome,
};
pub use snout_core::FlowDescriptor;
// Beside [`AgentEventRedactor`]: the policy it applies and the wire type it
// produces (both live in the wasm-safe core crate so clients can decode).
pub use snout_core::{AgentWireEvent, GoalVerdict, Redactor, WireStopReason};
// Beside [`ToolDecision`]: the parameter type a `before_tool_call` hook receives.
pub use snout_core::ToolCall;
pub use thread::{
    AgentThreadHandle, AgentThreadMeta, AgentThreadStore, SessionThreadStore, ThreadBuilder,
    ThreadOwner,
};
pub use tool::{AiTool, DynTool, ToolRegistry};
