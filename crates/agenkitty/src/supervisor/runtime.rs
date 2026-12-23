use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use agk::prelude::{Agenkit, AgenkitBuilder, ModelRef};
use agk::server::SecretString;
use agk::server::session::JsonlSessionStore;
use agk::server::{
    AgentConfig, AgentEvent, AgentEventRedactor, AgentSession, AuthUser, GoalVerdict, MockProvider,
    Principal, SessionThreadStore, StopReason, ToolCall, ToolDecision, ToolEnded,
};
use agk_core::{AgentThreadId, AgentWireEvent, Content, Message, Redactor};
use agk_oai::OpenAiProvider;
use agk_qwen::QwenProvider;
use anyhow::{Context, Result, bail};
use futures::StreamExt;
use futures::future::BoxFuture;

use crate::attachments::{UnsupportedImageModel, has_images, model_accepts_images};
use crate::events::{FrameworkEvent, RunStatus};
use crate::policy::{ToolApprover, no_approver_reason};
use crate::project::load_project_config;
use crate::recipes::{Gate, RecipeTrust};
use crate::sessions::{LOCAL_PRINCIPAL, SessionHost, project_id_from_root};
use crate::settings::{ConfigChange, SessionSettings, session_tool_decision};
#[cfg(unix)]
use crate::tools::ProcessTable;
#[cfg(unix)]
use crate::tools::mcp::{
    McpRuntime, McpServerConfig, native::bind_credentials, registry::register_session_mcp_tools,
};
use crate::tools::session::{SessionEventFilter, redact_json, redact_text};
use crate::tools::{
    ArtifactRuntime, ArtifactScope, CurrentArtifactContext, CurrentMemoryContext,
    CurrentSessionContext, CurrentSkillContext, InMemoryArtifactStore, LocalArtifactStore,
    LocalJsonlMemoryStore, LocalJsonlSessionMetadataStore, MemoryRuntime, SecretRuntime,
    SessionRuntime, SkillRuntime, builtin_tool_specs, current_time_ms, known_artifact_tool_ids,
    known_memory_tool_ids, known_session_tool_ids, known_skill_tool_ids, register_memory_tools,
    register_project_tools_with_skills, register_session_tools, session_event_from_framework,
};
use agenkitty_core::config::PolicyConfigSection;
use agenkitty_core::{
    ApprovalDecision, ApprovalRequest, PolicyDecision, PolicyEvaluator, SessionArtifactLink,
    SessionConfiguration, SessionEvent, SessionEventKind, SessionIdentity, SessionSourceRef,
    SessionStoreKind, ToolMode, ToolProfile,
};

#[derive(Clone, Debug)]
pub struct AgentRunOptions {
    pub agent_id: String,
    pub model: String,
    pub system: String,
    pub prompt: String,
    pub thread_id: Option<String>,
    /// Model steps allowed per turn. Zero means unlimited.
    pub max_steps_per_turn: u32,
    pub tool_ids: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct AgentRunReport {
    pub thread_id: String,
    pub session: SessionIdentity,
    pub events: Vec<FrameworkEvent>,
}

impl AgentRunReport {
    pub fn failed(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(&event.kind, crate::events::FrameworkEventKind::Failed))
    }
}

struct TurnLock(File);

impl Drop for TurnLock {
    fn drop(&mut self) {
        // A forked child can still hold a copy of this descriptor until exec.
        // Unlock now so the next turn can start as soon as this guard ends.
        let _ = self.0.unlock();
    }
}

#[derive(Clone)]
pub struct FrameworkRunner {
    agenkit: Agenkit,
    session_runtime: Arc<SessionRuntime>,
    memory_runtime: Arc<MemoryRuntime>,
    artifact_runtime: Arc<ArtifactRuntime>,
    /// The secret runtime registered with the tools. Retained so `with_approver`
    /// can share the runner's one approver with the secret-grant gate. Empty
    /// (no resolver) for runners that don't register secret tools.
    secret_runtime: Arc<SecretRuntime>,
    /// The skill runtime registered with the tools (RFC-121). Empty for
    /// project-less runners; the project constructors discover per the
    /// `[skills]` config. Retained so the host can render the system-prompt
    /// index from the same view the tools enforce.
    skill_runtime: Arc<SkillRuntime>,
    #[cfg(unix)]
    processes: Option<ProcessTable>,
    /// Stable project id for this runner, derived from the canonical project
    /// root. `None` for project-less runners (mock / bare provider). Used to seed
    /// `SessionIdentity::project_id` on a fresh run so project/agent memory has a
    /// namespace.
    project_id: Option<String>,
    transcript_store: SessionStoreKind,
    turn_lock_root: Option<PathBuf>,
    /// The central tool-call policy gate (F1): built-in specs + the project's
    /// `[policy]` overrides, consulted in `before_tool_call` before any
    /// context injection. Project-less runners evaluate under the defaults.
    policy: Arc<PolicyEvaluator>,
    /// `[titles] model`: the model that names sessions in place of each
    /// session's own chat model.
    title_model: Option<String>,
    /// `[goals] model`: the model that checks goals in place of each
    /// session's own chat model.
    goal_model: Option<String>,
    /// `[plan]`: the limits a plan starts on its own within (RFC-123).
    plan_defaults: agenkitty_core::config::PlanConfigSection,
    /// A goal for the next turns of this runner in place of the session's
    /// own, such as a plan task's: it isn't saved, and stays when met.
    turn_goal: Option<String>,
    /// The host approver for `Ask` decisions (M1d). `None` = headless: every
    /// Ask fails closed.
    approver: Option<Arc<dyn ToolApprover>>,
    /// What a host hears around each tool call of a turn, after approval.
    tool_hooks: Option<Arc<dyn ToolHooks>>,
    settings: Option<SessionSettings>,
    #[cfg(unix)]
    mcp: Option<Arc<McpRuntime>>,
}

/// What a host hears around the tool calls of a runner's turns, beside the
/// approver. A call the person refused never reaches it.
pub trait ToolHooks: Send + Sync {
    /// A tool is about to run. Blocking it tells the model why; any other
    /// decision lets it run.
    fn before_tool<'a>(&'a self, call: &'a ToolCall) -> BoxFuture<'a, ToolDecision>;

    /// A batch of tool calls ended, its results saved. Awaited before the
    /// model is asked again.
    fn tools_ended<'a>(&'a self, ended: &'a [ToolEnded]) -> BoxFuture<'a, ()>;
}

#[cfg(unix)]
struct McpApprovalScope<'a>(&'a McpRuntime);

#[cfg(unix)]
impl Drop for McpApprovalScope<'_> {
    fn drop(&mut self) {
        self.0.set_turn_approver(None);
    }
}

/// The evaluator for runners without a project config: every tool's
/// spec-declared default mode rules.
fn default_policy() -> Arc<PolicyEvaluator> {
    Arc::new(PolicyEvaluator::new(
        PolicyConfigSection::default(),
        builtin_tool_specs(),
    ))
}

#[derive(Clone)]
pub struct QwenProviderConfig {
    pub api_key: SecretString,
    pub base_url: String,
    pub default_model: String,
}

impl QwenProviderConfig {
    pub fn from_env(default_model: impl Into<String>) -> Result<Self> {
        let api_key = std::env::var("QWEN_API_KEY").context("QWEN_API_KEY is not set")?;
        let base_url = std::env::var("QWEN_BASE_URL").context("QWEN_BASE_URL is not set")?;
        Ok(Self {
            api_key: SecretString::new(api_key),
            base_url,
            default_model: default_model.into(),
        })
    }
}

/// Put `call` to the host's approver, showing `detail`. An error says why it
/// may not run; without an approver none may.
async fn ask(
    approver: Option<&Arc<dyn ToolApprover>>,
    call: &ToolCall,
    reason: String,
    detail: serde_json::Value,
) -> std::result::Result<(), String> {
    let Some(approver) = approver else {
        return Err(no_approver_reason(&reason));
    };
    let request = ApprovalRequest::new(call.tool_id.as_str(), reason)
        .with_call_id(call.id.clone())
        .with_detail(detail);
    match approver.approve(request).await {
        ApprovalDecision::Approved => Ok(()),
        ApprovalDecision::Denied { reason } => Err(reason),
    }
}

/// Keep that the person let these recipes run. Failing to only asks again.
fn trust_recipes(trust: Option<&RecipeTrust>, workspace: &Path, text: &str) {
    if let Some(trust) = trust
        && let Err(error) = trust.trust(workspace, text)
    {
        tracing::warn!(%error, "could not keep that the recipes are trusted");
    }
}

impl FrameworkRunner {
    pub fn mock() -> Self {
        let session_runtime = Arc::new(SessionRuntime::in_memory());
        let memory_runtime = Arc::new(MemoryRuntime::in_memory());
        let agenkit = register_memory_tools(
            register_session_tools(
                Agenkit::builder()
                    .provider(MockProvider::new("local").default_text("hello from agenkitty mock"))
                    .default_model(ModelRef::new("local/default")),
                session_runtime.clone(),
            ),
            memory_runtime.clone(),
        )
        .build()
        .expect("mock runtime is valid");
        Self {
            agenkit,
            session_runtime,
            memory_runtime,
            artifact_runtime: Arc::new(ArtifactRuntime::in_memory()),
            secret_runtime: Arc::new(SecretRuntime::empty()),
            skill_runtime: Arc::new(SkillRuntime::empty()),
            #[cfg(unix)]
            processes: None,
            project_id: None,
            transcript_store: SessionStoreKind::InMemory,
            turn_lock_root: None,
            policy: default_policy(),
            title_model: None,
            goal_model: None,
            plan_defaults: Default::default(),
            turn_goal: None,
            approver: None,
            tool_hooks: None,
            settings: None,
            #[cfg(unix)]
            mcp: None,
        }
    }

    pub fn mock_for_project(root: impl AsRef<Path>) -> Result<Self> {
        Self::from_builder_with_repo_tools(mock_builder(), root)
    }

    pub fn mock_for_project_with_session_root(
        root: impl AsRef<Path>,
        session_root: impl AsRef<Path>,
    ) -> Result<Self> {
        Self::from_builder_with_repo_tools_and_session_root(mock_builder(), root, session_root)
    }

    pub fn qwen_from_env(default_model: impl Into<String>) -> Result<Self> {
        Self::qwen(QwenProviderConfig::from_env(default_model)?)
    }

    pub fn qwen(config: QwenProviderConfig) -> Result<Self> {
        Self::from_builder(qwen_builder(config))
    }

    pub fn qwen_for_project(config: QwenProviderConfig, root: impl AsRef<Path>) -> Result<Self> {
        Self::from_builder_with_repo_tools(qwen_builder(config), root)
    }

    pub fn qwen_for_project_with_session_root(
        config: QwenProviderConfig,
        root: impl AsRef<Path>,
        session_root: impl AsRef<Path>,
    ) -> Result<Self> {
        Self::from_builder_with_repo_tools_and_session_root(
            qwen_builder(config),
            root,
            session_root,
        )
    }

    pub fn openai_compatible(
        alias: impl Into<String>,
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
    ) -> Result<Self> {
        let provider = OpenAiProvider::new(alias, api_key).with_base_url(base_url);
        Self::from_builder(
            Agenkit::builder()
                .provider(provider)
                .default_model(ModelRef::new(default_model)),
        )
    }

    fn from_builder(builder: AgenkitBuilder) -> Result<Self> {
        let session_runtime = Arc::new(SessionRuntime::in_memory());
        let memory_runtime = Arc::new(MemoryRuntime::in_memory());
        let agenkit = register_memory_tools(
            register_session_tools(builder, session_runtime.clone()),
            memory_runtime.clone(),
        )
        .build()?;
        Ok(Self {
            agenkit,
            session_runtime,
            memory_runtime,
            artifact_runtime: Arc::new(ArtifactRuntime::in_memory()),
            secret_runtime: Arc::new(SecretRuntime::empty()),
            skill_runtime: Arc::new(SkillRuntime::empty()),
            #[cfg(unix)]
            processes: None,
            project_id: None,
            transcript_store: SessionStoreKind::InMemory,
            turn_lock_root: None,
            policy: default_policy(),
            title_model: None,
            goal_model: None,
            plan_defaults: Default::default(),
            turn_goal: None,
            approver: None,
            tool_hooks: None,
            settings: None,
            #[cfg(unix)]
            mcp: None,
        })
    }

