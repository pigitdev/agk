use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;

use snout::server::AgenkitBuilder;
use snout_agent::config::AgenkittyConfig;
#[cfg(unix)]
use snout_core::AgenkitError;
use snout_core::AgenkitResult;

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
        &AgenkittyConfig::default(),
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
    config: &AgenkittyConfig,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
    secret_runtime: Arc<SecretRuntime>,
    artifact_runtime: Arc<ArtifactRuntime>,
) -> AgenkitResult<RegisteredProjectTools> {
    let root = root.as_ref();
    let builder = register_secret_tools(builder, secret_runtime.clone())?;
    let builder = register_fs_tools(builder, root)?;
    let builder = register_patch_tools(builder, root)?;
    // Offered only while the session holds a goal of its own.
    let builder = builder.tool(super::GoalPlanTool::new(root, session_runtime.clone()));
    let builder = register_session_tools(builder, session_runtime);
    let builder = register_memory_tools(builder, memory_runtime);
    let builder = register_artifact_tools(builder, artifact_runtime);
    // Offered only on planning turns, which pick it by name.
    let builder = builder.tool(super::PlanWriteTool::new(root));
    let builder = builder.tool(super::TestTool::new(root));
    #[cfg(unix)]
    let processes = ProcessTable::new();
    #[cfg(unix)]
    let builder = process::register_process_tools_in(
        builder,
        root,
        &ProcessToolConfig {
            secret_runtime: Some(secret_runtime),
            ..command_sandbox(root, config)?
        },
        processes.clone(),
    )?;
    #[cfg(not(unix))]
    let _ = config;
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
        &AgenkittyConfig::default(),
        session_runtime,
        memory_runtime,
        secret_runtime,
        artifact_runtime,
        skill_runtime,
    )?
    .builder)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn register_project_tools_with_skills(
    builder: AgenkitBuilder,
    root: impl AsRef<Path>,
    config: &AgenkittyConfig,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
    secret_runtime: Arc<SecretRuntime>,
    artifact_runtime: Arc<ArtifactRuntime>,
    skill_runtime: Arc<SkillRuntime>,
) -> AgenkitResult<RegisteredProjectTools> {
    let mut registration = register_project_tools(
        builder,
        root,
        config,
        session_runtime,
        memory_runtime,
        secret_runtime,
        artifact_runtime,
    )?;
    registration.builder = register_skill_tools(registration.builder, skill_runtime);
    Ok(registration)
}

/// The project's `[workspace] writable_roots` and `[sandbox] network`, as the
/// process tools' sandbox settings. The workspace and `/tmp` stay writable
/// either way.
#[cfg(unix)]
pub(crate) fn command_sandbox(
    root: &Path,
    config: &AgenkittyConfig,
) -> AgenkitResult<ProcessToolConfig> {
    let extra_writable_roots = config
        .workspace
        .writable_roots
        .iter()
        .map(|path| {
            if path.starts_with("~") {
                return Err(AgenkitError::config(format!(
                    "workspace.writable_roots: write `{}` as a full path; `~` is not expanded",
                    path.display()
                )));
            }
            Ok(if path.is_absolute() {
                path.clone()
            } else {
                root.join(path)
            })
        })
        .filter(|path| path.as_deref() != Ok(root))
        .collect::<AgenkitResult<Vec<PathBuf>>>()?;
    Ok(ProcessToolConfig {
        extra_writable_roots,
        allow_network: config.sandbox.network,
        ..ProcessToolConfig::default()
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_project_config_sets_where_commands_write_and_whether_they_reach_the_network() {
        let root = Path::new("/work/project");
        let defaults = command_sandbox(root, &AgenkittyConfig::default()).unwrap();
        assert!(defaults.extra_writable_roots.is_empty());
        assert!(!defaults.allow_network);

        let config: AgenkittyConfig = toml::from_str(
            "[workspace]\nwritable_roots = [\".\", \"build\", \"/mnt/cache\"]\n\n[sandbox]\nnetwork = true\n",
        )
        .unwrap();
        let sandbox = command_sandbox(root, &config).unwrap();
        assert_eq!(
            sandbox.extra_writable_roots,
            [
                PathBuf::from("/work/project/build"),
                PathBuf::from("/mnt/cache")
            ]
        );
        assert!(sandbox.allow_network);

        let tilde: AgenkittyConfig =
            toml::from_str("[workspace]\nwritable_roots = [\"~/cache\"]\n").unwrap();
        let error = command_sandbox(root, &tilde).unwrap_err().to_string();
        assert!(error.contains("full path"), "{error}");
    }
}
