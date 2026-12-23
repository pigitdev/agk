//! Wasm-safe Agenkitty framework contracts.
//!
//! This crate contains portable data types only: agent specs, framework events,
//! policy/capability decisions, sandbox descriptions, and tool-use planning
//! contracts. Host execution, filesystem access, provider credentials, and
//! process control stay in the `agenkitty` crate, which also provides the `snout` CLI.

pub mod config;
pub mod events;
pub mod machines;
pub mod plan;
pub mod policy;
pub mod recipes;
pub mod sandbox_api;
pub mod secrets;
pub mod sessions;
pub mod ship;
pub mod supervisor;
pub mod tools;

pub use secrets::{body_looks_like_secret, looks_like_secret};

pub use events::{FrameworkEvent, FrameworkEventKind, RunStatus};
pub use machines::{
    DEFAULT_MACHINE_FOLDER, LOCAL_MACHINE_NAME, LocalPowerState, MachineAvailability, MachineCheck,
    MachineCheckOutcome, MachineRequest, MachineRuleFailure, MachineSpec, MachineTool, MachineUse,
    MachineValidationError, MachineWhen, MachinesFile, ParsedHostTarget, RemoteReachability,
    WorkKind, derive_machine_name, evaluate_machine, evaluate_when_rule, format_cores, format_load,
    format_memory, format_storage, parse_host_target, validate_machine_folder,
    validate_machine_name,
};
pub use policy::{
    ApprovalDecision, ApprovalRequest, CapabilitySet, PolicyDecision, PolicyEvaluator, ToolMode,
};
pub use sessions::{
    SessionArtifactLink, SessionCheckpoint, SessionCheckpointKind, SessionClosure,
    SessionConfiguration, SessionEvent, SessionEventCursor, SessionEventKind, SessionEventPolicy,
    SessionEventRange, SessionExport, SessionIdentity, SessionNote, SessionSourceRef,
    SessionStoreKind, SessionSummary, ToolProfile,
};
pub use supervisor::{AgentSpec, BudgetSpec, SandboxSpec, WorkspaceSpec};
pub use tools::{
    ToolClass, ToolKind, ToolLifecycle, ToolSelection, ToolSpec, ToolUseOutcome, ToolUseRequest,
    ToolUseStatus,
};