    pub fn openai_compatible_for_project(
        alias: impl Into<String>,
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        root: impl AsRef<Path>,
    ) -> Result<Self> {
        let provider = OpenAiProvider::new(alias, api_key).with_base_url(base_url);
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new(default_model));
        Self::from_builder_with_repo_tools(builder, root)
    }

    pub fn openai_compatible_for_project_with_session_root(
        alias: impl Into<String>,
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        root: impl AsRef<Path>,
        session_root: impl AsRef<Path>,
    ) -> Result<Self> {
        let provider = OpenAiProvider::new(alias, api_key).with_base_url(base_url);
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new(default_model));
        Self::from_builder_with_repo_tools_and_session_root(builder, root, session_root)
    }

    fn from_builder_with_repo_tools(
        builder: AgenkitBuilder,
        root: impl AsRef<Path>,
    ) -> Result<Self> {
        let project_id = Some(project_id_from_root(root.as_ref()));
        let config = load_project_config(root.as_ref())?;
        let policy = Arc::new(PolicyEvaluator::new(
            config.policy.clone(),
            builtin_tool_specs(),
        ));
        let session_runtime = Arc::new(SessionRuntime::in_memory());
        let memory_runtime = Arc::new(MemoryRuntime::in_memory());
        let artifact_runtime = Arc::new(ArtifactRuntime::new(Arc::new(
            InMemoryArtifactStore::new().with_workspace_root(root.as_ref()),
        )));
        let secret_runtime = Arc::new(SecretRuntime::empty());
        let skill_runtime = Arc::new(SkillRuntime::from_config(root.as_ref(), &config.skills));
        let registration = register_project_tools_with_skills(
            builder,
            root,
            &config,
            session_runtime.clone(),
            memory_runtime.clone(),
            secret_runtime.clone(),
            artifact_runtime.clone(),
            skill_runtime.clone(),
        )?;
        Ok(Self {
            agenkit: registration
                .builder
                .model_silence(model_silence(&config))
                .build()?,
            session_runtime,
            memory_runtime,
            artifact_runtime,
            secret_runtime,
            skill_runtime,
            #[cfg(unix)]
            processes: Some(registration.processes),
            project_id,
            transcript_store: SessionStoreKind::InMemory,
            turn_lock_root: None,
            policy,
            title_model: config.titles.model.clone(),
            goal_model: config.goals.model.clone(),
            plan_defaults: config.plan.clone(),
            turn_goal: None,
            approver: None,
            tool_hooks: None,
            settings: None,
            #[cfg(unix)]
            mcp: None,
        })
    }

    /// A runner over `builder`'s providers (a host's own, or a scripted
    /// [`MockProvider`] in a host's tests) with the project's tools in
    /// `root` and its sessions, memory and artifacts under `session_root`.
    pub fn from_builder_with_repo_tools_and_session_root(
        builder: AgenkitBuilder,
        root: impl AsRef<Path>,
        session_root: impl AsRef<Path>,
    ) -> Result<Self> {
        Self::build_durable_runner(
            builder,
            root.as_ref(),
            session_root.as_ref(),
            #[cfg(unix)]
            None,
        )
    }

    #[cfg(unix)]
    pub(crate) async fn with_native_mcp(
        builder: AgenkitBuilder,
        root: &Path,
        session_root: &Path,
        mut configs: Vec<McpServerConfig>,
    ) -> Result<Self> {
        let principal = local_principal();
        let credentials = bind_credentials(&mut configs, &principal)?;
        let mcp = McpRuntime::new(configs)?
            .with_root(root)
            .with_per_call_approval();
        let mcp = Arc::new(match credentials {
            Some(runtime) => mcp.with_secret_runtime(runtime),
            None => mcp,
        });
        let connections = mcp
            .servers()
            .iter()
            .map(|server| mcp.ensure_connected_as(&server.name, &principal));
        futures::future::try_join_all(connections).await?;
        let builder = register_session_mcp_tools(builder, mcp.clone())?;
        Self::build_durable_runner(builder, root, session_root, Some(mcp))
    }

    fn build_durable_runner(
        builder: AgenkitBuilder,
        root: &Path,
        session_root: &Path,
        #[cfg(unix)] mcp: Option<Arc<McpRuntime>>,
    ) -> Result<Self> {
        let project_id = Some(project_id_from_root(root));
        let config = load_project_config(root)?;
        let policy = Arc::new(PolicyEvaluator::new(
            config.policy.clone(),
            builtin_tool_specs(),
        ));
        let transcript_root = session_root.join("threads");
        let metadata_root = session_root.join("metadata");
        let memory_root = session_root.join("memory");
        let thread_store =
            SessionThreadStore::new(Arc::new(JsonlSessionStore::new(transcript_root)));
        let session_runtime = Arc::new(SessionRuntime::new(Arc::new(
            LocalJsonlSessionMetadataStore::open(metadata_root)?,
        )));
        let memory_runtime = Arc::new(MemoryRuntime::new(Arc::new(LocalJsonlMemoryStore::open(
            memory_root,
        )?)));
        // Durable artifacts live beside the session data; linked artifacts
        // resolve against the project workspace.
        let artifact_runtime = Arc::new(ArtifactRuntime::new(Arc::new(
            LocalArtifactStore::open(session_root.join("artifacts"))?.with_workspace_root(root),
        )));
        let secret_runtime = Arc::new(SecretRuntime::empty());
        let skill_runtime = Arc::new(SkillRuntime::from_config(root, &config.skills));
        let registration = register_project_tools_with_skills(
            builder.thread_store(thread_store),
            root,
            &config,
            session_runtime.clone(),
            memory_runtime.clone(),
            secret_runtime.clone(),
            artifact_runtime.clone(),
            skill_runtime.clone(),
        )?;
        Ok(Self {
            agenkit: registration
                .builder
                .model_silence(model_silence(&config))
                .build()?,
            session_runtime,
            memory_runtime,
            artifact_runtime,
            secret_runtime,
            skill_runtime,
            #[cfg(unix)]
            processes: Some(registration.processes),
            project_id,
            transcript_store: SessionStoreKind::LocalJsonl,
            turn_lock_root: Some(session_root.join("turn-locks")),
            policy,
            title_model: config.titles.model.clone(),
            goal_model: config.goals.model.clone(),
            plan_defaults: config.plan.clone(),
            turn_goal: None,
            approver: None,
            tool_hooks: None,
            settings: None,
            #[cfg(unix)]
            mcp,
        })
    }

    #[cfg(unix)]
    pub(crate) fn mcp_tool_ids(&self) -> Vec<String> {
        self.mcp.as_ref().map_or_else(Vec::new, |mcp| {
            let mut ids: Vec<_> = mcp.tool_index().into_iter().map(|entry| entry.id).collect();
            ids.sort_unstable();
            ids
        })
    }

    pub(crate) async fn close_tools(&self) {
        #[cfg(unix)]
        if let Some(mcp) = &self.mcp {
            mcp.shutdown_all().await;
        }
    }

    /// The skill runtime registered with this runner's tools (RFC-121). Hosts
    /// render the system-prompt skill index from it so prompt and enforcement
    /// share one view.
    pub fn skill_runtime(&self) -> Arc<SkillRuntime> {
        self.skill_runtime.clone()
    }

    /// Compose the full system prompt for a run: the caller's base prompt
    /// plus the skills index. The index is appended only when the resolved
    /// tool set actually carries `skill.use` — the prompt must never
    /// instruct the model to call a tool the provider was not given.
    pub fn compose_system_prompt(&self, base: &str, tool_ids: &[String]) -> String {
        let mut system = base.to_string();
        if tool_ids
            .iter()
            .any(|id| id == crate::tools::SKILL_USE_TOOL_ID)
            && let Some(part) = self.skill_runtime.system_prompt_part()
        {
            system.push_str("\n\n");
            system.push_str(&part);
        }
        system
    }

    /// Install the host approver for `Ask` policy decisions. One approver is
    /// shared across every gate: the central dispatch gate (`self.approver`),
    /// the artifact runtime (project-scoped writes), and the secret runtime
    /// (Ask-mode grant requests) — so an interactive run can approve any of
    /// them, and none silently fails closed for lack of wiring.
    pub fn with_approver(mut self, approver: Arc<dyn ToolApprover>) -> Self {
        self.artifact_runtime.set_approver(approver.clone());
        self.secret_runtime.set_approver(approver.clone());
        self.approver = Some(approver);
        self
    }

    /// Let `hooks` hear each tool call of this runner's turns before it runs,
    /// once approved, and each batch of calls once it ended.
    pub fn with_tool_hooks(mut self, hooks: Arc<dyn ToolHooks>) -> Self {
        self.tool_hooks = Some(hooks);
        self
    }

    /// Run one prompt to the end and return its report: the persisted
    /// events, collected. A host that shows the turn as it happens, or talks
    /// to it while it runs, uses [`start_prompt`](Self::start_prompt).
    pub async fn run_prompt(&self, options: AgentRunOptions) -> Result<AgentRunReport> {
        self.run(options, None, None).await
    }

    pub(crate) async fn run_prompt_content(
        &self,
        options: AgentRunOptions,
        content: Content,
    ) -> Result<AgentRunReport> {
        self.run(options, Some(content), None).await
    }

    /// Start one prompt and hand back the run while it goes: every
    /// [`AgentEvent`] as it happens (text deltas included, which the report
    /// leaves out), [`steer`](RunHandle::steer) and
    /// [`abort`](RunHandle::abort) for the running turn, and
    /// [`finish`](LiveRun::finish) for the same report
    /// [`run_prompt`](Self::run_prompt) returns. The turn runs on a spawned
    /// task, so this needs a Tokio runtime. Dropping the run before it
    /// finishes requests cancellation of its turn.
    pub fn start_prompt(&self, options: AgentRunOptions) -> LiveRun {
        self.start_turn(options, None)
    }

    pub(crate) fn start_prompt_content(
        &self,
        options: AgentRunOptions,
        content: Content,
    ) -> LiveRun {
        self.start_turn(options, Some(content))
    }

    fn start_turn(&self, options: AgentRunOptions, content: Option<Content>) -> LiveRun {
        let (tx, events) = tokio::sync::mpsc::unbounded_channel();
        let (configuration_tx, configuration) = self
            .settings
            .as_ref()
            .map(|_| tokio::sync::oneshot::channel())
            .unzip();
        let handle = RunHandle::default();
        let runner = self.clone();
        let live = Live {
            tx,
            configuration_tx,
            handle: handle.clone(),
        };
        let task = tokio::spawn(async move { runner.run(options, content, Some(live)).await });
        LiveRun {
            events,
            configuration,
            handle,
            task: Some(task),
        }
    }

    pub(crate) fn session_workspace(&self) -> Option<&std::path::Path> {
        self.settings
            .as_ref()
            .map(|settings| settings.workspace.as_path())
    }

    /// The models a session of this runner can use. Empty without session
    /// settings.
    pub(crate) fn session_models(&self) -> &[String] {
        self.settings
            .as_ref()
            .map_or(&[], |settings| settings.models.as_slice())
    }

    /// The person's list of machines, when the host set one.
    pub(crate) fn machines_file(&self) -> Option<&Path> {
        self.settings
            .as_ref()
            .and_then(|settings| settings.machines.as_deref())
    }

    pub(crate) fn model_registry(&self) -> &Arc<agk::server::ModelRegistry> {
        self.agenkit.model_registry()
    }

    pub(crate) fn with_session_settings(mut self, mut settings: SessionSettings) -> Self {
        settings.registry = self.model_registry().clone();
        self.settings = Some(settings);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_recipe_trust(mut self, trust: RecipeTrust) -> Self {
        if let Some(settings) = &mut self.settings {
            settings.recipe_trust = Some(trust);
        }
        self
    }

    pub(crate) fn with_configuration_overrides(mut self, overrides: ConfigChange) -> Self {
        if let Some(settings) = &mut self.settings {
            settings.overrides = overrides;
        }
        self
    }

    fn current_policy(&self) -> Result<Arc<PolicyEvaluator>> {
        match &self.settings {
            Some(settings) => {
                let specs = builtin_tool_specs();
                #[cfg(unix)]
                let specs = specs
                    .into_iter()
                    .chain(self.mcp_tool_ids().into_iter().map(|id| {
                        // The remote admission gate handles approved definitions and per-call Ask.
                        agenkitty_core::ToolSpec::built_in(id, "Imported MCP tool")
                            .side_effecting()
                            .with_mode(ToolMode::Allow)
                    }));
                Ok(Arc::new(PolicyEvaluator::new(
                    load_project_config(&settings.workspace)?.policy,
                    specs,
                )))
            }
            None => Ok(self.policy.clone()),
        }
    }

    pub(crate) fn attachment_root(&self) -> Result<&Path> {
        let settings = self
            .settings
            .as_ref()
            .context("workspace is required for file attachments")?;
        let policy = self.current_policy()?;
        anyhow::ensure!(
            policy
                .spec(crate::tools::FS_READ_TOOL_ID)
                .is_some_and(|spec| policy.effective_mode(spec) == ToolMode::Allow),
            "workspace policy does not allow file attachments"
        );
        Ok(&settings.workspace)
    }

    /// Run one prompt. A goal the session hands to a plan during it
    /// (`goal.plan`) is drafted in the same prompt, in planning, from what
    /// the turn found (RFC-123 flow 2).
    async fn run(
        &self,
        options: AgentRunOptions,
        content: Option<Content>,
        mut live: Option<Live>,
    ) -> Result<AgentRunReport> {
        let planning_before = match options.thread_id.as_deref() {
            Some(id) => self.session_planning(id).await.unwrap_or(false),
            None => false,
        };
        let report = self.run_turn(options.clone(), content, &mut live).await?;
        if planning_before || self.settings.is_none() {
            return Ok(report);
        }
        let thread_id = report.thread_id.clone();
        let Ok((_, Some(config))) = self.owned_session_configuration(&thread_id).await else {
            return Ok(report);
        };
        let (Some(goal), Some(hand_off), true) = (
            config.goal.as_deref(),
            config.goal_hand_off.as_ref(),
            config.planning,
        ) else {
            return Ok(report);
        };
        let drafting = AgentRunOptions {
            thread_id: Some(thread_id),
            prompt: crate::plan::drafting_prompt(goal, &hand_off.reason),
            ..options
        };
        let mut drafted = self.run_turn(drafting, None, &mut live).await?;
        let mut events = report.events;
        events.append(&mut drafted.events);
        drafted.events = events;
        Ok(drafted)
    }

    async fn run_turn(
        &self,
        mut options: AgentRunOptions,
        content: Option<Content>,
        live: &mut Option<Live>,
    ) -> Result<AgentRunReport> {
        let (_turn_lock, saved) = match options.thread_id.as_deref() {
            Some(id) => {
                let lock = self.lock_turn(id)?;
                let (identity, saved) = self.owned_session_configuration(id).await?;
                let saved = saved.or_else(|| {
                    self.settings
                        .as_ref()
                        .map(|settings| settings.legacy_configuration(&identity))
                });
                (lock, saved)
            }
            None => (None, None),
        };
        #[cfg(unix)]
        let _mcp_approvals = self.mcp.as_deref().map(|mcp| {
            mcp.set_turn_approver(self.approver.clone());
            McpApprovalScope(mcp)
        });
        let policy = self.current_policy()?;
        let configuration = if let Some(settings) = &self.settings {
            let config = settings.resolve(&options, saved, &settings.overrides, &policy)?;
            options.model.clone_from(&config.model);
            match (
                config.planning,
                options.thread_id.as_deref(),
                self.session_workspace(),
            ) {
                // Planning reads, and writes only the draft (RFC-123). The
                // session's saved tools stay as they are for after it.
                (true, Some(id), Some(workspace)) => {
                    options.tool_ids = crate::plan::planning_tools(&config.tool_ids, &policy);
                    options.system = crate::plan::planning_system(
                        self,
                        workspace,
                        id,
                        &settings.models,
                        settings.machines.as_deref(),
                        &options.system,
                    );
                }
                // While the session holds a goal of its own, it can hand
                // the goal to a plan.
                (false, Some(_), Some(_))
                    if config.goal.is_some()
                        && config.goal_owner.is_none()
                        && self.turn_goal.is_none() =>
                {
                    options.tool_ids = crate::plan::goal_tools(&config.tool_ids, &policy);
                }
                _ => options.tool_ids.clone_from(&config.tool_ids),
            }
            options.system = self.compose_system_prompt(&options.system, &options.tool_ids);
            Some(config)
        } else {
            None
        };
        if content.as_ref().is_some_and(has_images)
            && model_accepts_images(self.model_registry(), &options.model) == Some(false)
        {
            return Err(UnsupportedImageModel.into());
        }
        let model = ModelRef::new(options.model.clone());
        let thought_summaries = self.settings.as_ref().is_some_and(|settings| {
            settings.thought_summaries
                && self
                    .model_registry()
                    .lookup(&model)
                    .is_some_and(|entry| entry.reasoning == Some(true))
        });
        let mut config = AgentConfig::new()
            .model(model)
            .system(options.system.clone())
            .tools(options.tool_ids.clone())
            // A cell may call every tool of the session; each call still
            // passes the policy gate and approvals below.
            .code_mode_tools(options.tool_ids.clone())
            .thinking(
                configuration
                    .as_ref()
                    .map(|config| config.effort)
                    .unwrap_or_default(),
            );
        config = if options.max_steps_per_turn == 0 {
            config.without_step_limit()
        } else {
            config.max_steps_per_turn(options.max_steps_per_turn)
        };
        if thought_summaries {
            config = config.provider_option(
                "extra_body",
                serde_json::json!({"google": {"thinking_config": {"include_thoughts": true}}}),
            );
        }
        let current_session: Arc<Mutex<Option<CurrentSessionContext>>> = Arc::new(Mutex::new(None));
        let current_memory: Arc<Mutex<Option<CurrentMemoryContext>>> = Arc::new(Mutex::new(None));
        let current_artifact: Arc<Mutex<Option<CurrentArtifactContext>>> =
            Arc::new(Mutex::new(None));
        let current_skill: Arc<Mutex<Option<CurrentSkillContext>>> = Arc::new(Mutex::new(None));
        let session_runtime_for_hook = self.session_runtime.clone();
        let memory_runtime_for_hook = self.memory_runtime.clone();
        let artifact_runtime_for_hook = self.artifact_runtime.clone();
        let skill_runtime_for_hook = self.skill_runtime.clone();
        let current_session_for_hook = current_session.clone();
        let current_memory_for_hook = current_memory.clone();
        let current_artifact_for_hook = current_artifact.clone();
        let current_skill_for_hook = current_skill.clone();
        let capture_file_changes = self.settings.is_some()
            && policy
                .spec(crate::tools::FS_READ_TOOL_ID)
                .is_some_and(|spec| policy.effective_mode(spec) == ToolMode::Allow);
        let policy_for_hook = policy;
        let approver_for_hook = self.approver.clone();
        let tool_hooks_for_hook = self.tool_hooks.clone();
        let tool_profile = configuration.as_ref().map(|config| config.tool_profile);
        let workspace = self
            .settings
            .as_ref()
            .map(|settings| settings.workspace.clone());
        let recipe_trust = self
            .settings
            .as_ref()
            .and_then(|settings| settings.recipe_trust.clone());
        let builder = AgentSession::builder(&self.agenkit)
            .agent_id(options.agent_id.clone())
            .principal(local_principal())
            .config(config)
            .capture_tool_file_changes(capture_file_changes)
            .before_tool_call(move |call: &ToolCall| {
                let policy = policy_for_hook.clone();
                let approver = approver_for_hook.clone();
                let tool_hooks = tool_hooks_for_hook.clone();
                let workspace = workspace.clone();
                let recipe_trust = recipe_trust.clone();
                let session_runtime = session_runtime_for_hook.clone();
                let memory_runtime = memory_runtime_for_hook.clone();
                let artifact_runtime = artifact_runtime_for_hook.clone();
                let skill_runtime = skill_runtime_for_hook.clone();
                let current_session = current_session_for_hook.clone();
                let current_memory = current_memory_for_hook.clone();
                let current_artifact = current_artifact_for_hook.clone();
                let current_skill = current_skill_for_hook.clone();
                Box::pin(async move {
                    let tool = call.tool_id.as_str();
                    // The central policy gate (F1) runs first: a denied call
                    // never reaches context injection or a runtime. `Ask`
                    // resolves through the host approver (M1d) and fails
                    // closed without one. Auto may attach a tighter process
                    // sandbox to a recognized read-only command.
                    let recipes_after = workspace
                        .as_deref()
                        .and_then(|root| crate::recipes::recipes_after(root, call));
                    let trust = recipe_trust.as_ref();
                    let gated = match (tool, workspace.as_deref()) {
                        (agenkitty_core::recipes::TEST_TOOL, Some(root)) => Some((
                            root,
                            crate::recipes::gate(&policy, tool_profile, root, trust, call),
                        )),
                        (agenkitty_core::ship::SHIP_TOOL, Some(root)) => Some((
                            root,
                            crate::shipping::gate(&policy, tool_profile, root, trust, call).await,
                        )),
                        _ => None,
                    };
                    if let Some((workspace, gate)) = gated {
                        let args = match gate {
                            Gate::Block(reason) => return ToolDecision::Block { reason },
                            Gate::Run(args) => args,
                            Gate::Ask {
                                reason,
                                detail,
                                args,
                                text,
                            } => {
                                if let Err(reason) =
                                    ask(approver.as_ref(), call, reason, detail).await
                                {
                                    return ToolDecision::Block { reason };
                                }
                                if let Some(text) = text {
                                    trust_recipes(trust, workspace, &text);
                                }
                                args
                            }
                        };
                        if let Some(hooks) = tool_hooks
                            && let ToolDecision::Block { reason } = hooks.before_tool(call).await
                        {
                            return ToolDecision::Block { reason };
                        }
                        return ToolDecision::ReplaceArgs { args };
                    }
                    let mut decision =
                        session_tool_decision(&policy, tool_profile, workspace.as_deref(), call);
                    // The recipes say what runs unasked, so whoever may edit
                    // files freely still asks before changing them (RFC-130).
                    if recipes_after.is_some() && decision == PolicyDecision::Allow {
                        decision = PolicyDecision::Ask {
                            reason: "recipe changes always ask".to_owned(),
                        };
                    }
                    match decision {
                        PolicyDecision::Deny { reason } => return ToolDecision::Block { reason },
                        PolicyDecision::Rewrite { args } => {
                            return ToolDecision::ReplaceArgs { args };
                        }
                        PolicyDecision::Ask { reason } => {
                            let reason = if recipes_after.is_some() {
                                "recipe changes always ask".to_owned()
                            } else {
                                reason
                            };
                            if let Err(reason) =
                                ask(approver.as_ref(), call, reason, call.args.clone()).await
                            {
                                return ToolDecision::Block { reason };
                            }
                            if let (Some(Some(text)), Some(root)) =
                                (&recipes_after, workspace.as_deref())
                            {
                                trust_recipes(recipe_trust.as_ref(), root, text);
                            }
                        }
                        PolicyDecision::Allow => {}
                    }
                    // The host hears the call once it is approved.
                    if let Some(hooks) = tool_hooks
                        && let ToolDecision::Block { reason } = hooks.before_tool(call).await
                    {
                        return ToolDecision::Block { reason };
                    }
                    let args = &call.args;
                    // Session and memory tools each need their own
                    // runtime-injected context_token; everything else proceeds
                    // with the approved arguments.
                    if known_session_tool_ids().contains(&tool) {
                        let context = current_session.lock().ok().and_then(|guard| guard.clone());
                        let Some(context) = context else {
                            return ToolDecision::Block {
                                reason: "session context is not available".to_string(),
                            };
                        };
                        return match session_runtime.inject_context_args(args, context) {
                            Ok(args) => ToolDecision::ReplaceArgs { args },
                            Err(reason) => ToolDecision::Block { reason },
                        };
                    }
                    if known_memory_tool_ids().contains(&tool) {
                        let context = current_memory.lock().ok().and_then(|guard| guard.clone());
                        let Some(context) = context else {
                            return ToolDecision::Block {
                                reason: "memory context is not available".to_string(),
                            };
                        };
                        return match memory_runtime.inject_context_args(args, context) {
                            Ok(args) => ToolDecision::ReplaceArgs { args },
                            Err(reason) => ToolDecision::Block { reason },
                        };
                    }
                    if known_skill_tool_ids().contains(&tool) {
                        let context = current_skill.lock().ok().and_then(|guard| guard.clone());
                        let Some(context) = context else {
                            return ToolDecision::Block {
                                reason: "skill context is not available".to_string(),
                            };
                        };
                        return match skill_runtime.inject_context_args(args, context) {
                            Ok(args) => ToolDecision::ReplaceArgs { args },
                            Err(reason) => ToolDecision::Block { reason },
                        };
                    }
                    // net.download stores into the artifact runtime, so it takes
                    // the same caller-derived artifact context_token as the
                    // artifact.* tools (a host must also register it — it is
                    // opt-in and not in the default set).
                    if known_artifact_tool_ids().contains(&tool)
                        || tool == crate::tools::NET_DOWNLOAD_TOOL_ID
                    {
                        let context = current_artifact.lock().ok().and_then(|guard| guard.clone());
                        let Some(context) = context else {
                            return ToolDecision::Block {
                                reason: "artifact context is not available".to_string(),
                            };
                        };
                        return match artifact_runtime.inject_context_args(args, context) {
                            Ok(args) => ToolDecision::ReplaceArgs { args },
                            Err(reason) => ToolDecision::Block { reason },
                        };
                    }
                    ToolDecision::Proceed
                })
            });
        let builder = match self.tool_hooks.clone() {
            Some(hooks) => builder.after_tool_batch(move |ended| {
                let hooks = hooks.clone();
                Box::pin(async move { hooks.tools_ended(ended).await })
            }),
            None => builder,
        };
        let builder = if self.settings.is_some() {
            builder.tool_invocation_ids(|| format!("agk-{:032x}", rand::random::<u128>()))
        } else {
            builder
        };
        // The goal this turn works toward: the runner's own, such as a plan
        // task's, or the one the session set with `/goal`.
        // A goal a plan carries is checked against the plan's branch: the
        // session's own turns are free of it, as are planning turns.
        let session_goal = configuration
            .as_ref()
            .filter(|config| config.goal_owner.is_none() && !config.planning)
            .and_then(|config| config.goal.clone())
            .filter(|_| self.turn_goal.is_none());
        let goal = self.turn_goal.clone().or_else(|| session_goal.clone());
        let builder = match goal {
            Some(goal) => {
                let kit = self.agenkit.clone();
                let model =
                    agenkitty_run::goal::checker_model(self.goal_model.as_deref(), &options.model);
                // A goal handed to a plan in this turn isn't the turn's to
                // meet any more: the plan is drafted next.
                let handed = session_goal
                    .as_ref()
                    .and(options.thread_id.clone())
                    .map(|id| (self.clone(), id));
                builder.goal_check(move |messages| {
                    let kit = kit.clone();
                    let model = model.clone();
                    let goal = goal.clone();
                    let handed = handed.clone();
                    Box::pin(async move {
                        if let Some((runner, id)) = handed
                            && runner.session_planning(&id).await.unwrap_or(false)
                        {
                            return Ok(agk::server::GoalCheck {
                                verdict: GoalVerdict::Unchecked,
                                reason: "The goal needs a plan".to_owned(),
                                follow_up: String::new(),
                                usage: None,
                            });
                        }
                        agenkitty_run::goal::check(&kit, &model, &goal, "", messages).await
                    })
                })
            }
            None => builder,
        };
        let mut goal_met = false;
        let session = match options.thread_id.as_deref() {
            Some(id) => builder.open_existing(AgentThreadId::new(id)).await?,
            None => builder.open(None).await?,
        };
        let thread_id = session.id().as_str().to_owned();
        let _new_turn_lock = if options.thread_id.is_none() {
            self.lock_turn(&thread_id)?
        } else {
            None
        };
        let config_options = self
            .settings
            .as_ref()
            .zip(configuration.as_ref())
            .map(|(settings, configuration)| settings.config_options(configuration));
        let prompt = content
            .as_ref()
            .map_or_else(|| options.prompt.clone(), Content::as_text);
        let earlier = session.history().await.map_or(0, |history| {
            history
                .iter()
                .filter(|message| message.role == agk_core::Role::User)
                .count()
        });
        let identity = self
            .persist_identity(
                &thread_id,
                &options,
                configuration,
                Some(AskedPrompt {
                    text: &prompt,
                    earlier: u32::try_from(earlier).unwrap_or(u32::MAX),
                }),
                None,
            )
            .await?;
        if let Some(config_options) = config_options
            && let Some(sender) = live.as_mut().and_then(|live| live.configuration_tx.take())
        {
            let _ = sender.send(config_options);
        }
        let report_identity = identity.clone();
        if let Ok(mut current) = current_session.lock() {
            *current = Some(CurrentSessionContext { identity });
        }
        if let Ok(mut current) = current_memory.lock() {
            *current = Some(CurrentMemoryContext {
                project_id: report_identity.project_id.clone().unwrap_or_default(),
                agent_id: report_identity.agent_id.clone(),
                thread_id: Some(thread_id.clone()),
            });
        }
        if let Ok(mut current) = current_artifact.lock() {
            *current = Some(CurrentArtifactContext {
                project_id: report_identity.project_id.clone().unwrap_or_default(),
                thread_id: Some(thread_id.clone()),
            });
        }
        if let Ok(mut current) = current_skill.lock() {
            *current = Some(CurrentSkillContext {
                agent_id: report_identity.agent_id.clone(),
                thread_id: Some(thread_id.clone()),
                visible: None,
            });
        }

        let started = FrameworkEvent::started(format!("started session {thread_id}"));
        let mut start_record = session_event_from_framework(&started, current_time_ms());
        let mut usage_checkpoint = None;
        if self.settings.is_some() {
            start_record.payload =
                Some(serde_json::json!({"history_offset":session.history().await?.len()}));
            match session.usage_checkpoint().await {
                Ok(count) => usage_checkpoint = Some(count),
                Err(error) => {
                    tracing::warn!(target: "agk.log", error_kind = error.kind(), "session usage checkpoint unavailable");
                }
            }
        }
        self.session_runtime
            .store()
            .append_event(&thread_id, start_record)
            .await?;
        let mut events = vec![started];
        // Steers asked for before the turn opened are queued before
        // `prompt`, which picks them up; an abort is applied again after it,
        // since `prompt` clears the abort flag for the new turn.
        if let Some(live) = &live {
            live.handle.open(&session);
        }
        let mut stream = match content {
            Some(content) => session.prompt_content(content),
            None => session.prompt(options.prompt),
        };
        if let Some(live) = &live {
            live.handle.started();
        }
        // While a turn runs, the context gauge follows each step: a snapshot
        // goes to the client after compaction and, at most every
        // `LIVE_USAGE_INTERVAL`, after a reply or a finished tool call. These
        // are not stored; the snapshot at the end of the turn is.
        let mut live_usage_at: Option<std::time::Instant> = None;
        while let Some(event) = stream.next().await {
            let live_usage = self.settings.is_some()
                && live.is_some()
                && match &event {
                    AgentEvent::Compacted { .. } => true,
                    AgentEvent::AssistantText { .. }
                    | AgentEvent::ToolCompleted { .. }
                    | AgentEvent::ToolFailed { .. }
                    | AgentEvent::ToolBlocked { .. } => {
                        live_usage_at.is_none_or(|sent| sent.elapsed() >= LIVE_USAGE_INTERVAL)
                    }
                    _ => false,
                };
            #[cfg(unix)]
            if matches!(
                event,
                AgentEvent::Stopped {
                    reason: StopReason::Aborted
                }
            ) {
                if let Some(processes) = &self.processes {
                    processes.reap_thread(session.id()).await;
                }
                self.close_tools().await;
            }
            if self.settings.is_some()
                && matches!(
                    event,
                    AgentEvent::Stopped { .. } | AgentEvent::Failed { .. }
                )
            {
                match session.usage_snapshot_since(usage_checkpoint).await {
                    Ok(usage) => {
                        self.publish_event(
                            &thread_id,
                            AgentEvent::SessionUsage { usage },
                            live.as_ref(),
                            &mut events,
                        )
                        .await?
                    }
                    Err(error) => {
                        tracing::warn!(target: "agk.log", error_kind = error.kind(), "session usage snapshot unavailable")
                    }
                }
            }
            goal_met |= matches!(
                event,
                AgentEvent::GoalChecked {
                    verdict: GoalVerdict::Met,
                    ..
                }
            );
            self.publish_event(&thread_id, event, live.as_ref(), &mut events)
                .await?;
            if live_usage
                && let Some(live) = &live
                && let Ok(usage) = session.usage_snapshot().await
            {
                live_usage_at = Some(std::time::Instant::now());
                let _ = live.tx.send(AgentEvent::SessionUsage { usage });
            }
        }
        if let Some(live) = &live {
            live.handle.detach();
        }
        // A goal the session set is done with once it holds.
        if goal_met && let Some(goal) = &session_goal {
            self.clear_session_goal(&thread_id, goal).await?;
        }
        if let Ok(mut current) = current_session.lock() {
            *current = None;
        }
        if let Ok(mut current) = current_memory.lock() {
            *current = None;
        }
        if let Ok(mut current) = current_artifact.lock() {
            *current = None;
        }
        if let Ok(mut current) = current_skill.lock() {
            *current = None;
        }

        // Run-end cleanup seam: link this run's session-scoped artifacts into
        // the session metadata so a session's outputs are discoverable via
        // `SessionExport.artifact_links`. Process-handle reaping (a session-
        // aware process sandbox) will also hang here — see [`finalize_run`].
        // The run has already completed and its events are persisted, so a
        // best-effort cleanup failure (transient IO, disk full) must NOT
        // discard the report: log and return it anyway.
        if let Err(err) = self.finalize_run(&thread_id).await {
            tracing::warn!(
                target: "agk.log",
                thread_id = %thread_id,
                error = %err,
                "run-end artifact linking failed; report is still returned"
            );
        }

        Ok(AgentRunReport {
            thread_id,
            session: report_identity,
            events,
        })
    }

    async fn publish_event(
        &self,
        thread_id: &str,
        event: AgentEvent,
        live: Option<&Live>,
        events: &mut Vec<FrameworkEvent>,
    ) -> Result<()> {
        if let Some(mapped) = map_agent_event(event.clone()) {
            self.session_runtime
                .store()
                .append_event(
                    thread_id,
                    session_event_from_framework(&mapped, current_time_ms()),
                )
                .await?;
            events.push(mapped);
        }
        if let Some(live) = live {
            let _ = live.tx.send(event);
        }
        Ok(())
    }

    pub(crate) async fn create_session(&self, options: &AgentRunOptions) -> Result<String> {
        self.create_session_under(options, None).await
    }

    /// Create a thread that belongs to the session `parent`, such as a plan
    /// draft's: it is part of that session rather than one of its own.
    pub(crate) async fn create_session_under(
        &self,
        options: &AgentRunOptions,
        parent: Option<&str>,
    ) -> Result<String> {
        let configuration = if let Some(settings) = &self.settings {
            let policy = self.current_policy()?;
            Some(settings.resolve(options, None, &settings.overrides, &policy)?)
        } else {
            None
        };
        let session = AgentSession::builder(&self.agenkit)
            .agent_id(options.agent_id.clone())
            .principal(local_principal())
            .open(None)
            .await?;
        let id = session.id().as_str().to_owned();
        self.persist_identity(&id, options, configuration, None, parent)
            .await?;
        Ok(id)
    }

    /// Add `event` to the log of the session `thread`.
    pub(crate) async fn append_session_event(
        &self,
        thread: &str,
        event: SessionEvent,
    ) -> Result<()> {
        self.session_runtime
            .store()
            .append_event(thread, event)
            .await?;
        Ok(())
    }

    pub(crate) async fn configuration_options(
        &self,
        options: &AgentRunOptions,
        change: Option<&ConfigChange>,
    ) -> Result<Option<serde_json::Value>> {
        let Some(settings) = &self.settings else {
            return Ok(None);
        };
        let config = self
            .session_configuration(options, settings, change)
            .await?;
        Ok(Some(settings.config_options(&config)))
    }

    async fn session_configuration(
        &self,
        options: &AgentRunOptions,
        settings: &SessionSettings,
        change: Option<&ConfigChange>,
    ) -> Result<SessionConfiguration> {
        let id = options
            .thread_id
            .as_deref()
            .context("session id is required")?;
        let _turn_lock = self.lock_turn(id)?;
        let (mut identity, saved) = self.owned_session_configuration(id).await?;
        let saved = saved.unwrap_or_else(|| settings.legacy_configuration(&identity));
        let store = self.session_runtime.store();
        let policy = self.current_policy()?;
        let config = settings.resolve(
            options,
            Some(saved),
            change.unwrap_or(&ConfigChange::default()),
            &policy,
        )?;
        if change.is_some() {
            identity.model.clone_from(&config.model);
            identity.tool_ids.clone_from(&config.tool_ids);
            identity.last_active_at_ms = current_time_ms();
            store
                .upsert_configured_identity(identity, config.clone())
                .await?;
        }
        Ok(config)
    }

    /// The tool profile the session of `options` works under.
    pub(crate) async fn session_tool_profile(
        &self,
        options: &AgentRunOptions,
    ) -> Result<ToolProfile> {
        let settings = self
            .settings
            .as_ref()
            .context("The session has no settings")?;
        Ok(self
            .session_configuration(options, settings, None)
            .await?
            .tool_profile)
    }

    pub(crate) async fn session_catalog(
        &self,
        options: &AgentRunOptions,
        kind: &str,
    ) -> Result<Vec<serde_json::Value>> {
        let Some(settings) = &self.settings else {
            return Ok(Vec::new());
        };
        let config = self.session_configuration(options, settings, None).await?;
        let enabled = |id: &str| config.tool_ids.iter().any(|tool| tool == id);
        let entry = |id: &str, description: &str| {
            serde_json::json!({
                "id": redact_text(id),
                "description": redact_text(description)
            })
        };
        const LIMIT: usize = 256;
        match kind {
            "skills" if enabled(crate::tools::SKILL_USE_TOOL_ID) => Ok(self
                .skill_runtime
                .catalog()
                .iter()
                .filter(|skill| skill.ext.user_invocable && !skill.ext.disable_model_invocation)
                .take(LIMIT)
                .map(|skill| entry(&skill.meta.name, skill.index_entry()))
                .collect()),
            #[cfg(unix)]
            "mcp" => Ok(self
                .mcp
                .iter()
                .flat_map(|mcp| mcp.tool_index())
                .filter(|tool| enabled(&tool.id))
                .take(LIMIT)
                .map(|tool| {
                    let mut value =
                        entry(&tool.id, tool.description.as_deref().unwrap_or_default());
                    value["server"] = redact_text(&tool.server).into();
                    value["name"] = redact_text(&tool.name).into();
                    value
                })
                .collect()),
            _ => Ok(Vec::new()),
        }
    }

    pub(crate) async fn session_replay(
        &self,
        id: &str,
    ) -> Result<(Vec<Message>, Vec<SessionEvent>)> {
        let _turn_lock = self.lock_turn(id)?;
        self.owned_session_identity(id).await?;
        self.replay_of(id).await
    }

    /// The thread of an agent working for one of this workspace's
    /// sessions, such as a plan's worker, read while it may still work: it
    /// takes no turn lock, and the thread's parent must be a session here.
    pub(crate) async fn agent_replay(&self, id: &str) -> Result<(Vec<Message>, Vec<SessionEvent>)> {
        let (identity, _) = self
            .session_runtime
            .store()
            .configured_identity(id)
            .await?
            .filter(|(identity, _)| {
                identity.deleted_at_ms.is_none()
                    && identity.principal_key.as_deref() == Some(LOCAL_PRINCIPAL)
            })
            .context("That agent's thread isn't here")?;
        let parent = identity
            .parent_thread_id
            .context("That thread isn't an agent's")?;
        self.owned_session_identity(&parent).await?;
        self.replay_of(id).await
    }

    async fn replay_of(&self, id: &str) -> Result<(Vec<Message>, Vec<SessionEvent>)> {
        let session = self.open_existing_session(id).await?;
        let history = session.history().await?;
        let events = self
            .session_runtime
            .store()
            .list_events(
                id,
                SessionEventFilter {
                    limit: usize::MAX,
                    kinds: vec![
                        SessionEventKind::Started,
                        SessionEventKind::AssistantText,
                        SessionEventKind::Steered,
                        SessionEventKind::GoalChecked,
                        SessionEventKind::ToolStarted,
                        SessionEventKind::ToolCompleted,
                        SessionEventKind::ToolFileChanges,
                        SessionEventKind::ToolFailed,
                        SessionEventKind::ToolBlocked,
                        SessionEventKind::SessionUsage,
                        SessionEventKind::Stopped,
                        SessionEventKind::Failed,
                        // Plan drafts the session asked for.
                        SessionEventKind::SubagentStarted,
                        SessionEventKind::SubagentFinished,
                    ],
                    ..SessionEventFilter::default()
                },
            )
            .await?;
        Ok((history, events))
    }

    pub(crate) async fn resume_session(&self, id: &str) -> Result<()> {
        let _turn_lock = self.lock_turn(id)?;
        self.owned_session_identity(id).await?;
        self.open_existing_session(id).await?;
        Ok(())
    }

    pub(crate) async fn owned_session_identity(&self, id: &str) -> Result<SessionIdentity> {
        Ok(self.owned_session_configuration(id).await?.0)
    }

    async fn owned_session_configuration(
        &self,
        id: &str,
    ) -> Result<(SessionIdentity, Option<SessionConfiguration>)> {
        SessionHost::new(self.session_runtime.store().clone())
            .open_local_configured(id, self.project_id.as_deref())
            .await?
            .context("session not found in this workspace")
    }

    async fn open_existing_session(&self, id: &str) -> Result<AgentSession> {
        let session = AgentSession::builder(&self.agenkit)
            .principal(local_principal())
            .open_existing(AgentThreadId::new(id))
            .await?;
        Ok(session)
    }

    async fn persist_identity(
        &self,
        thread_id: &str,
        options: &AgentRunOptions,
        configuration: Option<SessionConfiguration>,
        prompt: Option<AskedPrompt<'_>>,
        parent: Option<&str>,
    ) -> Result<SessionIdentity> {
        let now = current_time_ms();
        let existing_identity = self.session_runtime.store().identity(thread_id).await?;
        let asked =
            prompt.map(|prompt| (super::session_title::preview(prompt.text), prompt.earlier));
        let (latest_prompt, prompt_count) = {
            let existing = existing_identity.as_ref();
            let latest = existing.and_then(|identity| identity.latest_prompt.clone());
            let count = existing.map_or(0, |identity| identity.prompt_count);
            match &asked {
                // Sessions saved before the count was kept start from the
                // prompts already in the thread.
                Some((preview, earlier)) => (
                    preview.clone().or(latest),
                    count.max(*earlier).saturating_add(1),
                ),
                None => (latest, count),
            }
        };
        let preview = asked.and_then(|(preview, _)| preview);
        let created_at_ms = existing_identity
            .as_ref()
            .map_or(now, |identity| identity.created_at_ms);
        // Prefer a resumed identity's project id; otherwise seed it from the
        // runner's project so project/agent memory has a namespace on a fresh run.
        let project_id = existing_identity
            .as_ref()
            .and_then(|identity| identity.project_id.clone())
            .or_else(|| self.project_id.clone());
        let identity = SessionIdentity {
            parent_thread_id: existing_identity
                .as_ref()
                .and_then(|identity| identity.parent_thread_id.clone())
                .or_else(|| parent.map(str::to_owned)),
            thread_id: thread_id.to_owned(),
            deleted_at_ms: existing_identity
                .as_ref()
                .and_then(|identity| identity.deleted_at_ms),
            title: existing_identity
                .as_ref()
                .and_then(|identity| identity.title.clone()),
            preview: existing_identity
                .and_then(|identity| identity.preview)
                .or(preview),
            latest_prompt,
            prompt_count,
            agent_id: options.agent_id.clone(),
            model: configuration
                .as_ref()
                .map_or_else(|| options.model.clone(), |config| config.model.clone()),
            run_id: None,
            turn_id: None,
            principal_key: Some(LOCAL_PRINCIPAL.to_owned()),
            tool_ids: configuration.as_ref().map_or_else(
                || options.tool_ids.clone(),
                |config| config.tool_ids.clone(),
            ),
            max_steps_per_turn: options.max_steps_per_turn,
            capture_policy: "full".to_string(),
            transcript_store: self.transcript_store,
            metadata_store: self.session_runtime.store().kind(),
            created_at_ms,
            last_active_at_ms: now,
            project_id,
        };
        let store = self.session_runtime.store();
        match configuration {
            Some(config) => Ok(store.upsert_configured_identity(identity, config).await?),
            None => Ok(store.upsert_identity(identity).await?),
        }
    }

    /// Clear the session's goal, if it is still `goal`: one set again while
    /// the turn ran stays.
    async fn clear_session_goal(&self, id: &str, goal: &str) -> Result<()> {
        let (identity, saved) = self.owned_session_configuration(id).await?;
        if let Some(mut config) = saved
            && config.goal.as_deref() == Some(goal)
        {
            config.goal = None;
            self.session_runtime
                .store()
                .upsert_configured_identity(identity, config)
                .await?;
        }
        Ok(())
    }

    /// Whether the session is planning (RFC-123).
    pub(crate) async fn session_planning(&self, id: &str) -> Result<bool> {
        Ok(self
            .owned_session_configuration(id)
            .await?
            .1
            .is_some_and(|config| config.planning))
    }

    /// Plans start on their own within `defaults`, as `[plan]` sets.
    #[cfg(test)]
    pub(crate) fn with_plan_defaults(
        mut self,
        defaults: agenkitty_core::config::PlanConfigSection,
    ) -> Self {
        self.plan_defaults = defaults;
        self
    }

    /// The limits a plan starts on its own within: the `[plan]` settings.
    pub(crate) fn plan_defaults(&self) -> &agenkitty_core::config::PlanConfigSection {
        &self.plan_defaults
    }

    /// The goal on its way from the session to a plan, if one is.
    pub(crate) async fn goal_hand_off(
        &self,
        id: &str,
    ) -> Result<Option<agenkitty_core::sessions::GoalHandOff>> {
        Ok(self
            .owned_session_configuration(id)
            .await?
            .1
            .and_then(|config| config.goal_hand_off))
    }

    /// The plan that carries the session's goal, if a plan does.
    pub(crate) async fn session_goal_owner(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .owned_session_configuration(id)
            .await?
            .1
            .and_then(|config| config.goal_owner))
    }

    /// Hand the session's goal to the plan `slug`, which carries `goal` from
    /// now on (RFC-123).
    pub(crate) async fn hand_goal_to_plan(&self, id: &str, goal: &str, slug: &str) -> Result<()> {
        let (identity, saved) = self.owned_session_configuration(id).await?;
        let Some(mut config) = saved else {
            return Ok(());
        };
        config.goal = Some(goal.trim().to_owned()).filter(|goal| !goal.is_empty());
        config.goal_owner = config.goal.as_ref().map(|_| slug.to_owned());
        config.goal_hand_off = None;
        self.session_runtime
            .store()
            .upsert_configured_identity(identity, config)
            .await?;
        Ok(())
    }

    /// The plan `slug` ended, or was deleted: the goal it carried leaves the
    /// session with it. Whether it carried the goal.
    pub(crate) async fn release_plan_goal(&self, id: &str, slug: &str) -> Result<bool> {
        let (identity, saved) = self.owned_session_configuration(id).await?;
        let Some(mut config) = saved.filter(|config| config.goal_owner.as_deref() == Some(slug))
        else {
            return Ok(false);
        };
        config.goal = None;
        config.goal_owner = None;
        self.session_runtime
            .store()
            .upsert_configured_identity(identity, config)
            .await?;
        Ok(true)
    }

    /// The session's goal, if it has one.
    pub(crate) async fn session_goal(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .owned_session_configuration(id)
            .await?
            .1
            .and_then(|config| config.goal))
    }

    /// Work toward `goal` on every turn of this runner, in place of the
    /// session's own goal. It isn't saved and stays when met.
    pub(crate) fn with_turn_goal(mut self, goal: Option<String>) -> Self {
        self.turn_goal = goal;
        self
    }

    pub(crate) async fn rename_session(
        &self,
        id: &str,
        title: &str,
        only_if_untitled: bool,
    ) -> Result<Option<String>> {
        let Some(title) = super::session_title::normalize(title) else {
            bail!("Enter a session title");
        };
        let _lock = self.lock_turn(id)?;
        let (mut identity, _) = self.owned_session_configuration(id).await?;
        if only_if_untitled && identity.title.is_some() {
            return Ok(None);
        }
        identity.title = Some(title.clone());
        self.session_runtime
            .store()
            .upsert_identity(identity)
            .await?;
        Ok(Some(title))
    }

    pub(crate) async fn set_session_deleted(&self, id: &str, deleted: bool) -> Result<()> {
        let _lock = self.lock_turn(id)?;
        let store = self.session_runtime.store();
        let (mut identity, _) = SessionHost::new(store.clone())
            .local_configured_record(id, self.project_id.as_deref())
            .await?
            .context("session not found in this workspace")?;
        identity.deleted_at_ms = deleted.then(current_time_ms);
        store.upsert_identity(identity).await?;
        // Threads that worked for the session, such as its plan drafts, go
        // and come back with it.
        for mut child in store.list_identities().await? {
            if child.parent_thread_id.as_deref() == Some(id) {
                child.deleted_at_ms = deleted.then(current_time_ms);
                store.upsert_identity(child).await?;
            }
        }
        Ok(())
    }

    /// Name a session from its prompts so far, unless it has a title
    /// already: a name the user gave is never replaced.
    pub(crate) async fn generate_session_title(
        &self,
        id: &str,
        prompts: &[String],
    ) -> Option<String> {
        let identity = self.owned_session_identity(id).await.ok()?;
        if identity.title.is_some() || ModelRef::new(&identity.model).provider() == Some("local") {
            return None;
        }
        // The setting names one of the session provider's models.
        let model = match (&self.title_model, ModelRef::new(&identity.model).provider()) {
            (Some(model), Some(provider)) if !model.starts_with(&format!("{provider}/")) => {
                format!("{provider}/{model}")
            }
            (Some(model), _) => model.clone(),
            (None, _) => identity.model.clone(),
        };
        let title = super::session_title::generate(&self.agenkit, &model, prompts).await?;
        self.rename_session(id, &title, true).await.ok().flatten()
    }

    pub(crate) async fn fork_session(&self, id: &str, name: Option<&str>) -> Result<String> {
        let _lock = self.lock_turn(id)?;
        let (identity, configuration) = self.owned_session_configuration(id).await?;
        let source = self.open_existing_session(id).await?;
        let store = self.session_runtime.store();
        let host = SessionHost::new(store.clone());
        let mut fork = host
            .fork_live_session(&source, &identity)
            .await?
            .context("Session storage doesn’t support forking")?;
        if let Some(name) = name {
            fork.title = super::session_title::normalize(name);
        }
        let thread = fork.thread_id.clone();
        if let Some(configuration) = configuration {
            store
                .upsert_configured_identity(fork, configuration)
                .await?;
        } else {
            store.upsert_identity(fork).await?;
        }
        Ok(thread)
    }

    pub(crate) async fn export_session_markdown(&self, id: &str, path: &str) -> Result<()> {
        use crate::tools::fs::common::{checked_target_path, is_protected_path};
        use std::io::Write;
        let _lock = self.lock_turn(id)?;
        let identity = self.owned_session_identity(id).await?;
        let settings = self.settings.as_ref().context("No workspace is open")?;
        let workspace = settings.workspace.canonicalize()?;
        let target = checked_target_path(&workspace, path, "session export")?;
        let parent = target
            .parent()
            .context("Choose a filename in the workspace")?
            .canonicalize()?;
        let canonical_target = parent.join(target.file_name().context("Choose a filename")?);
        anyhow::ensure!(
            !is_protected_path(std::path::Path::new(path))
                && canonical_target
                    .strip_prefix(&workspace)
                    .is_ok_and(|relative| !is_protected_path(relative)),
            "Choose an export location in the workspace"
        );
        let session = self.open_existing_session(id).await?;
        let history = session.history().await?;
        let mut output = tempfile::NamedTempFile::new_in(&parent)?;
        writeln!(
            output,
            "# {}\n",
            identity.display_title().unwrap_or("Snout session")
        )?;
        for message in history {
            let role = match message.role {
                agk_core::Role::User => "User",
                agk_core::Role::Assistant => "Assistant",
                _ => continue,
            };
            let text = redact_text(&message.text());
            if !text.trim().is_empty() {
                writeln!(output, "## {role}\n\n{text}\n")?;
            }
        }
        output
            .persist_noclobber(canonical_target)
            .map_err(|err| err.error)?;
        Ok(())
    }

    /// A fresh usage snapshot for a saved session, measured with the model,
    /// system prompt and tools its next turn would send.
    pub(crate) async fn session_usage(
        &self,
        id: &str,
        options: &AgentRunOptions,
    ) -> Result<agk_core::SessionUsage> {
        let (identity, saved) = self.owned_session_configuration(id).await?;
        let (model, tool_ids) = match saved {
            Some(config) => (config.model, config.tool_ids),
            None => (identity.model, identity.tool_ids),
        };
        let system = self.compose_system_prompt(&options.system, &tool_ids);
        let session = AgentSession::builder(&self.agenkit)
            .principal(local_principal())
            .config(
                AgentConfig::new()
                    .model(ModelRef::new(model))
                    .system(system)
                    .tools(tool_ids),
            )
            .open_existing(AgentThreadId::new(id))
            .await?;
        Ok(session.usage_snapshot().await?)
    }

    pub(crate) async fn compact_session(&self, id: &str) -> Result<(bool, agk_core::SessionUsage)> {
        let _lock = self.lock_turn(id)?;
        let (identity, options) = self.owned_session_configuration(id).await?;
        let model = options.map_or(identity.model, |options| options.model);
        let session = AgentSession::builder(&self.agenkit)
            .principal(local_principal())
            .config(AgentConfig::new().model(ModelRef::new(model)))
            .open_existing(AgentThreadId::new(id))
            .await?;
        let compacted = session.compact_context().await?;
        Ok((compacted, session.usage_snapshot().await?))
    }

    fn lock_turn(&self, thread_id: &str) -> Result<Option<TurnLock>> {
        let Some(root) = &self.turn_lock_root else {
            return Ok(None);
        };
        // Keep the lock file so competing processes always lock the same inode.
        // OS advisory locks release on process exit, including a crash.
        std::fs::create_dir_all(root).context("create session lock directory")?;
        let key = agk_primitives::sha256_hex(thread_id.as_bytes());
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join(key))
            .context("open session turn lock")?;
        match file.try_lock() {
            Ok(()) => Ok(Some(TurnLock(file))),
            Err(TryLockError::WouldBlock) => bail!("session already has an active turn"),
            Err(TryLockError::Error(err)) => Err(err).context("lock session turn"),
        }
    }

    /// The run-end cleanup seam. Today it links the run's session-scoped
    /// artifacts into the session metadata store (deduped against existing
    /// links, so a resumed session doesn't double-link). It deliberately does
    /// preserves the durable session so that it can be resumed.
    async fn finalize_run(&self, thread_id: &str) -> Result<()> {
        let accessible = vec![(ArtifactScope::Session, thread_id.to_string())];
        let artifacts = self
            .artifact_runtime
            .store()
            .list(
                &accessible,
                Some(ArtifactScope::Session),
                ARTIFACT_LINK_SCAN_LIMIT,
            )
            .await?;
        if artifacts.is_empty() {
            return Ok(());
        }
        let already_linked: std::collections::HashSet<String> = self
            .session_runtime
            .store()
            .list_artifact_links(thread_id)
            .await?
            .into_iter()
            .map(|link| link.artifact_id)
            .collect();
        for artifact in artifacts {
            if already_linked.contains(&artifact.id) {
                continue;
            }
            self.session_runtime
                .store()
                .link_artifact(
                    thread_id,
                    SessionArtifactLink {
                        artifact_id: artifact.id,
                        source_refs: artifact.source_refs,
                        promotion_policy: None,
                        created_at_ms: artifact.created_at_ms,
                    },
                )
                .await?;
        }
        Ok(())
    }
}

