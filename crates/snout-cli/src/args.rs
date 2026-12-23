use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use snout::server::{
    AgentEvent, AgentEventRedactor, BoxFuture, Principal, ProviderCredential, ProviderCredentials,
    SecretString, Snout, SnoutBuilder,
};
use snout_agent::{PolicyEvaluator, ToolProfile};
use snout_anthropic::AnthropicProvider;
use snout_core::{Content, DecisionRequest, ModelRef, Redactor, SnoutResult, ThinkingLevel};
use snout_oai::{DecisionFormat, MaxTokensParam, OpenAiProvider};

use crate::attachments::{PromptContent, UnsupportedImageModel, has_images, model_accepts_images};
use crate::events::{HumanStream, render_jsonl};
use crate::policy::{AutoApprover, ToolApprover, TtyApprover};
use crate::project::{ProjectContext, load_project_config};
use crate::sessions::{SessionExportOptions, SessionHost, SessionListFilter};
use crate::settings::{ConfigChange, SessionSettings, effort_options, parse_choice, profile_tools};
use crate::supervisor::{
    AgentRunOptions, FrameworkRunner, QwenProviderConfig, mock_builder, qwen_builder,
};
use crate::tools::{
    LocalJsonlSessionMetadataStore, builtin_tool_specs, resolve_tool_ids_with_extra,
};

mod accounts_file;
mod auth;
mod key_file;
mod launcher;
mod mcp;
mod model_catalogue;
mod models;
mod names;
mod preferences;
mod tui;
mod web_tools;

/// The hidden command that runs one Code Mode cell.
const CODE_CELL_COMMAND: &str = "__code-cell";

/// Snout command-line interface.
#[derive(Debug, Parser)]
#[command(name = "snout", version)]
#[command(about = "PiGit's coding agent for the terminal")]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the interactive terminal client.
    Tui(tui::TuiArgs),
    /// Serve workspace session and model discovery over MCP on stdio.
    Mcp(mcp::McpArgs),
    /// Choose which interface to open, with an option to save a default.
    Launcher,
    /// Validate project discovery and framework configuration.
    Doctor(DoctorArgs),
    /// Run one prompt through the local framework runner.
    Run(RunArgs),
    /// Evaluate typed decision questions from a JSON request.
    Decide(DecisionArgs),
    /// Serve native Snout sessions over ACP v1 on stdin and stdout.
    Acp(SessionOptions),
    /// Manage provider API keys in the operating system credential store.
    Auth(auth::AuthArgs),
    /// Inspect durable sessions in a workspace as JSON.
    Session(SessionArgs),
    /// Inspect configured or provider-reported models and refresh the saved catalogue.
    Models(models::ModelsArgs),
    /// Internal worker that can finish saving after a short-lived invocation exits.
    #[command(name = "__refresh-model-cache", hide = true)]
    RefreshModelCache(ProviderOptions),
    /// Internal: runs one Code Mode cell on stdin and stdout for its parent.
    #[command(name = CODE_CELL_COMMAND, hide = true)]
    CodeCell,
    /// List available local tools and their effective workspace policy as JSON.
    Tools(ToolsArgs),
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

#[derive(Debug, Args)]
struct DecisionArgs {
    /// JSON request file, or `-` for stdin.
    #[arg(default_value = "-")]
    request: PathBuf,
    /// Read the selected provider's API key from a dotenv-style file.
    #[arg(long, value_name = "PATH")]
    env_file: Option<PathBuf>,
    /// Override the full Decisions endpoint URL.
    #[arg(long)]
    endpoint: Option<String>,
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
    /// Include a UTF-8 file from this workspace. Repeat for multiple files.
    #[arg(long, value_name = "PATH")]
    file: Vec<PathBuf>,
    /// Include a workspace PNG, JPEG, GIF, or WebP image in a vision-capable turn.
    #[arg(long, value_name = "PATH")]
    image: Vec<PathBuf>,
    /// Connect with an account added in the TUI's `/accounts`, named by its id
    /// or its name. It uses the account's endpoint, model and saved key; a
    /// `--model` replaces only the model.
    #[arg(long, value_name = "NAME OR ID", conflicts_with_all = ["provider", "env_file"])]
    account: Option<String>,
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

#[derive(Clone, Debug, Args)]
pub(crate) struct SessionOptions {
    #[command(flatten)]
    provider: ProviderOptions,
    #[command(flatten)]
    tool_options: ToolOptions,
    /// Reasoning effort for a new session, or an explicit override for a headless turn.
    #[arg(long, value_parser = parse_choice::<ThinkingLevel>)]
    effort: Option<ThinkingLevel>,
    /// Request live Gemini thought summaries for ACP clients. Enabled in the TUI.
    #[arg(long)]
    thought_summaries: bool,
    /// Disable the default JavaScript Code Mode tool for native sessions.
    #[arg(long)]
    no_code_mode: bool,
    /// Agent id persisted on the thread. An agent's memories are kept under it.
    #[arg(long, default_value = "agenkitty")]
    agent_id: String,
    /// Durable session root for transcript and session metadata. Relative
    /// paths are resolved against the project root.
    #[arg(long, value_name = "PATH")]
    session_root: Option<PathBuf>,
    /// Operator-selected MCP configuration to use for native sessions.
    #[cfg(unix)]
    #[arg(long, value_name = "PATH")]
    mcp_config: Option<PathBuf>,
    #[cfg(unix)]
    #[arg(skip)]
    mcp_servers: Arc<[crate::tools::mcp::McpServerConfig]>,
    #[arg(skip)]
    interactive_tools: bool,
    /// The user's list of session stores. A session's store is added to it,
    /// and usage across workspaces reads every store on it.
    #[arg(skip)]
    session_stores: Option<PathBuf>,
    /// The plan drafts running in this Snout, shared by every connection.
    #[arg(skip)]
    plan_drafts: crate::plan::PlanDrafts,
    /// The plan runs going in this Snout, shared by every connection.
    #[arg(skip)]
    plan_runs: crate::plan::PlanRuns,
    /// Where plan runs make their worktrees, outside every repository.
    #[arg(skip)]
    plan_worktrees: Option<PathBuf>,
    /// The plans this user trusts, outside every repository.
    #[arg(skip)]
    plan_trust: Option<PathBuf>,
    /// This user's trusted recipes, by repository.
    #[arg(skip)]
    recipe_trust: Option<PathBuf>,
    /// The branches being shipped, across every session.
    #[arg(skip)]
    ships: crate::shipping::Ships,
    /// The user's list of machines, for planning to choose from.
    #[arg(skip)]
    machines_file: Option<PathBuf>,
    /// The machines this user added, for plans that send work to them.
    #[cfg(unix)]
    #[arg(skip)]
    machines: Option<crate::plan::run::PlanMachines>,
    /// The machine a plan's worker has, for its `machine.run`.
    #[cfg(unix)]
    #[arg(skip)]
    machine: Option<Arc<dyn snout_run::MachineFolder>>,
}

#[derive(Debug)]
pub(crate) struct McpServerNotAllowed;

impl McpServerNotAllowed {
    pub(crate) const MESSAGE: &str =
        "MCP servers must match the host configuration and omit client credentials";
}

impl std::fmt::Display for McpServerNotAllowed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(Self::MESSAGE)
    }
}

