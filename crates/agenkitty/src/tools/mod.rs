//! Host adapters for Agenkitty tool contracts.

pub mod artifacts;
pub mod fs;
mod goal_plan;
#[cfg(unix)]
pub mod mcp;
pub mod memory;
pub mod network;
pub mod patch;
mod plan_write;
#[cfg(unix)]
pub mod process;
pub(crate) mod provider_web;
mod registration;
pub mod secrets;
mod selection;
pub mod session;
mod ship;
pub mod skills;
pub mod specs;
mod test;
pub(crate) mod web_search_lessons;

pub use agenkitty_core::tools::*;
pub use artifacts::{
    ARTIFACT_DELETE_TOOL_ID, ARTIFACT_LINK_TOOL_ID, ARTIFACT_LIST_TOOL_ID, ARTIFACT_READ_TOOL_ID,
    ARTIFACT_WRITE_TOOL_ID, ArtifactRuntime, ArtifactScope, CurrentArtifactContext,
    InMemoryArtifactStore, LocalArtifactStore, known_artifact_tool_ids, register_artifact_tools,
    resolve_artifact_tool_ids,
};
pub use fs::{
    FS_APPEND_TOOL_ID, FS_COPY_TOOL_ID, FS_EXISTS_TOOL_ID, FS_LIST_TOOL_ID, FS_MKDIR_TOOL_ID,
    FS_MOVE_TOOL_ID, FS_READ_TOOL_ID, FS_REMOVE_TOOL_ID, FS_SEARCH_TOOL_ID, FS_STAT_TOOL_ID,
    FS_WRITE_TOOL_ID, FsAppendInput, FsAppendTool, FsCopyInput, FsCopyTool, FsExistsEntry,
    FsExistsInput, FsExistsOutput, FsExistsTool, FsListEntry, FsListInput, FsListOutput,
    FsListTool, FsMkdirInput, FsMkdirTool, FsMoveInput, FsMoveTool, FsMutationOperation,
    FsMutationOutput, FsPathKind, FsReadInput, FsReadLine, FsReadOutput, FsReadTool, FsRemoveInput,
    FsRemoveTool, FsSearchEngine, FsSearchHit, FsSearchInput, FsSearchOutput, FsSearchTool,
    FsStatInput, FsStatOutput, FsStatTool, FsWriteInput, FsWriteTool,
    default_read_only_tool_ids as default_fs_read_only_tool_ids, register_fs_tools,
    resolve_tool_ids as resolve_fs_tool_ids,
};
pub use goal_plan::{GoalPlanInput, GoalPlanOutput, GoalPlanTool};
#[cfg(unix)]
pub use mcp::{
    CapabilitySet, MCP_CALL_TOOL_ID, MCP_GET_PROMPT_TOOL_ID, MCP_NAMESPACE,
    MCP_READ_RESOURCE_TOOL_ID, MCP_SERVERS_TOOL_ID, MCP_TOOLS_TOOL_ID, McpRuntime, McpScope,
    McpServerConfig, McpTransportConfig, NetworkCapability, ProcessCapability,
    default_mcp_tool_ids, known_mcp_tool_ids, namespaced_tool_id, register_mcp_tools,
};
pub use memory::{
    CurrentMemoryContext, InMemoryMemoryStore, LocalJsonlMemoryStore, MEMORY_FORGET_TOOL_ID,
    MEMORY_READ_TOOL_ID, MEMORY_SEARCH_TOOL_ID, MEMORY_UPDATE_TOOL_ID, MEMORY_WRITE_TOOL_ID,
    MemoryRuntime, MemoryScope, known_memory_tool_ids, register_memory_tools,
    resolve_memory_tool_ids,
};
pub use network::{
    NET_DOWNLOAD_TOOL_ID, NET_FETCH_TOOL_ID, NET_RESOLVE_TOOL_ID, NetDownloadInput,
    NetDownloadOutput, NetDownloadTool, NetFetchInput, NetFetchOutput, NetFetchTool, NetPolicy,
    NetResolveInput, NetResolveOutput, NetResolveTool, known_network_tool_ids,
    register_network_tools, register_network_tools_with_artifacts,
};
pub use patch::{
    PATCH_APPLY_TOOL_ID, PATCH_PREVIEW_TOOL_ID, PatchApplyTool, PatchFileSummary, PatchInput,
    PatchOperation, PatchOutput, PatchPreviewTool, known_patch_tool_ids, register_patch_tools,
};
pub use plan_write::{PlanWriteInput, PlanWriteOutput, PlanWriteTool};
#[cfg(unix)]
pub use process::{
    CapturedStream, PROCESS_KILL_TOOL_ID, PROCESS_READ_TOOL_ID, PROCESS_RUN_TOOL_ID,
    PROCESS_SPAWN_TOOL_ID, PROCESS_WRITE_TOOL_ID, ProcessKillInput, ProcessKillOutput,
    ProcessKillTool, ProcessReadInput, ProcessReadOutput, ProcessReadTool, ProcessRunInput,
    ProcessRunOutput, ProcessRunTool, ProcessSpawnInput, ProcessSpawnOutput, ProcessSpawnTool,
    ProcessTable, ProcessToolConfig, ProcessWriteInput, ProcessWriteOutput, ProcessWriteTool,
    ResourceLimits, SandboxBackend, SandboxPolicy, default_process_tool_ids,
    known_process_tool_ids, register_process_tools, register_process_tools_with,
};
pub use secrets::{
    AgentSecretResolver, EnvSecretResolver, InMemorySecretResolver, SECRET_LIST_TOOL_ID,
    SECRET_REQUEST_TOOL_ID, SECRET_REVOKE_TOOL_ID, SECRET_USE_TOOL_ID, SecretGrant, SecretGrantKey,
    SecretListInput, SecretListOutput, SecretListTool, SecretMetadata, SecretRequestInput,
    SecretRequestOutput, SecretRequestPolicy, SecretRequestTool, SecretRevokeInput,
    SecretRevokeOutput, SecretRevokeTool, SecretRuntime, SecretScope, SecretUseInput,
    SecretUseOutput, SecretUseTool, known_secret_tool_ids, register_secret_tools,
};
pub(crate) use ship::ShipTool;
pub use skills::{
    CurrentSkillContext, SKILL_READ_TOOL_ID, SKILL_USE_TOOL_ID, SkillReadInput, SkillReadOutput,
    SkillReadTool, SkillRuntime, SkillUseInput, SkillUseOutput, SkillUseTool, known_skill_tool_ids,
    limits_from_config, register_skill_tools, resolve_skill_roots, resolve_skill_tool_ids,
};
pub use specs::builtin_tool_specs;
pub use test::{TestInput, TestOutput, TestTool};