/// What a live run sends to its host while it goes.
struct Live {
    tx: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    configuration_tx: Option<tokio::sync::oneshot::Sender<serde_json::Value>>,
    handle: RunHandle,
}

/// A prompt running (from [`FrameworkRunner::start_prompt`]): its events as
/// they happen, and its controls.
pub struct LiveRun {
    events: tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    configuration: Option<tokio::sync::oneshot::Receiver<serde_json::Value>>,
    handle: RunHandle,
    task: Option<tokio::task::JoinHandle<Result<AgentRunReport>>>,
}

impl LiveRun {
    pub(crate) fn poll_configuration(
        &mut self,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<serde_json::Value>> {
        let Some(receiver) = &mut self.configuration else {
            return Poll::Ready(None);
        };
        let result = std::task::ready!(std::pin::Pin::new(receiver).poll(cx));
        self.configuration = None;
        Poll::Ready(result.ok())
    }
    /// The next event of the turn, as it happens; `None` once the turn has
    /// ended (its last event is [`AgentEvent::Stopped`] or
    /// [`AgentEvent::Failed`]) or the run could not start (see
    /// [`finish`](Self::finish)).
    pub async fn next_event(&mut self) -> Option<AgentEvent> {
        self.events.recv().await
    }

    pub(crate) fn poll_next_event(&mut self, cx: &mut TaskContext<'_>) -> Poll<Option<AgentEvent>> {
        self.events.poll_recv(cx)
    }

    /// The run's controls, to keep where the events are not read.
    pub fn handle(&self) -> RunHandle {
        self.handle.clone()
    }

    /// The report [`FrameworkRunner::run_prompt`] would have returned, once
    /// the turn has ended; events not yet read are dropped.
    pub async fn finish(mut self) -> Result<AgentRunReport> {
        let task = self.task.take().context("the run was already finished")?;
        task.await.context("the run's task stopped")?
    }
}

impl Drop for LiveRun {
    fn drop(&mut self) {
        if self.task.as_ref().is_some_and(|t| !t.is_finished()) {
            self.handle.abort();
        }
    }
}

/// The controls of a live run's turn. Cloneable; every clone reaches the
/// same turn.
#[derive(Clone, Default)]
pub struct RunHandle(Arc<Mutex<RunControls>>);

#[derive(Default)]
struct RunControls {
    /// The turn's session while it runs.
    session: Option<AgentSession>,
    /// Asked for before the turn opened.
    steers: Vec<String>,
    aborted: bool,
    ended: bool,
}

impl RunHandle {
    /// Queue a message for the running turn ([`AgentSession::steer`]): the
    /// model reads it at the next step boundary, and
    /// [`AgentEvent::Steered`] reports it read. False once the turn has
    /// ended. A message queued as the turn ends may not be read either, so a
    /// host sends what no `Steered` reported as the next prompt.
    pub fn steer(&self, text: impl Into<String>) -> bool {
        let mut c = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if c.ended || c.aborted {
            return false;
        }
        match &c.session {
            Some(session) => session.steer(text),
            None => c.steers.push(text.into()),
        }
        true
    }

