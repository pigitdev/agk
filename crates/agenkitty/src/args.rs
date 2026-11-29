use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agk::server::{Agenkit, AgentEvent, AgentEventRedactor, SecretString};
use agk_anthropic::AnthropicProvider;
use agk_core::{ModelRef, Redactor};
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::events::{render_human, render_jsonl};
use crate::policy::{AutoApprover, ToolApprover, TtyApprover};
use crate::project::ProjectContext;
use crate::sessions::{SessionExportOptions, SessionHost, SessionListFilter};
use crate::supervisor::{AgentRunOptions, FrameworkRunner, QwenProviderConfig};
use crate::tools::{LocalJsonlSessionMetadataStore, resolve_tool_ids};

/// AGK command-line interface.
#[derive(Debug, Parser)]
#[command(name = "agk")]
#[command(about = "Open agent framework on top of AGK")]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Validate project discovery and framework configuration.
    Doctor(DoctorArgs),
    /// Run one prompt through the local framework runner.
    Run(RunArgs),
    /// Serve native AGK sessions over ACP v1 on stdin and stdout.
    Acp(SessionOptions),
    /// Inspect durable sessions in a workspace as JSON.
    Session(SessionArgs),
    /// Inspect, validate, and render Agent Skills (RFC-121) without a run.
    Skills(crate::skills::SkillsArgs),
    /// Internal: the bubblewrap egress-proxy entrypoint. Not a user command — it
    /// runs the real command behind an in-namespace loopback→UDS relay.
    #[cfg(unix)]
    #[command(name = "__egress-shim", hide = true)]
    EgressShim(EgressShimArgs),
}

#[derive(Debug, Parser)]
struct DoctorArgs {
    /// Project root.
    #[arg(long, default_value = ".")]
    path: PathBuf,
}

#[derive(Debug, Parser)]
struct RunArgs {
    /// Project root.
    #[arg(long, default_value = ".")]
    path: PathBuf,
    #[command(flatten)]
    session: SessionOptions,
    /// Resume an existing durable agent thread id.
    #[arg(long)]
    thread_id: Option<String>,
    /// Render format.
    #[arg(long, default_value = "human")]
    format: OutputFormat,
    /// Auto-approve every `Ask`-gated tool call without prompting. Required to
    /// run write/command tools non-interactively (CI, piped input) where no
    /// operator can answer the TTY prompt. Without it, `Ask` tools fail closed
    /// in a non-terminal invocation.
    #[arg(long, short = 'y')]
    yes: bool,
    /// Prompt to send to the agent.
    prompt: String,
}

#[derive(Debug, Args)]
struct SessionArgs {
    /// Workspace directory.
    #[arg(long, global = true, default_value = ".")]
    path: PathBuf,
    /// Durable session root. Relative paths are resolved against the workspace.
    #[arg(long, global = true, value_name = "PATH")]
    session_root: Option<PathBuf>,
    #[command(subcommand)]
    command: SessionCommand,
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// List sessions in this workspace.
    List,
    /// Show the identity of one session.
    Show { thread_id: String },
    /// Export session metadata and recent redacted events.
    Export { thread_id: String },
}

#[derive(Debug, Args)]
pub(crate) struct SessionOptions {
    /// Provider selection.
    #[arg(long, default_value = "mock")]
    provider: ProviderArg,
    /// Read provider settings from a dotenv-style file. Uses QWEN_ or
    /// ANTHROPIC_ variables for the selected provider.
    #[arg(long, value_name = "PATH")]
    env_file: Option<PathBuf>,
    /// Provider-qualified model alias or a bare model ID for the selected provider.
    #[arg(long)]
    model: Option<String>,
    /// Comma-separated tool ids to expose to the agent. Use `none` to disable
    /// tools for a run. The default matches `default_read_only_tool_ids`,
    /// including the skill tools — the `## Skills` prompt part is gated on
    /// `skill.use` being present here.
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "fs.search,fs.list,fs.read,fs.stat,fs.exists,session.info,session.events,skill.use,skill.read"
    )]
    tools: Vec<String>,
    /// Agent id persisted on the thread.
    #[arg(long, default_value = "agenkitty")]
    agent_id: String,
    /// Durable session root for transcript and Agenkitty metadata. Relative
    /// paths are resolved against the project root.
    #[arg(long, value_name = "PATH")]
    session_root: Option<PathBuf>,
}