pub use session::{
    CurrentSessionContext, InMemorySessionMetadataStore, LocalJsonlSessionMetadataStore,
    SESSION_CHECKPOINT_TOOL_ID, SESSION_EVENTS_TOOL_ID, SESSION_INFO_TOOL_ID, SESSION_NOTE_TOOL_ID,
    SESSION_SEARCH_TOOL_ID, SESSION_SUMMARY_TOOL_ID, SessionCheckpointInput,
    SessionCheckpointKindSpec, SessionCheckpointOutput, SessionCheckpointTool, SessionEventFilter,
    SessionEventKindFilter, SessionEventRangeSpec, SessionEventView, SessionEventsInput,
    SessionEventsOutput, SessionEventsTool, SessionInfoInput, SessionInfoOutput, SessionInfoTool,
    SessionMetadataCloseResult, SessionMetadataStore, SessionNoteInput, SessionNoteOutput,
    SessionNoteTool, SessionRuntime, SessionSearchInput, SessionSearchOutput, SessionSearchTool,
    SessionSourceRefSpec, SessionSummaryInput, SessionSummaryOutput, SessionSummaryTool,
    current_time_ms, default_session_tool_ids, known_session_tool_ids, register_session_tools,
    resolve_session_tool_ids, session_event_from_framework,
};

#[cfg(unix)]
pub(crate) use registration::command_sandbox;
pub(crate) use registration::register_project_tools_with_skills;
pub use registration::{
    register_tools, register_tools_with_all_runtimes,
    register_tools_with_all_runtimes_and_artifacts,
    register_tools_with_all_runtimes_artifacts_and_skills, register_tools_with_runtimes,
    register_tools_with_secret_runtime, register_tools_with_session_runtime,
};
pub(crate) use selection::resolve_tool_ids_with_extra;
pub use selection::{default_read_only_tool_ids, resolve_tool_ids};
