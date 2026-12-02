use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use agk_tui::{Account, AccountAccess};
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use tokio::io::{BufReader, duplex, split};
use tokio::task::JoinSet;

use super::{ProviderArg, ProviderOptions, SessionOptions, canonical_workspace, model_catalogue};

#[derive(Debug, Args)]
pub(super) struct TuiArgs {
    /// Workspace directory.
    #[arg(long, default_value = ".")]
    path: PathBuf,
    /// Open and replay a durable session.
    #[arg(long)]
    thread_id: Option<String>,
    #[command(flatten)]
    options: SessionOptions,
}

pub(super) async fn run(args: TuiArgs) -> Result<()> {
    let workspace = canonical_workspace(&args.path)?;
    let options = args.options.with_host_mcp()?;
    let mut template = options.provider.clone();
    let explicit_models = !template.allow_model.is_empty();
    if template.provider.is_none() {
        if let Some(thread) = args.thread_id.as_deref() {
            let host = options
                .session_host(&workspace)?
                .context("Session not found in this workspace")?;
            let (identity, config) = host
                .open_local_configured(thread, workspace.to_str())
                .await?
                .context("Session not found in this workspace")?;
            let model = config.map_or(identity.model, |config| config.model);
            template.provider =
                Some(provider_for_model(&model).context("Session provider is unavailable")?);
            if !explicit_models && template.model.is_none() {
                template.allow_model.push(model);
            }
        } else {
            template.provider = Some(available_provider(&template)?);
        }
    }
    let providers = ProviderArg::value_variants();
    let initial_account = providers
        .iter()
        .position(|provider| *provider == template.provider());
    let Some(initial_account) = initial_account else {
        anyhow::bail!("Invalid terminal provider");
    };
    let providers = providers
        .iter()
        .copied()
        .map(|provider| provider_options(&template, provider))
        .collect::<Vec<_>>();
    let accounts = providers.iter().map(account).collect::<Result<_>>()?;
    let tasks = RefCell::new(JoinSet::new());
    let ui = agk_tui::run(
        agk_tui::Options {
            workspace,
            thread: args.thread_id,
            accounts,
            initial_account,
        },
        |index, key| {
            let mut session = options.clone();
            session.provider = providers[index].clone();
            session.provider.api_key = key;
            let discover = !explicit_models || session.provider.provider() != template.provider();
            if session.provider.provider() == ProviderArg::Qwen {
                ensure!(
                    ProviderArg::Qwen
                        .configured_base_url(&session.provider.read_env_file()?)
                        .is_some(),
                    "Set QWEN_BASE_URL to use Qwen"
                );
            }
            let (terminal, server) = duplex(64 * 1024);
            let (reader, writer) = split(server);
            let mut tasks = tasks.borrow_mut();
            while tasks.try_join_next().is_some() {}
            tasks.spawn(async move {
                if discover {
                    model_catalogue::discover(&mut session.provider).await;
                }
                // The ACP client reports connection errors to the terminal.
                let _ = crate::acp::run_stream(BufReader::new(reader), writer, session).await;
            });
            Ok(terminal)
        },
    )
    .await;

    let mut tasks = tasks.into_inner();
    let _ = tokio::time::timeout(Duration::from_secs(11), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    ui
}

fn provider_options(template: &ProviderOptions, provider: ProviderArg) -> ProviderOptions {
    let mut options = template.clone();
    if options.provider() != provider {
        options.provider = Some(provider);
        options.model = None;
        options.allow_model.clear();
    }
    options
}

fn provider_for_model(model: &str) -> Option<ProviderArg> {
    let (namespace, _) = model.split_once('/')?;
    ProviderArg::value_variants()
        .iter()
        .copied()
        .find(|provider| provider.model_namespace() == namespace)
}

fn available_provider(template: &ProviderOptions) -> Result<ProviderArg> {
    if let Some(provider) = template.model.as_deref().and_then(provider_for_model) {
        return Ok(provider);
    }
    for provider in [
        ProviderArg::OpenAi,
        ProviderArg::Anthropic,
        ProviderArg::Gemini,
        ProviderArg::OpenRouter,
        ProviderArg::Qwen,
    ] {
        let env = provider_options(template, provider).read_env_file()?;
        if (env.file_key().is_some() || provider.environment_key().is_some())
            && (provider != ProviderArg::Qwen || provider.configured_base_url(&env).is_some())
        {
            return Ok(provider);
        }
    }
    Ok(ProviderArg::Mock)
}

fn account(options: &ProviderOptions) -> Result<Account> {
    let env = options.read_env_file()?;
    let models = options.models(&env)?;
    let provider = options.provider();
    let key_variable = provider.key_variable();
    let access = match &key_variable {
        None => AccountAccess::NoKeyRequired,
        Some(_) if env.file_key().is_some() => AccountAccess::Configured,
        Some(_) if provider.environment_key().is_some() => AccountAccess::Environment,
        Some(_) => AccountAccess::MissingKey,
    };
    let name = match provider {
        ProviderArg::Mock => "Mock",
        ProviderArg::Qwen => "Qwen",
        ProviderArg::Anthropic => "Anthropic",
        ProviderArg::Gemini => "Gemini",
        ProviderArg::OpenAi => "OpenAI",
        ProviderArg::OpenRouter => "OpenRouter",
    };
    Ok(Account {
        name: name.to_owned(),
        access,
        key_variable,
        models,
    })
}