#[cfg(unix)]
#[derive(Debug, Parser)]
struct EgressShimArgs {
    /// The host egress proxy's Unix socket, bound into the sandbox.
    #[arg(long)]
    uds: PathBuf,
    /// The command to run behind the relay (everything after `--`).
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ProviderArg {
    Mock,
    Qwen,
    Anthropic,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum OutputFormat {
    Human,
    Jsonl,
    StreamJsonl,
}

pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Doctor(args) => doctor(args).await,
        Command::Run(args) => run_prompt(args).await,
        Command::Acp(options) => crate::acp::run(options).await,
        Command::Session(args) => inspect_session(args).await,
        Command::Skills(args) => {
            // The skills CLI carries its own 0/1/2 exit-code contract
            // (success / findings / usage), so it exits directly instead of
            // flattening into anyhow's single failure code.
            std::process::exit(crate::skills::run(args));
        }
        #[cfg(unix)]
        Command::EgressShim(args) => {
            // Replace this process's exit status with the wrapped command's.
            let code = crate::tools::process::run_egress_shim(args.uds, args.command).await;
            std::process::exit(code);
        }
    }
}

async fn inspect_session(args: SessionArgs) -> Result<()> {
    let root = canonical_workspace(&args.path)?;
    let project_id = root.to_string_lossy().into_owned();
    let host = session_host(&root, args.session_root.as_deref())?;
    let value = match &args.command {
        SessionCommand::List => {
            let entries = match host {
                Some(host) => {
                    host.list(SessionListFilter::local(Some(project_id)))
                        .await?
                }
                None => Vec::new(),
            };
            serde_json::to_value(entries)?
        }
        SessionCommand::Show { thread_id } | SessionCommand::Export { thread_id } => {
            let host = host.context("session not found in this workspace")?;
            let identity = host
                .open_local(thread_id, Some(&project_id))
                .await?
                .context("session not found in this workspace")?;
            if matches!(&args.command, SessionCommand::Show { .. }) {
                serde_json::to_value(identity)?
            } else {
                serde_json::to_value(
                    host.export(thread_id, SessionExportOptions::default())
                        .await?,
                )?
            }
        }
    };
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

pub(crate) fn canonical_workspace(path: &Path) -> Result<PathBuf> {
    let root = path
        .canonicalize()
        .with_context(|| format!("resolve workspace `{}`", path.display()))?;
    anyhow::ensure!(root.is_dir(), "workspace must be a directory");
    Ok(root)
}

fn session_host(root: &Path, session_root: Option<&Path>) -> Result<Option<SessionHost>> {
    let metadata = resolve_session_root(root, session_root).join("metadata");
    if metadata.try_exists()? {
        Ok(Some(SessionHost::new(Arc::new(
            LocalJsonlSessionMetadataStore::open(metadata)?,
        ))))
    } else {
        Ok(None)
    }
}

async fn doctor(args: DoctorArgs) -> Result<()> {
    let project = ProjectContext::discover(&args.path)
        .with_context(|| format!("discover project at `{}`", args.path.display()))?;
    println!("agk doctor");
    println!("  root: {}", project.root.display());
    println!("  AGENTS.md: {}", yes_no(project.agents_md.is_some()));
    println!(
        "  .agenkitty/instructions.md: {}",
        yes_no(project.agenkitty_instructions.is_some())
    );
    // Doctor diagnoses; it must not die on the config it is diagnosing.
    match crate::project::load_project_config(&project.root) {
        Ok(config) if config.skills.enabled => {
            // The same pipeline the runtime uses, so doctor reports exactly
            // what a run would load.
            let catalog =
                crate::tools::SkillRuntime::from_config(&project.root, &config.skills).catalog();
            let errors = catalog
                .diagnostics()
                .iter()
                .filter(|d| d.severity == agenkitty_skills::Severity::Error)
                .count();
            println!("  skills: {} loaded, {} error(s)", catalog.len(), errors);
        }
        Ok(_) => println!("  skills: disabled"),
        Err(err) => println!("  config: INVALID — {err:#}"),
    }
    Ok(())
}

impl SessionOptions {
    pub(crate) fn session_host(&self, workspace: &Path) -> Result<Option<SessionHost>> {
        session_host(workspace, self.session_root.as_deref())
    }

    pub(crate) fn prepare(&self, path: &Path) -> Result<(FrameworkRunner, AgentRunOptions)> {
        let project = ProjectContext::discover(path)
            .with_context(|| format!("discover project at `{}`", path.display()))?;
        // Read the base prompt before the runner is built so an unreadable
        // instructions file fails fast, before any session-root directories are
        // created on disk.
        let base_system = project.system_prompt()?;
        let tool_ids = resolve_tool_ids(&self.tools).map_err(|err| anyhow::anyhow!(err))?;
        let session_root = resolve_session_root(&project.root, self.session_root.as_deref());
        let (runner, model) = match self.provider {
            ProviderArg::Mock => (
                FrameworkRunner::mock_for_project_with_session_root(&project.root, &session_root)?,
                self.model
                    .clone()
                    .unwrap_or_else(|| "local/default".to_string()),
            ),
            ProviderArg::Qwen => qwen_runner(
                self.model.clone(),
                self.env_file.clone(),
                &project.root,
                &session_root,
            )?,
            ProviderArg::Anthropic => anthropic_runner(
                self.model.clone(),
                self.env_file.as_deref(),
                &project.root,
                &session_root,
            )?,
        };
        // The skill index (RFC-121 level 1) rides as a fourth system-prompt part,
        // rendered from the same runtime view the skill.* tools enforce and
        // gated on the skill tools actually being in the run's tool set.
        let system = runner.compose_system_prompt(&base_system, &tool_ids);
        Ok((
            runner,
            AgentRunOptions {
                agent_id: self.agent_id.clone(),
                model,
                system,
                prompt: String::new(),
                thread_id: None,
                max_steps_per_turn: 8,
                tool_ids,
            },
        ))
    }
}

async fn run_prompt(args: RunArgs) -> Result<()> {
    let (runner, mut options) = args.session.prepare(&args.path)?;
    options.prompt = args.prompt;
    options.thread_id = args.thread_id;
    // Approver selection: `--yes` auto-approves (the explicit opt-out for
    // CI/piped runs); otherwise prompt the operator when on a terminal;
    // otherwise no approver, so every Ask fails closed (the secure default —
    // a non-interactive run without `--yes` cannot silently run gated tools).
    let approver: Option<Arc<dyn ToolApprover>> = if args.yes {
        Some(Arc::new(AutoApprover))
    } else {
        TtyApprover::if_interactive().map(|a| Arc::new(a) as Arc<dyn ToolApprover>)
    };
    let runner = match approver {
        Some(approver) => runner.with_approver(approver),
        None => runner,
    };
    if matches!(args.format, OutputFormat::StreamJsonl) {
        return stream_prompt(&runner, options).await;
    }
    let report = runner.run_prompt(options).await?;

    match args.format {
        OutputFormat::Human => render_human(&report.events),
        OutputFormat::Jsonl => {
            for line in render_jsonl(&report.events)? {
                println!("{line}");
            }
        }
        OutputFormat::StreamJsonl => unreachable!("streaming output handled before running"),
    }

    if report.failed() {
        bail!("agent run failed");
    }
    Ok(())
}

async fn stream_prompt(runner: &FrameworkRunner, mut options: AgentRunOptions) -> Result<()> {
    let thread_id = match options.thread_id.take() {
        Some(id) => id,
        None => runner.create_session(&options).await?,
    };
    options.thread_id = Some(thread_id.clone());
    let mut run = runner.start_prompt(options);
    let mut redactor = AgentEventRedactor::new(
        Redactor::new().secret_classifier(agenkitty_core::looks_like_secret),
    );
    while let Some(event) = run.next_event().await {
        if matches!(event, AgentEvent::Started) {
            write_jsonl(&serde_json::json!({"event": "session_opened", "thread_id": thread_id}))?;
        }
        if let Some(event) = redactor.redact(&event) {
            write_jsonl(&event)?;
        }
    }
    if run.finish().await?.failed() {
        bail!("agent run failed");
    }
    Ok(())
}

fn write_jsonl(event: &impl serde::Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, event)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn resolve_session_root(project_root: &Path, session_root: Option<&Path>) -> PathBuf {
    match session_root {
        Some(path) if path.is_absolute() => path.to_path_buf(),
        Some(path) => project_root.join(path),
        None => project_root.join(".agenkitty").join("sessions"),
    }
}

fn qwen_runner(
    model: Option<String>,
    env_file: Option<PathBuf>,
    root: &Path,
    session_root: &Path,
) -> Result<(FrameworkRunner, String)> {
    let env_file = read_provider_env_file(env_file.as_deref(), "QWEN_")?;
    let model = qwen_model_ref(model, &env_file);
    let api_key = env_file
        .api_key
        .or_else(|| std::env::var("QWEN_API_KEY").ok().map(SecretString::new))
        .context("QWEN_API_KEY is not set")?;
    let base_url = env_file
        .base_url
        .or_else(|| std::env::var("QWEN_BASE_URL").ok())
        .context("QWEN_BASE_URL is not set")?;
    let runner = FrameworkRunner::qwen_for_project_with_session_root(
        QwenProviderConfig {
            api_key,
            base_url,
            default_model: model.clone(),
        },
        root,
        session_root,
    )?;
    Ok((runner, model))
}

fn anthropic_runner(
    model: Option<String>,
    env_file: Option<&Path>,
    root: &Path,
    session_root: &Path,
) -> Result<(FrameworkRunner, String)> {
    let env_file = read_provider_env_file(env_file, "ANTHROPIC_")?;
    let model = namespaced_model(
        "anthropic",
        model
            .or(env_file.model)
            .or_else(|| std::env::var("ANTHROPIC_MODEL").ok())
            .unwrap_or_else(|| "claude-sonnet-4-6".to_owned()),
    );
    let api_key = env_file
        .api_key
        .or_else(|| {
            std::env::var("ANTHROPIC_API_KEY")
                .ok()
                .map(SecretString::new)
        })
        .context("ANTHROPIC_API_KEY is not set")?;
    let mut provider = AnthropicProvider::new("anthropic", api_key.expose());
    if let Some(base_url) = env_file
        .base_url
        .or_else(|| std::env::var("ANTHROPIC_BASE_URL").ok())
    {
        provider = provider.with_base_url(base_url);
    }
    let builder = Agenkit::builder()
        .provider(provider)
        .default_model(ModelRef::new(model.clone()));
    let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
        builder,
        root,
        session_root,
    )?;
    Ok((runner, model))
}