impl std::error::Error for McpServerNotAllowed {}

#[derive(Clone, Debug, Args)]
struct ProviderOptions {
    /// Provider selection. Defaults to Mock for protocol and headless commands.
    #[arg(long)]
    provider: Option<ProviderArg>,
    /// Read provider settings from a dotenv-style file. Uses QWEN_,
    /// ANTHROPIC_, or GEMINI_ variables for the selected provider.
    #[arg(long, value_name = "PATH")]
    env_file: Option<PathBuf>,
    /// Provider-qualified model alias or a bare model ID for the selected provider.
    #[arg(long)]
    model: Option<String>,
    /// Additional selectable models for this provider. Repeat or separate with commas.
    #[arg(long, value_delimiter = ',')]
    allow_model: Vec<String>,
    #[arg(skip)]
    api_key: Option<SecretString>,
    #[arg(skip)]
    env_snapshot: Option<ProviderEnvFile>,
    #[arg(skip)]
    registry: Option<Arc<snout::server::ModelRegistry>>,
    /// Leave out Models.dev, the community catalogue that fills in context
    /// sizes and reasoning levels a provider's model list does not report
    /// (also SNOUT_MODELS_DEV=0).
    #[arg(long)]
    no_models_dev: bool,
    /// Fetch the model catalogue from this URL instead of Snout's mirror
    /// of Models.dev, such as https://models.dev/api.json. It must serve the
    /// Models.dev format (also SNOUT_MODELS_URL).
    #[arg(long, value_name = "URL")]
    models_url: Option<String>,
    /// Use the context and output limits a provider's own model list reports
    /// when the catalogue has none for a model (also SNOUT_PROVIDER_LIMITS=1).
    #[arg(long)]
    provider_limits: bool,
    /// Token prices. Overrides SNOUT_MODEL_PRICES and config prices.toml or prices.json.
    #[arg(long, value_name = "PATH")]
    model_prices: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
struct ToolOptions {
    /// Comma-separated tool IDs to expose to the agent. Use `none` to disable
    /// tools. Without this option, native sessions include workspace read tools,
    /// skill tools, and Code Mode; `snout run` and the TUI add the edit tools and
    /// `process.run`.
    #[arg(long, value_delimiter = ',')]
    tools: Vec<String>,
    /// Select auto, manual, read-only, or none from the host tool list.
    #[arg(long, visible_alias = "permission-mode", value_parser = parse_choice::<ToolProfile>)]
    tool_profile: Option<ToolProfile>,
}

#[derive(Debug, Args)]
struct ToolsArgs {
    /// Workspace directory.
    #[arg(long, default_value = ".")]
    path: PathBuf,
    #[command(flatten)]
    options: ToolOptions,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ProviderArg {
    Mock,
    Qwen,
    Anthropic,
    Gemini,
    #[value(name = "openai")]
    OpenAi,
    #[value(name = "openrouter")]
    OpenRouter,
    /// Any server that speaks the Chat Completions API at its base URL.
    #[value(name = "openai-compatible")]
    Compatible,
}

impl ProviderArg {
    fn model_namespace(self) -> &'static str {
        match self {
            Self::Mock => "local",
            Self::Qwen => "qwen",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::OpenAi => "openai",
            Self::OpenRouter => "openrouter",
            Self::Compatible => "compatible",
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Mock => "Mock",
            Self::Qwen => "Qwen",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Gemini",
            Self::OpenAi => "OpenAI",
            Self::OpenRouter => "OpenRouter",
            Self::Compatible => "OpenAI-compatible",
        }
    }

    fn env_prefix(self) -> Option<&'static str> {
        match self {
            Self::Mock => None,
            Self::Qwen => Some("QWEN_"),
            Self::Anthropic => Some("ANTHROPIC_"),
            Self::Gemini => Some("GEMINI_"),
            Self::OpenAi => Some("OPENAI_"),
            Self::OpenRouter => Some("OPENROUTER_"),
            Self::Compatible => Some("OPENAI_COMPATIBLE_"),
        }
    }

    /// The server may not ask for a key, as with a local vLLM or Ollama.
    fn key_optional(self) -> bool {
        matches!(self, Self::Mock | Self::Compatible)
    }