    /// Cancel the turn; its last event is [`AgentEvent::Stopped`] with
    /// [`StopReason::Aborted`].
    pub fn abort(&self) {
        let mut c = self.0.lock().unwrap_or_else(|p| p.into_inner());
        c.aborted = true;
        if let Some(session) = &c.session {
            session.abort_handle().abort();
        }
    }

    fn open(&self, session: &AgentSession) {
        let mut c = self.0.lock().unwrap_or_else(|p| p.into_inner());
        for text in c.steers.drain(..) {
            session.steer(text);
        }
        c.session = Some(session.clone());
    }

    fn started(&self) {
        let c = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let (true, Some(session)) = (c.aborted, &c.session) {
            session.abort_handle().abort();
        }
    }

    fn detach(&self) {
        let mut c = self.0.lock().unwrap_or_else(|p| p.into_inner());
        c.session = None;
        c.ended = true;
    }
}

/// Upper bound on artifacts linked into the session at run end (a safety cap on
/// a pathological run that produced an unbounded number of artifacts).
const ARTIFACT_LINK_SCAN_LIMIT: usize = 1_000;

/// A prompt that starts a turn, and how many prompts the thread held before it.
struct AskedPrompt<'a> {
    text: &'a str,
    earlier: u32,
}
/// The least time between two context snapshots sent during a turn.
const LIVE_USAGE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