fn qwen_model_ref(model: Option<String>, env_file: &ProviderEnvFile) -> String {
    let model = model
        .or_else(|| env_file.model.clone())
        .or_else(|| std::env::var("QWEN_MODEL").ok())
        .unwrap_or_else(|| "qwen-plus".to_string());
    namespaced_model("qwen", model)
}

fn namespaced_model(provider: &str, model: String) -> String {
    if model.contains('/') {
        model
    } else {
        format!("{provider}/{model}")
    }
}

#[derive(Default)]
struct ProviderEnvFile {
    api_key: Option<SecretString>,
    base_url: Option<String>,
    model: Option<String>,
}

fn read_provider_env_file(path: Option<&Path>, prefix: &str) -> Result<ProviderEnvFile> {
    let Some(path) = path else {
        return Ok(ProviderEnvFile::default());
    };
    let content =
        fs::read_to_string(path).with_context(|| format!("read env file `{}`", path.display()))?;
    parse_provider_env_file(&content, prefix)
}

fn parse_provider_env_file(content: &str, prefix: &str) -> Result<ProviderEnvFile> {
    let mut parsed = ProviderEnvFile::default();
    for (index, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((key, value)) = line.split_once('=') else {
            bail!("invalid env line {}: expected KEY=value", index + 1);
        };
        let Some(key) = key.trim().strip_prefix(prefix) else {
            continue;
        };
        match key {
            "API_KEY" => parsed.api_key = Some(SecretString::new(unquote_env_value(value.trim()))),
            "BASE_URL" => parsed.base_url = Some(unquote_env_value(value.trim())),
            "MODEL" => parsed.model = Some(unquote_env_value(value.trim())),
            _ => {}
        }
    }
    Ok(parsed)
}