    fn key_variable(self) -> Option<String> {
        self.env_prefix().map(|prefix| format!("{prefix}API_KEY"))
    }

    /// Another variable that provider's own tools read for the same key.
    fn fallback_key_variable(self) -> Option<&'static str> {
        match self {
            Self::Qwen => Some("DASHSCOPE_API_KEY"),
            Self::Gemini => Some("GOOGLE_API_KEY"),
            _ => None,
        }
    }

    fn environment_key(self) -> Option<SecretString> {
        let read = |variable: &str| {
            std::env::var(variable)
                .ok()
                .and_then(|key| nonblank_key(SecretString::new(key)))
        };
        read(&self.key_variable()?).or_else(|| read(self.fallback_key_variable()?))
    }

    fn configured_base_url(self, env: &ProviderEnvFile) -> Option<String> {
        env.base_url
            .clone()
            .filter(|url| !url.trim().is_empty())
            .or_else(|| {
                let prefix = self.env_prefix()?;
                std::env::var(format!("{prefix}BASE_URL"))
                    .ok()
                    .filter(|url| !url.trim().is_empty())
            })
            .or_else(|| {
                (self == Self::Qwen)
                    .then(|| std::env::var("DASHSCOPE_BASE_URL").ok())
                    .flatten()
                    .filter(|url| !url.trim().is_empty())
            })
    }

    fn default_base_url(self) -> Option<&'static str> {
        match self {
            Self::Mock | Self::Qwen | Self::Compatible => None,
            Self::Anthropic => Some(snout_anthropic::DEFAULT_BASE_URL),
            Self::Gemini => Some(snout_oai::GEMINI_BASE_URL),
            Self::OpenAi => Some(snout_oai::DEFAULT_BASE_URL),
            Self::OpenRouter => Some(model_catalogue::OPENROUTER_BASE_URL),
        }
    }
}

impl ProviderOptions {
    fn provider(&self) -> ProviderArg {
        self.provider.unwrap_or(ProviderArg::Mock)
    }

    /// With no model chosen: the one last used with this provider, else the
    /// newest the key can use, by catalogue release date.
    fn default_model(&self, env: &ProviderEnvFile) -> Result<String> {
        let selection = self.provider();
        if selection == ProviderArg::Mock {
            return Ok("default".to_owned());
        }
        let namespace = selection.model_namespace();
        let registry = model_catalogue::registry(self, env);
        let served = registry.provider_models(namespace);
        let history = preferences::config_directory()
            .map(|root| preferences::load_model_history(&root.join("model-history.json")))
            .unwrap_or_default();
        let last_used = history.recent().find(|id| {
            id.split_once('/')
                .is_some_and(|(prefix, rest)| prefix == namespace && !rest.is_empty())
                // A model the provider no longer lists is not offered again.
                && (served.is_empty() || served.iter().any(|model| model.id.as_str() == *id))
        });
        if let Some(model) = last_used {
            return Ok(model.to_owned());
        }
        model_catalogue::newest(&served).with_context(|| {
            format!(
                "No {} model is chosen and its model list has not loaded. \
                 Pass --model{}",
                selection.display_name(),
                selection
                    .env_prefix()
                    .map(|prefix| format!(" or set {prefix}MODEL"))
                    .unwrap_or_default()
            )
        })
    }

    fn read_env_file(&self) -> Result<ProviderEnvFile> {
        match self.provider().env_prefix() {
            Some(prefix) => {
                let mut env = match &self.env_snapshot {
                    Some(env) => env.clone(),
                    None => read_provider_env_file(self.env_file.as_deref(), prefix)?,
                };
                if let Some(key) = &self.api_key {
                    env.api_key = Some(key.clone());
                }
                Ok(env)
            }
            None => Ok(ProviderEnvFile::default()),
        }
    }

