//! The curated authoring prelude (RFC-093 §D14).
//!
//! `use snout::prelude::*;` brings the everyday surface into scope:
//! the runtime entry points, the typed author traits, the flow context, and
//! the core payload types most flows touch. It is host-only — the browser
//! consumes events exposed by the host transport.

pub use crate::server::{
    Agenkit, AgenkitBuilder, AgentThreadHandle, Ai, AiAgent, AiAgentBuilder, AiEmbedder,
    AiFlowContext, AiRetriever, AiTool, AiToolContext, BoxFuture, EmbedContext, Flow, MockProvider,
    Provider, RetrievalContext,
};

pub use snout_core::{
    AgenkitError, AgenkitResult, Content, ContentPart, EmbedderDescriptor, FlowStreamEvent,
    Message, ModelRef, ParallelJoin, RetrievalQuery, RetrievalSet, RetrieverDescriptor, Role,
    SchemaRef, StreamMode, ToolDescriptor,
};

/// `schemars::JsonSchema` — derive it on structured-output types so the runtime
/// can constrain and validate generation. Also reachable as
/// `snout::schemars` for the crate path.
pub use schemars::JsonSchema;