fn unquote_env_value(value: &str) -> String {
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        if (bytes[0] == b'"' && bytes[value.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[value.len() - 1] == b'\'')
        {
            return value[1..value.len() - 1].to_string();
        }
    }
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::{namespaced_model, parse_provider_env_file, qwen_model_ref, resolve_session_root};
    use std::path::Path;

    #[test]
    fn qwen_model_ref_accepts_bare_or_prefixed_model() {
        assert_eq!(
            namespaced_model("qwen", "qwen-plus".to_string()),
            "qwen/qwen-plus"
        );
        assert_eq!(
            namespaced_model("qwen", "qwen/qwen-max".to_string()),
            "qwen/qwen-max"
        );
    }

    #[test]
    fn qwen_model_ref_prefers_explicit_then_env_file_model() {
        let env = parse_provider_env_file("QWEN_MODEL=qwen-max", "QWEN_").unwrap();
        assert_eq!(qwen_model_ref(None, &env), "qwen/qwen-max");
        assert_eq!(
            qwen_model_ref(Some("qwen-turbo".to_string()), &env),
            "qwen/qwen-turbo"
        );
    }

    #[test]
    fn qwen_env_file_parses_quotes_and_ignores_unknown_keys() {
        let env = parse_provider_env_file(
            r#"
# comment
export QWEN_API_KEY="secret"
QWEN_BASE_URL='https://example.test/compatible-mode/v1'
QWEN_MODEL=qwen-plus
OTHER=value
"#,
            "QWEN_",
        )
        .unwrap();
        assert_eq!(env.api_key.unwrap().expose(), "secret");
        assert_eq!(
            env.base_url.as_deref(),
            Some("https://example.test/compatible-mode/v1")
        );
        assert_eq!(env.model.as_deref(), Some("qwen-plus"));
    }

    #[test]
    fn anthropic_env_loads_only_its_own_provider_settings() {
        let parsed = parse_provider_env_file(
            "QWEN_API_KEY=other-test-key\nANTHROPIC_API_KEY=test-key\nANTHROPIC_MODEL=claude-sonnet-4-6",
            "ANTHROPIC_",
        ).unwrap();
        assert_eq!(parsed.api_key.unwrap().expose(), "test-key");
        assert_eq!(parsed.model.as_deref(), Some("claude-sonnet-4-6"));
        assert!(parsed.base_url.is_none());
    }

    #[test]
    fn session_root_defaults_under_project_and_accepts_overrides() {
        let project = Path::new("/workspace/project");
        assert_eq!(
            resolve_session_root(project, None),
            project.join(".agenkitty").join("sessions")
        );
        assert_eq!(
            resolve_session_root(project, Some(Path::new("state/sessions"))),
            project.join("state/sessions")
        );
        assert_eq!(
            resolve_session_root(project, Some(Path::new("/tmp/agenkitty-sessions"))),
            Path::new("/tmp/agenkitty-sessions")
        );
    }
}