    fn models(&self, env: &ProviderEnvFile) -> Result<Vec<String>> {
        let selection = self.provider();
        let model = self
            .model
            .clone()
            .or_else(|| env.model.clone())
            .or_else(|| {
                selection
                    .env_prefix()
                    .and_then(|prefix| std::env::var(format!("{prefix}MODEL")).ok())
            });
        let model = match model {
            Some(model) => model,
            None => self.default_model(env)?,
        };
        let provider = selection.model_namespace();
        let mut models = Vec::new();
        for model in std::iter::once(model).chain(self.allow_model.iter().cloned()) {
            let model = if selection == ProviderArg::OpenRouter && !model.starts_with("openrouter/")
            {
                format!("openrouter/{model}")
            } else {
                namespaced_model(provider, model)
            };
            anyhow::ensure!(
                model
                    .split_once('/')
                    .is_some_and(|(namespace, id)| namespace == provider
                        && !id.is_empty()
                        && !id.chars().any(|ch| ch.is_whitespace() || ch.is_control())
                        && (selection != ProviderArg::OpenRouter
                            || id.split_once('/').is_some_and(|(vendor, name)| {
                                !vendor.is_empty() && !name.is_empty() && !name.contains('/')
                            }))),
                "invalid model alias for the selected provider"
            );
            if !models.contains(&model) {
                models.push(model);
            }
        }
        Ok(models)
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum OutputFormat {
    Human,
    Jsonl,
    StreamJsonl,
}

pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    let launch = match cli.command {
        None if launcher::interactive() => launcher::choose(false)?,
        None => return print_help(),
        Some(Command::Launcher) => launcher::choose(true)?,
        command => command,
    };
    let Some(command) = launch else {
        return Ok(());
    };
    match command {
        Command::Tui(args) => tui::run(args).await,
        Command::Mcp(args) => mcp::run(args).await,
        Command::Launcher => print_help(),
        Command::Doctor(args) => doctor(args).await,
        Command::Run(args) => run_prompt(args).await,
        Command::Decide(args) => decide(args).await,
        Command::Acp(options) => {
            crate::acp::run(options.with_user_directories().with_host_mcp()?).await
        }
        Command::Auth(args) => auth::run(args).await,
        Command::Session(args) => inspect_session(args).await,
        Command::Models(args) => models::run(args).await,
        Command::RefreshModelCache(options) => model_catalogue::refresh_cache(options).await,
        Command::CodeCell => Ok(snout::server::serve_code_cell().await?),
        Command::Tools(args) => list_tools(args),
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

fn print_help() -> Result<()> {
    Cli::command().print_help()?;
    writeln!(io::stdout())?;
    Ok(())
}

async fn decide(args: DecisionArgs) -> Result<()> {
    let request: DecisionRequest = if args.request == Path::new("-") {
        serde_json::from_reader(io::stdin().lock())?
    } else {
        let input = fs::File::open(&args.request).context("open decision request file")?;
        serde_json::from_reader(io::BufReader::new(input))?
    };
    let (alias, _) = request
        .model
        .as_str()
        .split_once('/')
        .context("decision model must be a provider-qualified alias")?;
    let (prefix, format, endpoint) = match alias {
        "gemini" => ("GEMINI_", DecisionFormat::Gemini, None),
        "openai" => ("OPENAI_", DecisionFormat::OpenAi, None),
        "openrouter" => (
            "OPENROUTER_",
            DecisionFormat::OpenRouter,
            Some("https://openrouter.ai/api/alpha/decisions"),
        ),
        "vercel" => (
            "AI_GATEWAY_",
            DecisionFormat::OpenAi,
            Some("https://ai-gateway.vercel.sh/v1/decisions"),
        ),
        _ => bail!("decision model provider must be gemini, openai, openrouter, or vercel"),
    };
    let key_name = format!("{prefix}API_KEY");
    let file = read_provider_env_file(args.env_file.as_deref(), prefix)?;
    let provided = file.file_key().cloned().or_else(|| {
        std::env::var(&key_name)
            .ok()
            .and_then(|key| nonblank_key(SecretString::new(key)))
    });
    let saved_scope = || {
        let selection = ProviderArg::value_variants()
            .iter()
            .copied()
            .find(|provider| provider.model_namespace() == alias)?;
        auth::Scope::new(selection, selection.default_base_url()?)
    };
    let api_key = match provided {
        Some(key) => Some(key),
        None if args.endpoint.is_none() => saved_scope()
            .map(|scope| scope.load())
            .transpose()?
            .flatten(),
        None => None,
    }
    .with_context(|| {
        format!("{key_name} is not set and no key is available for this decision endpoint")
    })?;
    let mut provider = if format == DecisionFormat::Gemini {
        OpenAiProvider::gemini(api_key.expose())
    } else {
        OpenAiProvider::new(alias, api_key.expose())
    };
    if let Some(endpoint) = args.endpoint.as_deref().or(endpoint) {
        provider = provider.with_decisions_endpoint(endpoint, format);
    }
    let runtime = Snout::builder()
        .provider(provider)
        .credentials(Arc::new(UseConfiguredCredential))
        .build()?;
    let decision = runtime.ai().decide(request).await?;
    println!("{}", serde_json::to_string_pretty(&decision)?);
    Ok(())
}

fn model_entries(options: &ProviderOptions) -> Result<Vec<serde_json::Value>> {
    let env = options.read_env_file()?;
    let registry = model_catalogue::registry(options, &env);
    Ok(options
        .models(&env)?
        .into_iter()
        .enumerate()
        .map(|(index, id)| models::entry(&registry, &id, index == 0))
        .collect())
}

fn list_tools(args: ToolsArgs) -> Result<()> {
    let root = canonical_workspace(&args.path)?;
    let session_tools = [snout::server::CODE_MODE_TOOL_ID.to_owned()];
    let specs: Vec<_> = builtin_tool_specs()
        .into_iter()
        .filter(|spec| {
            resolve_tool_ids_with_extra(std::slice::from_ref(&spec.descriptor.id), &session_tools)
                .is_ok()
        })
        .collect();
    let policy = PolicyEvaluator::new(load_project_config(&root)?.policy, specs.iter().cloned());
    let allowlist = resolve_tool_ids_with_extra(&args.options.tools, &session_tools)
        .map_err(anyhow::Error::msg)?;
    let enabled = profile_tools(
        &allowlist,
        args.options.tool_profile.unwrap_or_default(),
        &policy,
    );
    let tools: Vec<_> = specs
        .into_iter()
        .map(|spec| {
            serde_json::json!({
                "id":spec.descriptor.id,
                "description":spec.descriptor.description,
                "class":spec.class,
                "policy":policy.effective_mode(&spec),
                "enabled":enabled.contains(&spec.descriptor.id),
            })
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&tools)?);
    Ok(())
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
            let (identity, configuration) = host
                .open_local_configured(thread_id, Some(&project_id))
                .await?
                .context("session not found in this workspace")?;
            if matches!(&args.command, SessionCommand::Show { .. }) {
                let mut record = serde_json::to_value(identity)?;
                if let Some(config) = configuration {
                    record["configuration"] = serde_json::to_value(config)?;
                }
                record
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
    println!("snout doctor");
    println!("  root: {}", project.root.display());
    println!("  AGENTS.md: {}", yes_no(project.agents_md.is_some()));
    println!(
        "  .agenkitty/instructions.md: {}",
        yes_no(project.snout_instructions.is_some())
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
                .filter(|d| d.severity == snout_skills::Severity::Error)
                .count();
            println!("  skills: {} loaded, {} error(s)", catalog.len(), errors);
        }
        Ok(_) => println!("  skills: disabled"),
        Err(err) => println!("  config: INVALID — {err:#}"),
    }
    Ok(())
}

impl SessionOptions {
    /// Keeps this user's list of session stores, for the TUI, ACP and
    /// `snout run`. Tests build options without it, so they never touch the
    /// user's config.
    fn with_user_directories(mut self) -> Self {
        self.session_stores = preferences::config_directory()
            .map(|directory| directory.join(crate::sessions::stores::FILE));
        self.plan_worktrees =
            preferences::data_directory().map(|directory| directory.join("worktrees"));
        self.plan_trust =
            preferences::data_directory().map(|directory| directory.join("plan-trust.json"));
        self.recipe_trust =
            preferences::data_directory().map(|directory| directory.join("recipe-trust.json"));
        if let Some(directory) = preferences::data_directory() {
            self.ships.kept_in(directory.join("ships"));
        }
        self.machines_file =
            preferences::config_directory().map(|directory| directory.join("machines.toml"));
        // The edge of the program: `ssh` gets these variables and no others.
        #[cfg(unix)]
        {
            use crate::machines::{LOCAL_SSH_ENV, SystemSshRunner};
            let env = LOCAL_SSH_ENV
                .iter()
                .filter_map(|name| std::env::var_os(name).map(|value| ((*name).to_owned(), value)));
            let ssh = SystemSshRunner::new("ssh", env);
            self.machines = self
                .machines_file
                .clone()
                .map(|registry| crate::plan::run::PlanMachines::new(registry, ssh));
        }
        self
    }

    fn with_host_mcp(self) -> Result<Self> {
        #[cfg(unix)]
        if let Some(path) = &self.mcp_config {
            return Ok(Self {
                mcp_servers: crate::tools::mcp::native::load(path)?.into(),
                ..self
            });
        }
        Ok(self)
    }

    #[cfg(test)]
    pub(crate) fn with_model_registry(
        mut self,
        registry: Arc<snout::server::ModelRegistry>,
    ) -> Self {
        self.provider.registry = Some(registry);
        self
    }

    pub(crate) async fn initialize_model_registry(&mut self) {
        model_catalogue::initialize(&mut self.provider).await;
    }

    pub(crate) fn accepts_image_prompts(&self) -> bool {
        self.provider
            .read_env_file()
            .and_then(|env| self.provider.models(&env))
            .is_ok_and(|models| {
                models.iter().any(|model| {
                    self.provider
                        .registry
                        .as_ref()
                        .is_some_and(|registry| model_accepts_images(registry, model) == Some(true))
                })
            })
    }
    pub(crate) fn session_host(&self, workspace: &Path) -> Result<Option<SessionHost>> {
        session_host(workspace, self.session_root.as_deref())
    }

    /// The workspace's own session store, then every other store on the
    /// user's list, each once. A listed store that cannot be opened is left
    /// out rather than failing the rest.
    pub(crate) fn usage_hosts(&self, workspace: &Path) -> Result<Vec<SessionHost>> {
        let own = resolve_session_root(workspace, self.session_root.as_deref()).join("metadata");
        let mut roots = Vec::new();
        let mut hosts = Vec::new();
        if own.try_exists()? {
            let store = LocalJsonlSessionMetadataStore::open(&own)?;
            roots.push(store.root().to_path_buf());
            hosts.push(SessionHost::new(Arc::new(store)));
        }
        let listed = self
            .session_stores
            .as_deref()
            .map(crate::sessions::stores::known)
            .unwrap_or_default();
        for root in listed {
            if roots.contains(&root) {
                continue;
            }
            if let Ok(store) = LocalJsonlSessionMetadataStore::open(&root) {
                roots.push(store.root().to_path_buf());
                hosts.push(SessionHost::new(Arc::new(store)));
            }
        }
        Ok(hosts)
    }

    /// Where the workspace's session transcripts are kept.
    pub(crate) fn plan_drafts(&self) -> &crate::plan::PlanDrafts {
        &self.plan_drafts
    }

    /// The machines this user added, for plans.
    pub(crate) fn plan_machines(&self) -> Option<&crate::plan::run::PlanMachines> {
        self.machines.as_ref()
    }

    /// Where Snout keeps plans' worktrees, when it has a folder of its own.
    pub(crate) fn plan_worktrees(&self) -> Option<&Path> {
        self.plan_worktrees.as_deref()
    }

    /// The plans this user trusts, when Snout has a folder of its own for it.
    pub(crate) fn plan_trust(&self) -> Option<crate::plan::PlanTrust> {
        self.plan_trust.clone().map(crate::plan::PlanTrust::new)
    }

    /// The recipes this user trusts, when Snout has a folder of its own for it.
    pub(crate) fn recipe_trust(&self) -> Option<crate::recipes::RecipeTrust> {
        self.recipe_trust
            .clone()
            .map(crate::recipes::RecipeTrust::new)
    }

    /// The plan drafts saved for `workspace`, beside its sessions.
    pub(crate) fn plan_draft_store(&self, workspace: &Path) -> crate::plan::DraftStore {
        crate::plan::DraftStore::new(crate::plan::draft_dir(&resolve_session_root(
            workspace,
            self.session_root.as_deref(),
        )))
        .with_trust(self.plan_trust())
    }

    pub(crate) fn plan_runs(&self) -> &crate::plan::PlanRuns {
        &self.plan_runs
    }

    /// Snout's own agents for work beside a session of `workspace`.
    fn agents(&self, workspace: &Path) -> Arc<dyn snout_run::AgentHarness> {
        let mut options = self.clone();
        options.session_root = Some(resolve_session_root(
            workspace,
            self.session_root.as_deref(),
        ));
        options.interactive_tools = true;
        Arc::new(crate::plan::run::SnoutHarness::new(Arc::new(PlanRunners(
            options,
        ))))
    }

    /// What a plan run in `workspace` runs with: Snout's own agents, with the
    /// session's provider and tools rooted at each worktree and threads
    /// saved with the workspace's sessions, and Snout's command sandbox.
    pub(crate) fn plan_host(
        &self,
        workspace: &Path,
        watcher: Arc<dyn crate::plan::run::RunWatcher>,
    ) -> crate::plan::run::RunHost {
        crate::plan::run::RunHost {
            harness: self.agents(workspace),
            checker: Arc::new(crate::plan::run::SandboxChecker),
            watcher,
            workspaces: Arc::new(crate::plan::run::GitWorktrees::new(
                self.plan_worktrees.clone(),
            )),
            trust: self.plan_trust(),
            machines: self.machines.clone(),
        }
    }

    pub(crate) fn ships(&self) -> &crate::shipping::Ships {
        &self.ships
    }

    /// What a ship of `workspace` works with: Snout's own agents, as a plan's.
    pub(crate) fn ship_host(&self, workspace: &Path) -> Result<crate::shipping::ShipHost> {
        let config = load_project_config(workspace)?.ship;
        Ok(crate::shipping::ShipHost {
            harness: self.agents(workspace),
            checker: Arc::new(crate::plan::run::SandboxChecker),
            gh: crate::shipping::Gh::from_environment(),
            reviewer: config.reviewer,
            check_every: config.check_every,
            limit: config.limit,
        })
    }

    pub(crate) fn thread_root(&self, workspace: &Path) -> PathBuf {
        resolve_session_root(workspace, self.session_root.as_deref()).join("threads")
    }

    pub(crate) fn supports_mcp_http(&self) -> bool {
        #[cfg(unix)]
        {
            self.mcp_config.is_some()
        }
        #[cfg(not(unix))]
        false
    }

    pub(crate) async fn prepare(
        &self,
        path: &Path,
        client_mcp: &[serde_json::Value],
    ) -> Result<(FrameworkRunner, AgentRunOptions)> {
        #[cfg(unix)]
        let mcp_servers = crate::tools::mcp::native::select(&self.mcp_servers, client_mcp)
            .ok_or(McpServerNotAllowed)?;
        #[cfg(not(unix))]
        if !client_mcp.is_empty() {
            return Err(McpServerNotAllowed.into());
        }
        let project = ProjectContext::discover(path)
            .with_context(|| format!("discover project at `{}`", path.display()))?;
        // Read the base prompt before the runner is built so an unreadable
        // instructions file fails fast, before any session-root directories are
        // created on disk.
        let base_system = project.system_prompt()?;
        let mut provider = self.provider.clone();
        model_catalogue::initialize_short(&mut provider).await;
        let provider_env = provider.read_env_file()?;
        let registry = model_catalogue::registry(&provider, &provider_env);
        let models = provider.models(&provider_env)?;
        let model = models[0].clone();
        let session_root = resolve_session_root(&project.root, self.session_root.as_deref());
        let selection = self.provider.provider();
        let (builder, web) = {
            let web = web_tools::provider_tools(
                selection,
                &provider_env,
                &model,
                &self.tool_options.tools,
                load_project_config(&project.root)?.web,
                &registry,
            )?;
            let builder = match selection {
                ProviderArg::Mock => mock_builder(),
                ProviderArg::Qwen => qwen_provider(model.clone(), provider_env)?,
                ProviderArg::Anthropic => anthropic_provider(model.clone(), provider_env)?,
                ProviderArg::Gemini
                | ProviderArg::OpenAi
                | ProviderArg::OpenRouter
                | ProviderArg::Compatible => {
                    compatible_provider(selection, model.clone(), provider_env)?
                }
            };
            web.install(builder)
        };
        let builder = builder.model_registry(registry.clone());
        let builder = if self.no_code_mode {
            builder
        } else {
            // Each cell runs in a process of this same binary.
            let program = std::env::current_exe().context("find the Snout binary for Code Mode")?;
            builder.tool(snout::server::CodeModeTool::new(
                snout::server::CodeCellHost::new(program, [CODE_CELL_COMMAND]),
            ))
        };
        #[cfg(unix)]
        let builder = match &self.machine {
            Some(machine) => {
                builder.tool(crate::tools::process::MachineRunTool::new(machine.clone()))
            }
            None => builder,
        };
        let builder = builder.tool(crate::tools::ShipTool::new(
            &project.root,
            crate::shipping::Gh::from_environment(),
            self.ships.clone(),
        ));
        let build_local = |builder| {
            FrameworkRunner::from_builder_with_repo_tools_and_session_root(
                builder,
                &project.root,
                &session_root,
            )
        };
        #[cfg(unix)]
        let (runner, mut imported) = if mcp_servers.is_empty() {
            (build_local(builder)?, Vec::new())
        } else {
            use crate::tools::mcp::{MCP_SERVERS_TOOL_ID, MCP_TOOLS_TOOL_ID};
            let runner = FrameworkRunner::with_native_mcp(
                builder,
                &project.root,
                &session_root,
                mcp_servers,
            )
            .await?;
            let mut imported = runner.mcp_tool_ids();
            imported.extend([MCP_SERVERS_TOOL_ID.to_owned(), MCP_TOOLS_TOOL_ID.to_owned()]);
            (runner, imported)
        };
        #[cfg(not(unix))]
        let (runner, mut imported) = (build_local(builder)?, Vec::new());
        // Usage across workspaces finds this store through the user's list.
        // A session runs without it, so a list that cannot be written only
        // leaves this store out of that view.
        if let Some(list) = &self.session_stores
            && let Err(error) =
                crate::sessions::stores::remember(list, &session_root.join("metadata"))
        {
            tracing::warn!(%error, "could not add this session store to the user's list");
        }
        imported.extend(web);
        if !self.no_code_mode {
            imported.push(snout::server::CODE_MODE_TOOL_ID.to_owned());
        }
        let mut tool_ids = resolve_tool_ids_with_extra(&self.tool_options.tools, &imported)
            .map_err(anyhow::Error::msg)?;
        if self.interactive_tools && self.tool_options.tools.is_empty() {
            tool_ids.extend(
                [
                    crate::tools::FS_WRITE_TOOL_ID,
                    crate::tools::FS_APPEND_TOOL_ID,
                    crate::tools::FS_MKDIR_TOOL_ID,
                    crate::tools::PATCH_PREVIEW_TOOL_ID,
                    crate::tools::PATCH_APPLY_TOOL_ID,
                ]
                .map(str::to_owned),
            );
            #[cfg(unix)]
            tool_ids.extend(
                [
                    crate::tools::PROCESS_RUN_TOOL_ID,
                    snout_agent::recipes::TEST_TOOL,
                    snout_agent::ship::SHIP_TOOL,
                ]
                .map(str::to_owned),
            );
        }
        #[cfg(unix)]
        if self.machine.is_some() {
            tool_ids.push(crate::tools::process::MACHINE_RUN_TOOL_ID.to_owned());
        }
        let runner = runner.with_session_settings(SessionSettings {
            machines: self.machines_file.clone(),
            workspace: project.root,
            models,
            registry,
            default_effort: self.effort,
            thought_summaries: self.thought_summaries && selection == ProviderArg::Gemini,
            default_profile: self.tool_options.tool_profile.unwrap_or_default(),
            overrides: ConfigChange::default(),
            recipe_trust: self.recipe_trust(),
        });
        Ok((
            runner,
            AgentRunOptions {
                agent_id: self.agent_id.clone(),
                model,
                system: base_system,
                prompt: String::new(),
                thread_id: None,
                max_steps_per_turn: 0,
                tool_ids,
            },
        ))
    }
}

/// Runners for a plan's workers: the session's options, prepared at each
/// worktree.
struct PlanRunners(SessionOptions);

impl crate::plan::run::Runners for PlanRunners {
    fn runner<'a>(
        &'a self,
        root: &'a Path,
        machine: Option<Arc<dyn snout_run::MachineFolder>>,
    ) -> futures::future::BoxFuture<'a, Result<(FrameworkRunner, AgentRunOptions)>> {
        Box::pin(async move {
            let mut options = self.0.clone();
            options.machine = machine;
            options.prepare(root, &[]).await
        })
    }
}

async fn run_prompt(args: RunArgs) -> Result<()> {
    let mut session = args.session.with_user_directories().with_host_mcp()?;
    // Edits and commands as in the TUI. Their Ask-gated calls still need
    // `--yes` or a terminal to answer them, and fail closed otherwise.
    session.interactive_tools = true;
    if let Some(account) = &args.account {
        session.provider = tui::saved_account_options(&session.provider, account)?;
    }
    let (runner, mut options) = session.prepare(&args.path, &[]).await?;
    let runner = runner.with_configuration_overrides(ConfigChange {
        model: session
            .provider
            .model
            .as_ref()
            .map(|_| options.model.clone()),
        effort: session.effort,
        profile: session.tool_options.tool_profile,
        goal: None,
        planning: None,
    });
    let mut context = PromptContent::default();
    context.text(args.prompt);
    if !args.file.is_empty() || !args.image.is_empty() {
        let root = runner.attachment_root()?;
        for file in args.file {
            context.file(root, &file)?;
        }
        for image in args.image {
            context.image_file(root, &image)?;
        }
    }
    let content = context.finish();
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
    // Plain output and the JSON stream are written while the turn runs; only
    // `jsonl` waits for the whole report.
    let live = match args.format {
        OutputFormat::Human => Some(Live::Human(Box::default())),
        OutputFormat::StreamJsonl => Some(Live::Jsonl),
        OutputFormat::Jsonl => None,
    };
    if let Some(live) = live {
        let result = stream_prompt(&runner, options, content, live).await;
        runner.close_tools().await;
        return result;
    }
    let report = runner.run_prompt_content(options, content).await;
    runner.close_tools().await;
    let report = report?;
    for line in render_jsonl(&report.events)? {
        println!("{line}");
    }

    if report.failed() {
        bail!("agent run failed");
    }
    Ok(())
}

/// How `snout run` writes a turn while it runs.
enum Live {
    /// Each event as one JSON line on stdout.
    Jsonl,
    /// The answer on stdout and what the agent does on stderr.
    Human(Box<HumanStream>),
}

async fn stream_prompt(
    runner: &FrameworkRunner,
    mut options: AgentRunOptions,
    content: Content,
    mut live: Live,
) -> Result<()> {
    let thread_id = match options.thread_id.take() {
        Some(id) => id,
        None => {
            if has_images(&content)
                && model_accepts_images(runner.model_registry(), &options.model) == Some(false)
            {
                return Err(UnsupportedImageModel.into());
            }
            runner.create_session(&options).await?
        }
    };
    options.thread_id = Some(thread_id.clone());
    let mut run = runner.start_prompt_content(options, content);
    let mut redactor =
        AgentEventRedactor::new(Redactor::new().secret_classifier(snout_agent::looks_like_secret));
    while let Some(event) = run.next_event().await {
        let Some(wire) = redactor.redact(&event) else {
            continue;
        };
        match &mut live {
            Live::Jsonl => {
                if matches!(event, AgentEvent::Started) {
                    write_jsonl(
                        &serde_json::json!({"event": "session_opened", "thread_id": thread_id}),
                    )?;
                }
                write_jsonl(&wire)?;
            }
            Live::Human(stream) => {
                stream.write(&mut io::stdout().lock(), &mut io::stderr().lock(), &wire)?;
            }
        }
    }
    if let Live::Human(stream) = &mut live {
        stream.finish(
            &mut io::stdout().lock(),
            &mut io::stderr().lock(),
            &thread_id,
        )?;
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

fn qwen_provider(model: String, env_file: ProviderEnvFile) -> Result<SnoutBuilder> {
    let api_key = env_file.key(ProviderArg::Qwen)?;
    let base_url = ProviderArg::Qwen
        .configured_base_url(&env_file)
        .context("QWEN_BASE_URL is not set")?;
    Ok(qwen_builder(QwenProviderConfig {
        api_key,
        base_url,
        default_model: model,
    })
    .credentials(Arc::new(UseConfiguredCredential)))
}

fn anthropic_provider(model: String, env_file: ProviderEnvFile) -> Result<SnoutBuilder> {
    let api_key = env_file.key(ProviderArg::Anthropic)?;
    let mut provider = AnthropicProvider::new("anthropic", api_key.expose());
    let base_url = ProviderArg::Anthropic
        .configured_base_url(&env_file)
        .unwrap_or_else(|| snout_anthropic::DEFAULT_BASE_URL.to_owned());
    if let Some(file) = model_catalogue::learned_path(&base_url) {
        provider = provider.with_learned_file(file);
    }
    provider = provider.with_base_url(base_url);
    Ok(Snout::builder()
        .provider(provider)
        .credentials(Arc::new(UseConfiguredCredential))
        .default_model(ModelRef::new(model)))
}

fn compatible_provider(
    selection: ProviderArg,
    model: String,
    env_file: ProviderEnvFile,
) -> Result<SnoutBuilder> {
    let api_key = env_file.key(selection)?;
    let mut provider = match selection {
        ProviderArg::Gemini => OpenAiProvider::gemini(api_key.expose()),
        ProviderArg::OpenAi => OpenAiProvider::new("openai", api_key.expose())
            .with_max_tokens_param(MaxTokensParam::MaxCompletionTokens),
        ProviderArg::OpenRouter => OpenAiProvider::new("openrouter", api_key.expose())
            .with_base_url(model_catalogue::OPENROUTER_BASE_URL),
        ProviderArg::Compatible => {
            let base_url = selection
                .configured_base_url(&env_file)
                .context("OPENAI_COMPATIBLE_BASE_URL is not set")?;
            OpenAiProvider::new("compatible", api_key.expose()).with_base_url(base_url)
        }
        _ => bail!("The selected provider is not a Chat Completions preset"),
    };
    if let Some(base_url) = selection.configured_base_url(&env_file) {
        provider = provider.with_base_url(base_url);
    }
    Ok(Snout::builder()
        .provider(provider)
        .credentials(Arc::new(UseConfiguredCredential))
        .default_model(ModelRef::new(model)))
}

// The CLI resolved provider credentials before constructing the adapter.
struct UseConfiguredCredential;

impl ProviderCredentials for UseConfiguredCredential {
    fn resolve<'a>(
        &'a self,
        _provider: &'a str,
        _principal: &'a Principal,
    ) -> BoxFuture<'a, SnoutResult<Option<ProviderCredential>>> {
        Box::pin(async { Ok(None) })
    }
}

fn namespaced_model(provider: &str, model: String) -> String {
    if model.contains('/') {
        model
    } else {
        format!("{provider}/{model}")
    }
}

#[derive(Clone, Default)]
struct ProviderEnvFile {
    api_key: Option<SecretString>,
    base_url: Option<String>,
    model: Option<String>,
    /// An account added in the terminal: only its own key is used, never the
    /// provider's environment variable or the key saved for its endpoint.
    isolated: bool,
}

impl std::fmt::Debug for ProviderEnvFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderEnvFile").finish_non_exhaustive()
    }
}

