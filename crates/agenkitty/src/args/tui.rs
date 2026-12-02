use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use agk_tui::{Account, AccountAccess};
use anyhow::{Result, ensure};
use clap::{Args, ValueEnum};
use tokio::io::{BufReader, duplex, split};
use tokio::task::JoinSet;

use super::{ProviderArg, ProviderOptions, SessionOptions, canonical_workspace};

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
    let providers = ProviderArg::value_variants();
    let initial_account = providers
        .iter()
        .position(|provider| *provider == options.provider.provider);
    let Some(initial_account) = initial_account else {
        anyhow::bail!("Invalid terminal provider");
    };
    let providers = providers
        .iter()
        .copied()
        .map(|provider| provider_options(&options.provider, provider))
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
            if session.provider.provider == ProviderArg::Qwen {
                ensure!(
                    session.provider.read_env_file()?.base_url.is_some()
                        || std::env::var_os("QWEN_BASE_URL").is_some_and(|url| !url.is_empty()),
                    "Set QWEN_BASE_URL to use Qwen"
                );
            }
            let (terminal, server) = duplex(64 * 1024);
            let (reader, writer) = split(server);
            let mut tasks = tasks.borrow_mut();
            while tasks.try_join_next().is_some() {}
            tasks.spawn(async move {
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
    if options.provider != provider {
        options.provider = provider;
        options.model = None;
        options.allow_model.clear();
    }
    options
}

fn account(options: &ProviderOptions) -> Result<Account> {
    let env = options.read_env_file()?;
    let models = options.models(&env)?;
    let key_variable = options
        .provider
        .env_prefix()
        .map(|prefix| format!("{prefix}API_KEY"));
    let access = match &key_variable {
        None => AccountAccess::NoKeyRequired,
        Some(variable)
            if env.api_key.is_some()
                || std::env::var_os(variable).is_some_and(|key| !key.is_empty()) =>
        {
            AccountAccess::Configured
        }
        Some(_) => AccountAccess::MissingKey,
    };
    let name = match options.provider {
        ProviderArg::Mock => "Mock",
        ProviderArg::Qwen => "Qwen",
        ProviderArg::Anthropic => "Anthropic",
        ProviderArg::Gemini => "Gemini",
    };
    Ok(Account {
        name: name.to_owned(),
        access,
        key_variable,
        models,
    })
}
