use std::path::Path;
use std::sync::Arc;

use agk::server::AgenkitBuilder;
use agk_core::AgenkitResult;

use super::{
    ArtifactRuntime, InMemoryArtifactStore, MemoryRuntime, SecretRuntime, SessionRuntime,
    SkillRuntime, register_artifact_tools, register_fs_tools, register_memory_tools,
    register_patch_tools, register_secret_tools, register_session_tools, register_skill_tools,
};
#[cfg(unix)]
use super::{ProcessTable, ProcessToolConfig, process};

pub fn register_tools(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
) -> AgenkitResult<AgenkitBuilder> {
    register_tools_with_session_runtime(builder, root, Arc::new(SessionRuntime::in_memory()))
}

/// Register the repo tools with a caller-owned session runtime and an internal
/// in-memory memory runtime. Retained for callers that do not drive memory.
pub fn register_tools_with_session_runtime(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    session_runtime: Arc<SessionRuntime>,
) -> AgenkitResult<AgenkitBuilder> {
    register_tools_with_runtimes(
        builder,
        root,
        session_runtime,
        Arc::new(MemoryRuntime::in_memory()),
    )
}

/// Register the repo tools with caller-owned session and memory runtimes. The
/// runner passes the same runtimes it injects per tool call so the
/// `context_token` handshake resolves.
pub fn register_tools_with_secret_runtime(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    secret_runtime: Arc<SecretRuntime>,
) -> AgenkitResult<AgenkitBuilder> {
    register_tools_with_all_runtimes(
        builder,
        root,
        Arc::new(SessionRuntime::in_memory()),
        Arc::new(MemoryRuntime::in_memory()),
        secret_runtime,
    )
}

pub fn register_tools_with_runtimes(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
) -> AgenkitResult<AgenkitBuilder> {
    register_tools_with_all_runtimes(
        builder,
        root,
        session_runtime,
        memory_runtime,
        Arc::new(SecretRuntime::empty()),
    )
}

/// Register the repo tools with caller-owned session, memory, and secret
/// runtimes (the artifact runtime defaults to in-memory with the project root
/// as its link workspace; pass a caller-owned one via
/// [`register_tools_with_all_runtimes_and_artifacts`]).
pub fn register_tools_with_all_runtimes(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
    secret_runtime: Arc<SecretRuntime>,
) -> AgenkitResult<AgenkitBuilder> {
    let artifact_runtime = Arc::new(ArtifactRuntime::new(Arc::new(
        InMemoryArtifactStore::new().with_workspace_root(root.as_ref()),
    )));
    register_tools_with_all_runtimes_and_artifacts(
        builder,
        root,
        session_runtime,
        memory_runtime,
        secret_runtime,
        artifact_runtime,
    )
}

/// Register the repo tools with caller-owned session, memory, secret, and
/// artifact runtimes.
pub fn register_tools_with_all_runtimes_and_artifacts(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
    secret_runtime: Arc<SecretRuntime>,
    artifact_runtime: Arc<ArtifactRuntime>,
) -> AgenkitResult<AgenkitBuilder> {
    Ok(register_project_tools(
        builder,
        root,
        session_runtime,
        memory_runtime,
        secret_runtime,
        artifact_runtime,
    )?
    .builder)
}

pub(crate) struct RegisteredProjectTools {
    pub builder: AgenkitBuilder,
    #[cfg(unix)]
    pub processes: ProcessTable,
}

fn register_project_tools(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
    secret_runtime: Arc<SecretRuntime>,
    artifact_runtime: Arc<ArtifactRuntime>,
) -> AgenkitResult<RegisteredProjectTools> {
    let root = root.as_ref();
    let builder = register_secret_tools(builder, secret_runtime.clone())?;
    let builder = register_fs_tools(builder, root)?;
    let builder = register_patch_tools(builder, root)?;
    let builder = register_session_tools(builder, session_runtime);
    let builder = register_memory_tools(builder, memory_runtime);
    let builder = register_artifact_tools(builder, artifact_runtime);
    #[cfg(unix)]
    let processes = ProcessTable::new();
    #[cfg(unix)]
    let builder = process::register_process_tools_in(
        builder,
        root,
        &ProcessToolConfig {
            secret_runtime: Some(secret_runtime),
            ..ProcessToolConfig::default()
        },
        processes.clone(),
    )?;
    Ok(RegisteredProjectTools {
        builder,
        #[cfg(unix)]
        processes,
    })
}

/// Register the repo tools plus the skill family against a caller-owned
/// skill runtime (RFC-121). The runner passes the same runtime it injects per
/// tool call so the `context_token` handshake resolves.
#[allow(clippy::too_many_arguments)]
pub fn register_tools_with_all_runtimes_artifacts_and_skills(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
    secret_runtime: Arc<SecretRuntime>,
    artifact_runtime: Arc<ArtifactRuntime>,
    skill_runtime: Arc<SkillRuntime>,
) -> AgenkitResult<AgenkitBuilder> {
    Ok(register_project_tools_with_skills(
        builder,
        root,
        session_runtime,
        memory_runtime,
        secret_runtime,
        artifact_runtime,
        skill_runtime,
    )?
    .builder)
}

pub(crate) fn register_project_tools_with_skills(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
    secret_runtime: Arc<SecretRuntime>,
    artifact_runtime: Arc<ArtifactRuntime>,
    skill_runtime: Arc<SkillRuntime>,
) -> AgenkitResult<RegisteredProjectTools> {
    let mut registration = register_project_tools(
        builder,
        root,
        session_runtime,
        memory_runtime,
        secret_runtime,
        artifact_runtime,
    )?;
    registration.builder = register_skill_tools(registration.builder, skill_runtime);
    Ok(registration)
}