impl ProviderEnvFile {
    fn file_key(&self) -> Option<&SecretString> {
        self.api_key
            .as_ref()
            .filter(|key| !key.expose().trim().is_empty())
    }

    fn key(&self, provider: ProviderArg) -> Result<SecretString> {
        if let Some(key) = self.file_key() {
            return Ok(key.clone());
        }
        if self.isolated {
            ensure!(
                provider.key_optional(),
                "No key is saved for this account. Add one in /accounts."
            );
            return Ok(SecretString::new(String::new()));
        }
        if let Some(key) = provider.environment_key() {
            return Ok(key);
        }
        let saved = auth::Scope::configured(provider, self)
            .map(|scope| scope.load())
            .transpose()?
            .flatten();
        if saved.is_none() && provider.key_optional() {
            return Ok(SecretString::new(String::new()));
        }
        saved.with_context(|| {
            format!(
                "{} is not set and no key is saved for this provider endpoint",
                provider.key_variable().as_deref().unwrap_or("API key")
            )
        })
    }
}

fn nonblank_key(key: SecretString) -> Option<SecretString> {
    (!key.expose().trim().is_empty()).then_some(key)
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
    use super::{
        ProviderArg, ProviderOptions, namespaced_model, parse_provider_env_file,
        resolve_session_root,
    };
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
        let mut provider = ProviderOptions {
            registry: None,
            no_models_dev: false,
            models_url: None,
            provider_limits: false,
            model_prices: None,
            provider: Some(ProviderArg::Qwen),
            model: None,
            env_file: None,
            allow_model: Vec::new(),
            api_key: None,
            env_snapshot: None,
        };
        assert_eq!(provider.models(&env).unwrap(), ["qwen/qwen-max"]);
        provider.model = Some("qwen-turbo".to_owned());
        assert_eq!(provider.models(&env).unwrap(), ["qwen/qwen-turbo"]);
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
            resolve_session_root(project, Some(Path::new("/tmp/snout-sessions"))),
            Path::new("/tmp/snout-sessions")
        );
    }
}