fn local_principal() -> Principal {
    Principal::from_user(AuthUser::new(LOCAL_PRINCIPAL))
}

pub(crate) fn mock_builder() -> AgenkitBuilder {
    Agenkit::builder()
        .provider(MockProvider::new("local").default_text("hello from agenkitty mock"))
        .default_model(ModelRef::new("local/default"))
}

pub(crate) fn qwen_builder(config: QwenProviderConfig) -> AgenkitBuilder {
    let provider =
        QwenProvider::new("qwen", config.api_key.expose()).with_base_url(config.base_url);
    Agenkit::builder()
        .provider(provider)
        .default_model(ModelRef::new(config.default_model))
}

/// Map a runtime event onto the supervisor's persisted [`FrameworkEvent`]
/// surface. `None` = deliberately dropped: `AssistantDelta` fragments are a
/// live-UI concern (ephemeral by contract) — this batch runner persists the
/// assembled `AssistantText` that follows them, so folding every word-sized
/// fragment into the session log would only bloat it.
///
/// Text, arguments and output are redacted but kept whole: callers such as the
/// plan drafter read the assistant's reply from these events, and a cut reply
/// loses its closing code fence.
fn map_agent_event(event: AgentEvent) -> Option<FrameworkEvent> {
    Some(match event {
        AgentEvent::Started => FrameworkEvent::started("turn started"),
        AgentEvent::AssistantDelta { .. }
        | AgentEvent::ThoughtSummary { .. }
        | AgentEvent::ToolInputStarted { .. }
        | AgentEvent::ToolInputDelta { .. } => return None,
        AgentEvent::AssistantText { text } => FrameworkEvent::assistant_text(redact_text(&text)),
        AgentEvent::ToolStarted {
            id,
            tool,
            args,
            parent_call_id,
        } => FrameworkEvent::tool_started(tool.clone())
            .with_call_id(id.clone())
            .with_payload(serde_json::json!({
                "call_id": id,
                "args": redact_json(&args),
                "parent_call_id": parent_call_id,
            }))
            .with_source_ref(tool_call_ref(&id, &tool)),
        AgentEvent::ToolCompleted { id, tool, output } => {
            FrameworkEvent::tool_completed(tool.clone())
                .with_call_id(id.clone())
                .with_payload(serde_json::json!({
                    "call_id": id,
                    "output": redact_json(&output),
                }))
                .with_source_ref(tool_call_ref(&id, &tool))
        }
        event @ AgentEvent::ToolFileChanges { .. } => {
            let redactor = Redactor::new().secret_classifier(agenkitty_core::looks_like_secret);
            let Some(AgentWireEvent::ToolFileChanges { id, tool, changes }) =
                AgentEventRedactor::new(redactor).redact(&event)
            else {
                return None;
            };
            if changes.is_empty() {
                return None;
            }
            let source = tool_call_ref(&id, &tool);
            FrameworkEvent::tool_file_changes(tool, id, changes).with_source_ref(source)
        }
        AgentEvent::ToolFailed { id, tool, error } => {
            FrameworkEvent::tool_failed(tool.clone(), redact_text(&error))
                .with_call_id(id.clone())
                .with_payload(serde_json::json!({ "call_id": id }))
                .with_source_ref(tool_call_ref(&id, &tool))
        }
        AgentEvent::ToolBlocked {
            id,
            tool,
            args,
            reason,
        } => FrameworkEvent::tool_blocked(tool.clone(), redact_text(&reason))
            .with_call_id(id.clone())
            .with_payload(serde_json::json!({
                "call_id": id,
                "args": redact_json(&args),
            }))
            .with_source_ref(tool_call_ref(&id, &tool)),
        AgentEvent::Steered { text } => FrameworkEvent::steered(redact_text(&text)),
        AgentEvent::Compacted { folded } => FrameworkEvent::compacted(folded),
        AgentEvent::GoalChecked { verdict, reason } => {
            FrameworkEvent::goal_checked(goal_verdict_name(verdict), redact_text(&reason))
        }
        AgentEvent::SessionUsage { usage } => FrameworkEvent::session_usage(usage),
        AgentEvent::Stopped { reason } => FrameworkEvent::stopped(match reason {
            StopReason::Idle => RunStatus::Idle,
            StopReason::MaxSteps => RunStatus::MaxSteps,
            StopReason::Aborted => RunStatus::Aborted,
            StopReason::ContextFull => RunStatus::ContextFull,
            _ => RunStatus::Unknown,
        }),
        AgentEvent::Failed { error, failure } => {
            let event = FrameworkEvent::failed(redact_text(&error));
            match failure {
                Some(failure) => event.with_payload(
                    serde_json::json!({"kind":failure,"retryable":failure.retryable()}),
                ),
                None => event,
            }
        }
        _ => FrameworkEvent::unknown("unknown agenkit event"),
    })
}

/// A verdict's name in stored events and on the wire.
pub(crate) fn goal_verdict_name(verdict: GoalVerdict) -> &'static str {
    match verdict {
        GoalVerdict::Met => "met",
        GoalVerdict::NotYet => "not_yet",
        GoalVerdict::Stuck => "stuck",
        GoalVerdict::Unchecked => "unchecked",
    }
}

fn tool_call_ref(call_id: &str, tool_id: &str) -> SessionSourceRef {
    SessionSourceRef::ToolCall {
        call_id: call_id.to_string(),
        tool_id: tool_id.to_string(),
    }
}

/// How long the settings let a model send nothing before its request fails:
/// a provider that stops answering doesn't hold a turn forever. Unset, Snout
/// waits as long as the model takes.
fn model_silence(config: &agenkitty_core::config::AgenkittyConfig) -> Option<std::time::Duration> {
    config
        .agent
        .model_silence_seconds
        .map(std::time::Duration::from_secs)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn map_agent_event_redacts_assistant_text_in_report_events() {
        let event = map_agent_event(AgentEvent::AssistantText {
            text: "api_key=secret".to_string(),
        })
        .expect("assistant text maps to an event");

        assert_eq!(event.message.as_deref(), Some("[redacted]"));
    }

    #[test]
    fn map_agent_event_keeps_a_long_reply_whole() {
        let text = format!("```markdown\n{}\n```", "a line of the plan\n".repeat(1000));
        let event = map_agent_event(AgentEvent::AssistantText { text: text.clone() })
            .expect("assistant text maps to an event");

        assert_eq!(event.message.as_deref(), Some(text.as_str()));
    }

    #[test]
    fn steers_map_to_their_own_events() {
        // A steer is the person's text: redacted like assistant text.
        let event = map_agent_event(AgentEvent::Steered {
            text: "use api_key=secret".to_string(),
        })
        .expect("a steer maps to an event");
        assert_eq!(event.kind, crate::events::FrameworkEventKind::Steered);
        assert_eq!(event.message.as_deref(), Some("[redacted]"));
    }

    #[test]
    fn map_agent_event_drops_assistant_deltas() {
        // Deltas are ephemeral live-UI fragments; the batch supervisor persists
        // only the assembled AssistantText that follows them.
        assert!(
            map_agent_event(AgentEvent::AssistantDelta {
                text: "frag".to_string(),
            })
            .is_none()
        );
    }

    #[test]
    fn tool_output_carrying_a_secret_is_redacted_in_the_event() {
        // Every tool's output flows through map_agent_event -> the session
        // redactor, which uses the shared F3 classifier. So a secret in a
        // process/fs/patch tool result is redacted before it persists — the
        // transitive coverage for the tools that legitimately return workspace
        // content (they must not be corrupted at the source, only redacted here).
        let event = map_agent_event(AgentEvent::ToolCompleted {
            id: "call-1".to_string(),
            tool: "process.run".to_string(),
            output: serde_json::json!({ "stdout": "export TOKEN=bearer sk-live-123" }),
        })
        .expect("tool completion maps to an event");
        let payload = event.payload.expect("tool payload");
        assert_eq!(payload["output"]["stdout"], "[redacted]");
    }

    fn live_options(prompt: &str, tool_ids: &[&str]) -> AgentRunOptions {
        AgentRunOptions {
            agent_id: "test".to_string(),
            model: "local/default".to_string(),
            system: "Use tools when needed.".to_string(),
            prompt: prompt.to_string(),
            thread_id: None,
            max_steps_per_turn: 4,
            tool_ids: tool_ids.iter().map(|t| t.to_string()).collect(),
        }
    }

    async fn drain(run: &mut LiveRun) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        while let Some(event) = run.next_event().await {
            events.push(event);
        }
        events
    }

    #[tokio::test]
    async fn native_jsonl_diff_matches_patch_and_tree_mutations_and_honors_read_policy() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        fs::create_dir(root.join("srcdir")).unwrap();
        fs::write(root.join("adjust.txt"), "before\n").unwrap();
        fs::write(root.join("srcdir/entry.txt"), "moved\n").unwrap();
        fs::write(root.join("large.txt"), "a".repeat(9 * 1024)).unwrap();
        let patch = "*** Begin Patch\n*** Update File: adjust.txt\n@@\n-before\n+after\n*** Add File: created.txt\n+created\n*** End Patch";
        let provider = MockProvider::new("local")
            .on_prompt_tool(
                "edit files",
                "patch.apply",
                serde_json::json!({"patch":patch}),
            )
            .on_prompt_tool(
                "move directory",
                "fs.move",
                serde_json::json!({"source":"srcdir","destination":"dstdir"}),
            )
            .on_prompt_tool(
                "replace large file",
                "fs.write",
                serde_json::json!({"path":"large.txt","content":"small"}),
            )
            .on_prompt_tool(
                "write without read",
                "fs.write",
                serde_json::json!({"path":"write-only.txt","content":"written"}),
            );
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
            builder,
            &root,
            root.join("sessions"),
        )
        .unwrap()
        .with_approver(Arc::new(crate::policy::StaticApprover(true)))
        .with_session_settings(SessionSettings {
            recipe_trust: None,
            machines: None,
            registry: Default::default(),
            workspace: root.clone(),
            models: vec!["local/default".into()],
            default_effort: None,
            thought_summaries: false,
            default_profile: Default::default(),
            overrides: Default::default(),
        });

        for (prompt, tool, expected) in [
            (
                "edit files",
                "patch.apply",
                vec![
                    ("adjust.txt", Some("before\n"), Some("after\n")),
                    ("created.txt", None, Some("created\n")),
                ],
            ),
            (
                "move directory",
                "fs.move",
                vec![
                    ("srcdir/entry.txt", Some("moved\n"), None),
                    ("dstdir/entry.txt", None, Some("moved\n")),
                ],
            ),
            ("replace large file", "fs.write", vec![]),
            ("write without read", "fs.write", vec![]),
        ] {
            if prompt == "write without read" {
                fs::create_dir(root.join(".agenkitty")).unwrap();
                fs::write(
                    root.join(".agenkitty/config.toml"),
                    "[policy]\nread_mode = \"deny\"\n",
                )
                .unwrap();
            }
            let mut options = live_options(prompt, &[tool]);
            options.max_steps_per_turn = 1;
            let mut run = runner.start_prompt(options);
            let events = drain(&mut run).await;
            let report = run.finish().await.unwrap();
            assert!(!report.failed());
            let mut redactor = AgentEventRedactor::new(
                Redactor::new().secret_classifier(agenkitty_core::looks_like_secret),
            );
            let frames: Vec<_> = events
                .iter()
                .filter_map(|event| redactor.redact(event))
                .map(|event| serde_json::to_value(event).unwrap())
                .collect();
            let diff = frames
                .iter()
                .find(|frame| frame["event"] == "tool_file_changes");
            if expected.is_empty() {
                assert!(diff.is_none());
                continue;
            }
            let diff = diff.unwrap();
            let completion = frames
                .iter()
                .find(|frame| frame["event"] == "tool_completed")
                .unwrap();
            assert_eq!(diff["id"], completion["id"]);
            let expected: Vec<_> = expected.into_iter().map(|(path, old_text, new_text)| {
                serde_json::json!({"path":root.join(path),"old_text":old_text,"new_text":new_text})
            }).collect();
            assert_eq!(diff["changes"], serde_json::json!(expected));
        }
        assert_eq!(fs::read_to_string(root.join("large.txt")).unwrap(), "small");
        assert_eq!(
            fs::read_to_string(root.join("write-only.txt")).unwrap(),
            "written"
        );
    }

    #[tokio::test]
    async fn saved_effort_and_model_reach_the_provider_on_the_next_turn() {
        use agk::server::{
            BoxFuture, GenerateRequest, GenerateResponse, Provider, ProviderContext,
        };
        use agk_core::{AgenkitResult, ThinkingLevel};

        struct RecordingProvider(Arc<Mutex<Option<GenerateRequest>>>);
        impl Provider for RecordingProvider {
            fn id(&self) -> &str {
                "anthropic"
            }

            fn generate<'a>(
                &'a self,
                request: GenerateRequest,
                _context: &'a ProviderContext,
            ) -> BoxFuture<'a, AgenkitResult<GenerateResponse>> {
                *self.0.lock().unwrap() = Some(request);
                Box::pin(async { Ok(GenerateResponse::text("done")) })
            }
        }

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let last = Arc::new(Mutex::new(None));
        let default_model = "anthropic/claude-haiku-4-5";
        let chosen_model = "anthropic/claude-sonnet-4-6";
        let registry = Arc::new(agk::server::ModelRegistry::default());
        registry
            .register(agk::server::ModelInfo {
                reasoning: Some(true),
                effort_levels: Some(vec!["high".into()]),
                ..agk::server::ModelInfo::new(chosen_model)
            })
            .unwrap();
        let builder = Agenkit::builder()
            .model_registry(registry)
            .provider(RecordingProvider(last.clone()))
            .default_model(ModelRef::new(default_model));
        let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
            builder,
            root,
            root.join("sessions"),
        )
        .unwrap()
        .with_session_settings(SessionSettings {
            recipe_trust: None,
            machines: None,
            registry: Default::default(),
            workspace: root.to_path_buf(),
            models: vec![default_model.into(), chosen_model.into()],
            default_effort: None,
            thought_summaries: false,
            default_profile: Default::default(),
            overrides: ConfigChange::default(),
        });
        let mut options = live_options("fixture", &[]);
        options.model = default_model.into();
        options.thread_id = Some(runner.create_session(&options).await.unwrap());
        runner
            .configuration_options(
                &options,
                Some(&ConfigChange {
                    model: Some(chosen_model.into()),
                    effort: Some(ThinkingLevel::High),
                    profile: None,
                    goal: None,
                    planning: None,
                }),
            )
            .await
            .unwrap();
        assert!(!runner.run_prompt(options).await.unwrap().failed());
        let request = last.lock().unwrap().take().unwrap();
        assert_eq!(request.model.as_str(), chosen_model);
        assert_eq!(request.thinking, ThinkingLevel::High);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_resumed_turn_reaps_the_threads_background_process() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let builder = Agenkit::builder()
            .provider(
                MockProvider::new("local")
                    .on_prompt_tool(
                        "start fixture",
                        "process.spawn",
                        serde_json::json!({"command":["sleep","30"]}),
                    )
                    .with_delay_ms(100),
            )
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
            builder,
            root,
            root.join("sessions"),
        )
        .unwrap()
        .with_approver(Arc::new(crate::policy::StaticApprover(true)));
        let mut starting = live_options("start fixture", &["process.spawn"]);
        starting.max_steps_per_turn = 1;
        let report = runner.run_prompt(starting).await.unwrap();
        let pid = report
            .events
            .iter()
            .filter_map(|event| event.payload.as_ref())
            .find_map(|payload| payload["output"]["pid"].as_i64())
            .unwrap();
        let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
        assert!(nix::sys::signal::kill(pid, None).is_ok());

        let mut resuming = live_options("continue", &[]);
        resuming.thread_id = Some(report.thread_id);
        let mut run = runner.start_prompt(resuming);
        assert!(matches!(run.next_event().await, Some(AgentEvent::Started)));
        run.handle().abort();
        let events = tokio::time::timeout(std::time::Duration::from_secs(5), drain(&mut run))
            .await
            .unwrap();
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Stopped {
                reason: StopReason::Aborted
            })
        ));
        assert_eq!(
            nix::sys::signal::kill(pid, None),
            Err(nix::errno::Errno::ESRCH)
        );
        assert!(!run.finish().await.unwrap().failed());
    }

    #[tokio::test]
    async fn a_live_run_hands_over_each_event_as_it_happens() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "hello from repo\n").unwrap();
        let provider = MockProvider::new("local")
            .on_prompt_tool(
                "read note",
                "fs.read",
                serde_json::json!({ "path": "note.txt", "start_line": 1, "max_lines": 1 }),
            )
            .default_text("done");
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools(builder, dir.path()).unwrap();
        let mut run = runner.start_prompt(live_options("read note", &["fs.read"]));
        let events = drain(&mut run).await;
        let at = |pred: &dyn Fn(&AgentEvent) -> bool| events.iter().position(pred);
        let tool =
            at(&|e| matches!(e, AgentEvent::ToolCompleted { tool, .. } if tool == "fs.read"));
        let delta = at(&|e| matches!(e, AgentEvent::AssistantDelta { .. }));
        let text = at(&|e| matches!(e, AgentEvent::AssistantText { text } if text == "done"));
        assert!(
            matches!((tool, delta, text), (Some(t), Some(d), Some(x)) if t < d && d < x),
            "{events:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Stopped {
                    reason: StopReason::Idle
                })
            ),
            "{events:?}"
        );
        // The report is run_prompt's: the persisted events, no deltas.
        let report = run.finish().await.unwrap();
        assert!(
            report
                .events
                .iter()
                .any(|e| e.tool.as_deref() == Some("fs.read"))
        );
        assert!(
            report
                .events
                .iter()
                .any(|e| e.message.as_deref() == Some("done"))
        );
        assert!(!report.thread_id.is_empty());
    }

    #[tokio::test]
    async fn a_live_run_takes_a_steer_and_stops_when_asked() {
        let runner = FrameworkRunner::mock();
        // Asked for before the turn opened: the turn reads it.
        let mut run = runner.start_prompt(live_options("hello", &[]));
        assert!(run.handle().steer("and one more thing"));
        let events = drain(&mut run).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::Steered { text } if text == "and one more thing")),
            "{events:?}"
        );
        let handle = run.handle();
        run.finish().await.unwrap();
        assert!(
            !handle.steer("too late"),
            "a steer after the turn ended is refused"
        );

        let mut run = runner.start_prompt(live_options("hello", &[]));
        run.handle().abort();
        let events = drain(&mut run).await;
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Stopped {
                    reason: StopReason::Aborted
                })
            ),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn mock_runner_produces_assistant_text() {
        let report = FrameworkRunner::mock()
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Answer briefly.".to_string(),
                prompt: "hello".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: Vec::new(),
            })
            .await
            .unwrap();
        assert!(
            report
                .events
                .iter()
                .any(|event| event.message.as_deref() == Some("hello from agenkitty mock"))
        );
    }

    async fn run_fs_write_prompt(dir: &std::path::Path) -> AgentRunReport {
        let provider = MockProvider::new("local")
            .on_prompt_tool(
                "write note",
                "fs.write",
                serde_json::json!({ "path": "note.txt", "content": "hello" }),
            )
            .default_text("done");
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools(builder, dir).unwrap();
        runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Use tools when needed.".to_string(),
                prompt: "write note".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: vec!["fs.write".to_string()],
            })
            .await
            .unwrap()
    }

    fn tool_blocked_event(report: &AgentRunReport) -> &FrameworkEvent {
        report
            .events
            .iter()
            .find(|event| matches!(event.kind, crate::events::FrameworkEventKind::ToolBlocked))
            .expect("a ToolBlocked event")
    }

    #[tokio::test]
    async fn policy_asks_fail_closed_without_an_approver() {
        // fs.write's spec defaults to Ask; with no project override and no
        // approver, the call must be blocked before the tool runs.
        let dir = tempfile::tempdir().unwrap();
        let report = run_fs_write_prompt(dir.path()).await;

        let blocked = tool_blocked_event(&report);
        assert_eq!(blocked.tool.as_deref(), Some("fs.write"));
        assert!(
            blocked.call_id.as_deref().is_some_and(|id| !id.is_empty()),
            "blocked event must carry the invocation id"
        );
        assert!(!dir.path().join("note.txt").exists(), "tool must not run");
    }

    #[tokio::test]
    async fn project_write_mode_deny_blocks_fs_write_at_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".agenkitty")).unwrap();
        fs::write(
            dir.path().join(".agenkitty").join("config.toml"),
            "[policy]\nwrite_mode = \"deny\"\n",
        )
        .unwrap();
        let report = run_fs_write_prompt(dir.path()).await;

        let blocked = tool_blocked_event(&report);
        assert_eq!(blocked.tool.as_deref(), Some("fs.write"));
        assert!(blocked.call_id.is_some());
        assert!(!dir.path().join("note.txt").exists(), "tool must not run");
    }

    #[tokio::test]
    async fn approver_approval_lets_an_ask_tool_run() {
        let dir = tempfile::tempdir().unwrap();
        let provider = MockProvider::new("local")
            .on_prompt_tool(
                "write note",
                "fs.write",
                serde_json::json!({ "path": "note.txt", "content": "hello" }),
            )
            .default_text("done");
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools(builder, dir.path())
            .unwrap()
            .with_approver(Arc::new(crate::policy::StaticApprover(true)));
        let report = runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Use tools when needed.".to_string(),
                prompt: "write note".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: vec!["fs.write".to_string()],
            })
            .await
            .unwrap();

        assert!(report.events.iter().any(|event| {
            matches!(event.kind, crate::events::FrameworkEventKind::ToolCompleted)
                && event.tool.as_deref() == Some("fs.write")
        }));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn approver_denial_blocks_an_ask_tool() {
        let dir = tempfile::tempdir().unwrap();
        let provider = MockProvider::new("local")
            .on_prompt_tool(
                "write note",
                "fs.write",
                serde_json::json!({ "path": "note.txt", "content": "hello" }),
            )
            .default_text("done");
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools(builder, dir.path())
            .unwrap()
            .with_approver(Arc::new(crate::policy::StaticApprover(false)));
        let report = runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Use tools when needed.".to_string(),
                prompt: "write note".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: vec!["fs.write".to_string()],
            })
            .await
            .unwrap();

        let blocked = tool_blocked_event(&report);
        assert_eq!(blocked.tool.as_deref(), Some("fs.write"));
        assert!(
            blocked
                .message
                .as_deref()
                .is_some_and(|reason| reason.contains("denied by operator"))
        );
        assert!(!dir.path().join("note.txt").exists(), "tool must not run");
    }

    #[tokio::test]
    async fn project_write_mode_allow_loosens_fs_write() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".agenkitty")).unwrap();
        fs::write(
            dir.path().join(".agenkitty").join("config.toml"),
            "[policy]\nwrite_mode = \"allow\"\n",
        )
        .unwrap();
        let report = run_fs_write_prompt(dir.path()).await;

        assert!(
            report.events.iter().any(|event| {
                matches!(event.kind, crate::events::FrameworkEventKind::ToolCompleted)
                    && event.tool.as_deref() == Some("fs.write")
            }),
            "fs.write must complete under write_mode = allow"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn invalid_project_config_fails_runner_construction() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".agenkitty")).unwrap();
        fs::write(
            dir.path().join(".agenkitty").join("config.toml"),
            "[policy]\nwrite_mode = \"yolo\"\n",
        )
        .unwrap();
        let builder = Agenkit::builder()
            .provider(MockProvider::new("local").default_text("hi"))
            .default_model(ModelRef::new("local/default"));
        assert!(FrameworkRunner::from_builder_with_repo_tools(builder, dir.path()).is_err());
    }

    #[tokio::test]
    async fn mock_runner_executes_fs_read_tool() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "hello from repo\n").unwrap();
        let provider = MockProvider::new("local")
            .on_prompt_tool(
                "read note",
                "fs.read",
                serde_json::json!({ "path": "note.txt", "start_line": 1, "max_lines": 1 }),
            )
            .default_text("done");
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools(builder, dir.path()).unwrap();

        let report = runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Use tools when needed.".to_string(),
                prompt: "read note".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: vec!["fs.read".to_string()],
            })
            .await
            .unwrap();

        assert!(
            report
                .events
                .iter()
                .any(|event| event.tool.as_deref() == Some("fs.read"))
        );
        let persisted = runner
            .session_runtime
            .store()
            .list_events(
                &report.thread_id,
                crate::tools::SessionEventFilter {
                    after_seq: None,
                    start_seq: None,
                    end_seq: None,
                    limit: 20,
                    kinds: vec![agenkitty_core::SessionEventKind::ToolCompleted],
                },
            )
            .await
            .unwrap();
        assert!(
            persisted
                .iter()
                .any(|event| event.tool.as_deref() == Some("fs.read"))
        );
    }

    #[tokio::test]
    async fn mock_runner_executes_artifact_write_tool() {
        // artifact.write is Write-class / Allow by default (session scope), so
        // it dispatches without prompts and the context token round-trips.
        let dir = tempfile::tempdir().unwrap();
        let provider = MockProvider::new("local")
            .on_prompt_tool(
                "save report",
                "artifact.write",
                serde_json::json!({
                    "name": "report.md",
                    "content": "# Findings",
                    "scope": "session"
                }),
            )
            .default_text("done");
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools(builder, dir.path()).unwrap();

        let report = runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Use tools when needed.".to_string(),
                prompt: "save report".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: vec!["artifact.write".to_string()],
            })
            .await
            .unwrap();

        assert!(report.events.iter().any(|event| {
            matches!(event.kind, crate::events::FrameworkEventKind::ToolCompleted)
                && event.tool.as_deref() == Some("artifact.write")
        }));
        // The artifact landed in the runner's store under the session namespace.
        let accessible = vec![(
            crate::tools::ArtifactScope::Session,
            report.thread_id.clone(),
        )];
        let stored = runner
            .artifact_runtime
            .store()
            .list(&accessible, None, 10)
            .await
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].name, "report.md");
        // Artifact side of the round-trip: the artifact records its session.
        assert!(stored[0].source_refs.contains(&SessionSourceRef::Thread {
            thread_id: report.thread_id.clone(),
        }));
        // Session side: finalize_run linked the artifact into session metadata,
        // so it's discoverable via the session's artifact links / export.
        let links = runner
            .session_runtime
            .store()
            .list_artifact_links(&report.thread_id)
            .await
            .unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].artifact_id, stored[0].id);
        assert!(links[0].source_refs.contains(&SessionSourceRef::Thread {
            thread_id: report.thread_id.clone(),
        }));

        // Idempotent across a resume: re-running the same thread does not
        // double-link the already-linked artifact.
        let resumed = runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Use tools when needed.".to_string(),
                prompt: "noop".to_string(),
                thread_id: Some(report.thread_id.clone()),
                max_steps_per_turn: 4,
                tool_ids: vec!["artifact.write".to_string()],
            })
            .await
            .unwrap();
        let links = runner
            .session_runtime
            .store()
            .list_artifact_links(&resumed.thread_id)
            .await
            .unwrap();
        assert_eq!(links.len(), 1, "resume must not double-link");
    }

    #[tokio::test]
    async fn mock_runner_executes_session_info_tool() {
        let provider = MockProvider::new("local")
            .on_prompt_tool("inspect session", "session.info", serde_json::json!({}))
            .default_text("done");
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let dir = tempfile::tempdir().unwrap();
        let runner = FrameworkRunner::from_builder_with_repo_tools(builder, dir.path()).unwrap();

        let report = runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Use tools when needed.".to_string(),
                prompt: "inspect session".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: vec!["session.info".to_string()],
            })
            .await
            .unwrap();

        assert!(
            report
                .events
                .iter()
                .any(|event| event.tool.as_deref() == Some("session.info"))
        );
        assert!(!report.failed());
    }

    #[cfg(unix)]
    #[test]
    fn ending_a_turn_releases_the_lock_with_an_inherited_descriptor_open() {
        let project = tempfile::tempdir().unwrap();
        let runner = FrameworkRunner::mock_for_project_with_session_root(
            project.path(),
            project.path().join("sessions"),
        )
        .unwrap();
        let lock = runner.lock_turn("test-thread").unwrap().unwrap();
        let inherited = lock.0.try_clone().unwrap();
        assert!(runner.lock_turn("test-thread").is_err());

        drop(lock);

        let next_turn = runner.lock_turn("test-thread").unwrap();
        assert!(next_turn.is_some());
        drop(inherited);
    }

    #[tokio::test]
    async fn durable_runner_resumes_thread_and_metadata_by_id() {
        let project = tempfile::tempdir().unwrap();
        let sessions = tempfile::tempdir().unwrap();
        let first_runner =
            FrameworkRunner::mock_for_project_with_session_root(project.path(), sessions.path())
                .unwrap();
        let first = first_runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Answer briefly.".to_string(),
                prompt: "first".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: Vec::new(),
            })
            .await
            .unwrap();
        let first_identity = first_runner
            .session_runtime
            .store()
            .identity(&first.thread_id)
            .await
            .unwrap()
            .unwrap();
        let first_event_count = first_runner
            .session_runtime
            .store()
            .event_count(&first.thread_id)
            .await
            .unwrap();

        let second_runner =
            FrameworkRunner::mock_for_project_with_session_root(project.path(), sessions.path())
                .unwrap();
        let second = second_runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Answer briefly.".to_string(),
                prompt: "second".to_string(),
                thread_id: Some(first.thread_id.clone()),
                max_steps_per_turn: 4,
                tool_ids: Vec::new(),
            })
            .await
            .unwrap();
        let second_identity = second_runner
            .session_runtime
            .store()
            .identity(&first.thread_id)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(second.thread_id, first.thread_id);
        assert_eq!(first_identity.created_at_ms, second_identity.created_at_ms);
        assert_eq!(
            second_identity.transcript_store,
            SessionStoreKind::LocalJsonl
        );
        assert_eq!(second_identity.metadata_store, SessionStoreKind::LocalJsonl);
        assert_eq!(second.session.metadata_store, SessionStoreKind::LocalJsonl);
        assert_eq!(
            second.session.principal_key.as_deref(),
            Some("local:agenkitty")
        );
        assert!(
            second_runner
                .session_runtime
                .store()
                .event_count(&first.thread_id)
                .await
                .unwrap()
                > first_event_count
        );
    }

    #[tokio::test]
    async fn mock_runner_executes_patch_apply_tool_in_qwen_example_copy() {
        let temp = tempfile::tempdir().unwrap();
        let example_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/agenkitty-qwen")
            .canonicalize()
            .unwrap();
        let project_root = temp.path().join("agenkitty-qwen");
        copy_dir_all(&example_root, &project_root).unwrap();
        // patch.apply is write-class (default Ask, fails closed headless);
        // this test drives the mutation itself, so its project loosens the
        // class explicitly.
        fs::write(
            project_root.join(".agenkitty").join("config.toml"),
            "[policy]\nwrite_mode = \"allow\"\n",
        )
        .unwrap();

        let provider = MockProvider::new("local")
            .on_prompt_tool(
                "patch example",
                "patch.apply",
                serde_json::json!({
                    "patch": "*** Begin Patch\n*** Add File: PATCH_SMOKE.md\n+patched from mock provider\n*** End Patch\n"
                }),
            )
            .default_text("done");
        let builder = Agenkit::builder()
            .provider(provider)
            .default_model(ModelRef::new("local/default"));
        let runner = FrameworkRunner::from_builder_with_repo_tools(builder, &project_root).unwrap();

        let report = runner
            .run_prompt(AgentRunOptions {
                agent_id: "test".to_string(),
                model: "local/default".to_string(),
                system: "Use tools when needed.".to_string(),
                prompt: "patch example".to_string(),
                thread_id: None,
                max_steps_per_turn: 4,
                tool_ids: vec!["patch.apply".to_string()],
            })
            .await
            .unwrap();

        assert!(
            report
                .events
                .iter()
                .any(|event| event.tool.as_deref() == Some("patch.apply"))
        );
        let persisted = runner
            .session_runtime
            .store()
            .list_events(
                &report.thread_id,
                crate::tools::SessionEventFilter {
                    after_seq: None,
                    start_seq: None,
                    end_seq: None,
                    limit: 20,
                    kinds: vec![agenkitty_core::SessionEventKind::ToolCompleted],
                },
            )
            .await
            .unwrap();
        assert!(
            persisted
                .iter()
                .any(|event| event.tool.as_deref() == Some("patch.apply"))
        );
        assert_eq!(
            fs::read_to_string(project_root.join("PATCH_SMOKE.md")).unwrap(),
            "patched from mock provider\n"
        );
    }

    fn copy_dir_all(source: &Path, destination: &Path) -> std::io::Result<()> {
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let target = destination.join(entry.file_name());
            if file_type.is_dir() {
                copy_dir_all(&entry.path(), &target)?;
            } else {
                fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
}
