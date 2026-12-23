use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use snout::server::ModelRegistry;
use snout_agent::ToolProfile;
use snout_core::{ModelRef, ThinkingLevel};
use snout_primitives::sha256_hex;
use snout_tui::{Account, AccountAccess};
use tokio::io::{BufReader, duplex, split};
use tokio::task::JoinSet;

use super::{
    ProviderArg, ProviderEnvFile, ProviderOptions, SessionOptions, accounts_file, auth,
    canonical_workspace, model_catalogue, preferences,
};

mod accounts;
mod machines;

use crate::settings::effort_levels;
pub(super) use accounts::options_for_run as saved_account_options;
use accounts::{HostAccount, Shared};

#[derive(Debug, Args)]
pub(super) struct TuiArgs {
    /// Workspace directory.
    #[arg(long, default_value = ".")]
    path: PathBuf,
    /// Open and replay a durable session.
    #[arg(long)]
    thread_id: Option<String>,
    /// Leave mouse input and text selection to the terminal emulator.
    #[arg(long)]
    no_mouse: bool,
    /// Ring the terminal bell for approvals and completed turns when unfocused.
    #[arg(long)]
    notify: bool,
    /// Start with this account from /accounts, by name.
    #[arg(long, value_name = "NAME")]
    account: Option<String>,
    #[command(flatten)]
    options: SessionOptions,
}

pub(super) async fn run(args: TuiArgs) -> Result<()> {
    let workspace = canonical_workspace(&args.path)?;
    let config_root = preferences::config_directory();
    let theme_file = config_root.as_ref().map(|root| root.join("theme.json"));
    let theme = preferences::load_theme(theme_file.as_deref());
    let save_theme = |theme: snout_tui::Theme| {
        if let Some(path) = &theme_file {
            preferences::save(path, &serde_json::to_vec(&theme)?)?;
        }
        Ok(())
    };
    let side_pane_file = config_root
        .as_ref()
        .map(|root| root.join("aside-width.json"));
    let side_pane_share = side_pane_file
        .as_ref()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<f64>(&bytes).ok())
        .filter(|share| share.is_finite() && *share > 0.0 && *share < 1.0);
    let save_side_pane_share = |share: f64| {
        if let Some(path) = &side_pane_file {
            preferences::save(path, &serde_json::to_vec(&share)?)?;
        }
        Ok(())
    };
    let status_line_file = config_root
        .as_ref()
        .map(|root| root.join("status-line.json"));
    let save_status_line = |fields: &[snout_tui::StatusField]| {
        if let Some(path) = &status_line_file {
            preferences::save(path, &serde_json::to_vec(fields)?)?;
        }
        Ok(())
    };
    let model_history_file = config_root
        .as_ref()
        .map(|root| root.join("model-history.json"));
    let command_history_file = config_root
        .as_ref()
        .map(|root| root.join("command-history.json"));
    let record_command = |name: &str| {
        if let Some(path) = &command_history_file {
            preferences::record_command(path, name)?;
        }
        Ok(())
    };
    let preference_file = config_root.as_ref().map(|root| {
        let key = sha256_hex(workspace.as_os_str().as_encoded_bytes());
        root.join("workspaces").join(format!("{key}.json"))
    });
    let prompt_history_file = preference_file
        .as_ref()
        .map(|path| path.with_extension("prompts.json"));
    let record_prompt = |prompt: &str| {
        if let Some(path) = &prompt_history_file {
            preferences::record_prompt(path, prompt)?;
        }
        Ok(())
    };
    let saved = || {
        preference_file
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<SavedSettings>(&bytes).ok())
    };
    let mut options = args.options.with_user_directories().with_host_mcp()?;
    // The mock provider is listed only when asked for by name.
    let explicit_mock = options.provider.provider == Some(ProviderArg::Mock);
    options.interactive_tools = true;
    options.thought_summaries = true;
    let mut template = options.provider.clone();
    let explicit_models = !template.allow_model.is_empty();
    // A provider or model given at launch wins over the account chosen last.
    let explicit_provider = template.provider.is_some() || template.model.is_some();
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
            let preferred = saved().and_then(|settings| provider_for_model(&settings.model));
            template.provider = Some(available_provider(&template, preferred)?);
        }
    }
    let mut providers = Vec::new();
    let mut endpoints = Vec::new();
    for provider in ProviderArg::value_variants().iter().copied() {
        let mut options = provider_options(&template, provider);
        // Use the endpoint selected on launch for both requests and keyring operations.
        let env = options.read_env_file()?;
        options.env_snapshot = Some(env.clone());
        for (endpoint, env) in endpoints_for(provider, &env) {
            let mut options = options.clone();
            options.env_snapshot = Some(env);
            providers.push(options);
            endpoints.push(endpoint);
        }
    }
    let mut initial_account =
        initial_account(&providers, template.provider()).context("Invalid terminal provider")?;
    let mut accounts = providers
        .iter()
        .zip(&endpoints)
        .map(|(options, endpoint)| {
            account(
                options,
                endpoint.clone(),
                explicit_mock || options.provider() != ProviderArg::Mock,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let mut host_accounts: Vec<HostAccount> = providers
        .into_iter()
        .map(|options| HostAccount::new(options, None))
        .collect();
    // Accounts added in /accounts come after the built-in ones.
    let accounts_path = config_root.as_ref().map(|root| root.join("accounts.toml"));
    let saved_accounts = match &accounts_path {
        Some(path) => accounts_file::load(path)?,
        None => Vec::new(),
    };
    for saved in saved_accounts {
        let Some(options) = accounts::saved_options(&template, &saved) else {
            continue;
        };
        accounts.push(accounts::saved_account(&options, &saved)?);
        host_accounts.push(HostAccount::new(options, Some(saved)));
    }
    // Start with the account chosen last in /accounts, while it can connect.
    let default_file = config_root
        .as_ref()
        .map(|root| root.join("default-account.json"));
    if !explicit_provider
        && !explicit_models
        && args.thread_id.is_none()
        && let Some(index) = default_file
            .as_deref()
            .and_then(accounts::DefaultAccount::load)
            .and_then(|default| default.position(&host_accounts))
        && accounts
            .get(index)
            .is_some_and(|account| account.listed && account.access != AccountAccess::MissingKey)
    {
        initial_account = index;
    }
    if let Some(name) = args.account.as_deref() {
        initial_account = accounts
            .iter()
            .position(|account| account.listed && account.name.eq_ignore_ascii_case(name.trim()))
            .with_context(|| format!("No account is called {name}. See /accounts"))?;
    }
    let shared: Shared = std::rc::Rc::new(RefCell::new(host_accounts));
    let store = accounts::Store {
        shared: shared.clone(),
        template: template.clone(),
        file: accounts_path,
        default_file,
    };
    // The edge of the program: the only place machines read the environment.
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from);
    let (machine_store, saved_machines, ssh_hosts) =
        machines::Store::load(config_root.as_deref(), home.as_deref());
    let machines_problem = machine_store.problem.clone();
    let ssh_env: Vec<(String, std::ffi::OsString)> = machines::ssh_env_names()
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| ((*name).to_owned(), value)))
        .collect();
    let local_machine = machines::local_machine(&workspace);
    let local_workspace = workspace.clone();
    let tasks = RefCell::new(JoinSet::new());
    let notice_file = config_root
        .as_ref()
        .map(|root| root.join("newer-model-notices.json"));
    let checked_notices = RefCell::new(BTreeMap::new());
    let model_notice = |index: usize, model: &str, choices: &[String]| {
        let path = notice_file.as_deref()?;
        let today = std::time::UNIX_EPOCH.elapsed().ok()?.as_secs() / 86_400;
        let registry = Arc::clone(shared.borrow().get(index)?.registry.lock().ok()?.as_ref()?);
        daily_model_notice(
            &registry,
            path,
            today,
            model,
            choices,
            &mut checked_notices.borrow_mut(),
        )
    };
    // `[tui] motion = "reduced"` keeps spinners still, squares steady and titles unlit.
    if crate::project::load_project_config(&workspace)
        .is_ok_and(|config| config.tui.motion == Some(snout_agent::config::Motion::Reduced))
    {
        snout_tui::reduce_motion();
    }
    let ui = snout_tui::run_with_appearance(
        snout_tui::Options {
            workspace,
            thread: args.thread_id,
            accounts,
            initial_account,
            key_file: match auth::KeyPlace::here() {
                Ok(auth::KeyPlace::File(path)) => Some(path),
                _ => None,
            },
            check_key: Some(Box::new({
                let shared = shared.clone();
                move |target, key| accounts::check(&shared, &target, key)
            })),
            providers: accounts::provider_kinds(),
            local_machine,
            machines: saved_machines,
            ssh_hosts,
            check_machine: Some(machines::system_checker(ssh_env)),
            machines_problem,
            refresh_local_machine: Some(Box::new(move || {
                machines::local_machine(&local_workspace)
            })),
        },
        |index, key| {
            let state = shared.borrow();
            let account = state.get(index).context("Unknown account")?;
            let mut session = options.clone();
            session.provider = account.options.clone();
            if let Some(saved) = &account.saved {
                // A saved account uses its own key and never the provider's variable.
                let key = key.or_else(|| account.stored_key());
                ensure!(
                    key.is_some() || session.provider.provider().key_optional(),
                    "No key is saved for {}. Press k in /accounts to add one",
                    saved.name
                );
                session.provider.api_key = key;
            } else {
                session.provider.api_key = key;
            }
            let registry = account.registry.clone();
            drop(state);
            let explicit_model = session.provider.model.is_some();
            let env = session.provider.read_env_file()?;
            let settings = saved();
            let discover = !explicit_models || session.provider.provider() != template.provider();
            match session.provider.provider() {
                ProviderArg::Qwen => ensure!(
                    ProviderArg::Qwen.configured_base_url(&env).is_some(),
                    "Choose a DashScope region in /accounts"
                ),
                ProviderArg::Compatible => ensure!(
                    ProviderArg::Compatible.configured_base_url(&env).is_some(),
                    "Add the server's base URL in /accounts"
                ),
                _ => {}
            }
            let (terminal, server) = duplex(64 * 1024);
            let (reader, writer) = split(server);
            let mut tasks = tasks.borrow_mut();
            while tasks.try_join_next().is_some() {}
            if let Ok(mut slot) = registry.lock() {
                *slot = None;
            }
            tasks.spawn(async move {
                if discover {
                    model_catalogue::discover(&mut session.provider).await;
                } else {
                    model_catalogue::initialize(&mut session.provider).await;
                }
                if let Ok(mut slot) = registry.lock() {
                    *slot = session.provider.registry.clone();
                }
                if let Some(settings) = settings {
                    let _ = settings.restore(&mut session, explicit_model);
                }
                // The ACP client reports connection errors to the terminal.
                let _ = crate::acp::run_stream(BufReader::new(reader), writer, session).await;
            });
            Ok(terminal)
        },
        |configuration| {
            if let Some(path) = &preference_file {
                let settings = SavedSettings::from_configuration(configuration)?;
                preferences::save(path, &serde_json::to_vec(&settings)?)
                    .context("Could not remember terminal settings")?;
            }
            Ok(())
        },
        |index, key| {
            let state = shared.borrow();
            let account = state.get(index).context("Unknown account")?;
            let scope = match &account.saved {
                Some(saved) => auth::Scope::account(&saved.id),
                None => auth::Scope::configured(
                    account.options.provider(),
                    &account.options.read_env_file()?,
                ),
            };
            scope
                .context("Snout cannot save a key for this provider endpoint")?
                .save(key)
                .map(drop)
        },
        model_history_file
            .as_deref()
            .map(preferences::load_model_history)
            .unwrap_or_default(),
        |model, activity| {
            model_history_file
                .as_deref()
                .map(|path| preferences::record_model(path, model, activity))
                .transpose()
        },
        snout_tui::AppearancePreferences {
            status_line: snout_tui::StatusLinePreferences {
                fields: status_line_file
                    .as_ref()
                    .and_then(|path| std::fs::read(path).ok())
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok()),
                save: Some(&save_status_line),
            },
            theme,
            save_theme: Some(&save_theme),
            side_pane_share,
            save_side_pane_share: Some(&save_side_pane_share),
            no_mouse: args.no_mouse,
            notify_when_unfocused: args.notify,
            remote_clipboard: ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"]
                .iter()
                .any(|name| std::env::var_os(name).is_some()),
            model_notice: Some(&model_notice),
            prompt_history: snout_tui::PromptHistory {
                entries: preferences::load_prompt_history(prompt_history_file.as_deref()),
                record: Some(&record_prompt),
            },
            account_store: Some(&store),
            machine_store: Some(&machine_store),
            command_history: snout_tui::CommandHistory {
                entries: preferences::load_command_history(command_history_file.as_deref()),
                record: Some(&record_command),
            },
        },
    )
    .await;

    // The agent closes its sessions as long as their settings allow.
    let mut tasks = tasks.into_inner();
    while tasks.join_next().await.is_some() {}
    ui
}

fn daily_model_notice(
    registry: &ModelRegistry,
    path: &Path,
    today: u64,
    model: &str,
    choices: &[String],
    checked: &mut BTreeMap<String, u64>,
) -> Option<String> {
    if checked.get(model) == Some(&today) {
        return None;
    }
    let newer = registry
        .newer_than(&ModelRef::new(model))
        .into_iter()
        .find(|candidate| {
            candidate.chat != Some(false)
                && candidate.deprecated != Some(true)
                && candidate.image_output != Some(true)
                && candidate.audio_output != Some(true)
                && !snout_agent::looks_like_secret(candidate.id.as_str())
        })?;
    let name = newer
        .display_name
        .as_deref()
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
        .unwrap_or(newer.id.as_str());
    let show = preferences::claim_model_notice(path, model, today).ok()?;
    checked.insert(model.to_owned(), today);
    if !show {
        return None;
    }
    let switch = if choices.iter().any(|id| id == newer.id.as_str()) {
        " · /model to switch"
    } else {
        ""
    };
    Some(format!("{name} is available{switch}"))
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

fn available_provider(
    template: &ProviderOptions,
    preferred: Option<ProviderArg>,
) -> Result<ProviderArg> {
    if let Some(provider) = template.model.as_deref().and_then(provider_for_model) {
        return Ok(provider);
    }
    for provider in preferred.into_iter().chain([
        ProviderArg::OpenAi,
        ProviderArg::Anthropic,
        ProviderArg::Gemini,
        ProviderArg::OpenRouter,
        ProviderArg::Qwen,
    ]) {
        if provider == ProviderArg::Mock {
            return Ok(provider);
        }
        let env = provider_options(template, provider).read_env_file()?;
        if endpoints_for(provider, &env)
            .iter()
            .any(|(_, env)| credential_access(provider, env) != AccountAccess::MissingKey)
            && (provider != ProviderArg::Qwen
                || provider.configured_base_url(&env).is_some()
                || endpoints_for(provider, &env)
                    .iter()
                    .any(|(_, env)| credential_access(provider, env) == AccountAccess::Keyring))
        {
            return Ok(provider);
        }
    }
    Ok(ProviderArg::Mock)
}

#[derive(Deserialize, Serialize)]
struct SavedSettings {
    model: String,
    effort: ThinkingLevel,
    tool_profile: ToolProfile,
}

impl SavedSettings {
    fn from_configuration(configuration: &[Value]) -> Result<Self> {
        let choice = |id| {
            configuration
                .iter()
                .find(|entry| entry["id"] == id)
                .and_then(|entry| entry["currentValue"].as_str())
        };
        Ok(Self {
            model: choice("model").context("Missing session model")?.to_owned(),
            effort: crate::settings::parse_choice(choice("effort").unwrap_or("off"))
                .map_err(anyhow::Error::msg)?,
            tool_profile: crate::settings::parse_choice(choice("tools").unwrap_or("auto"))
                .map_err(anyhow::Error::msg)?,
        })
    }

    fn restore(&self, session: &mut SessionOptions, explicit_model: bool) -> Result<()> {
        session
            .tool_options
            .tool_profile
            .get_or_insert(self.tool_profile);
        let provider = &mut session.provider;
        if provider_for_model(&self.model) != Some(provider.provider()) {
            return Ok(());
        }
        let env = provider.read_env_file()?;
        let configured = provider.models(&env)?;
        if !explicit_model && configured[0] != self.model && configured.contains(&self.model) {
            provider.model = Some(self.model.clone());
            provider.allow_model.push(configured[0].clone());
        }
        if provider.models(&env)?.first() == Some(&self.model)
            && provider
                .registry
                .as_ref()
                .is_some_and(|registry| effort_levels(registry, &self.model).contains(&self.effort))
        {
            session.effort.get_or_insert(self.effort);
        }
        Ok(())
    }
}

/// DashScope's regional endpoints. A key works only in the region that issued it.
const DASHSCOPE_REGIONS: [(&str, &str); 3] = [
    (
        "Singapore",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
    ),
    ("China (Beijing)", snout_qwen::DEFAULT_BASE_URL),
    ("US (Virginia)", snout_qwen::US_BASE_URL),
];

/// The endpoints the terminal offers for a provider, each with the env file
/// view that sends requests and keyring lookups there. Qwen offers DashScope's
/// regions unless a base URL is configured.
fn endpoints_for(
    provider: ProviderArg,
    env: &ProviderEnvFile,
) -> Vec<(Option<snout_tui::Endpoint>, ProviderEnvFile)> {
    if provider == ProviderArg::Compatible {
        // A built-in compatible account exists only when its URL is configured.
        return provider
            .configured_base_url(env)
            .map(|url| {
                let mut env = env.clone();
                env.base_url = Some(url);
                (None, env)
            })
            .into_iter()
            .collect();
    }
    if provider != ProviderArg::Qwen {
        return vec![(None, env.clone())];
    }
    if let Some(url) = provider.configured_base_url(env) {
        let endpoint = host_of(&url).map(|host| snout_tui::Endpoint {
            region: "Configured endpoint".to_owned(),
            host,
        });
        let mut env = env.clone();
        env.base_url = Some(url);
        return vec![(endpoint, env)];
    }
    DASHSCOPE_REGIONS
        .iter()
        .map(|(region, url)| {
            let mut env = env.clone();
            env.base_url = Some((*url).to_owned());
            let endpoint = snout_tui::Endpoint {
                region: (*region).to_owned(),
                host: host_of(url).unwrap_or_default(),
            };
            (Some(endpoint), env)
        })
        .collect()
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?.host_str().map(str::to_owned)
}

/// The first account for the launch provider, preferring one that has a key.
fn initial_account(providers: &[ProviderOptions], provider: ProviderArg) -> Option<usize> {
    let matching = || {
        providers
            .iter()
            .enumerate()
            .filter(move |(_, options)| options.provider() == provider)
    };
    matching()
        .find(|(_, options)| {
            options
                .read_env_file()
                .is_ok_and(|env| credential_access(provider, &env) != AccountAccess::MissingKey)
        })
        .or_else(|| matching().next())
        .map(|(index, _)| index)
}

fn key_help(provider: ProviderArg, endpoint: Option<&snout_tui::Endpoint>) -> Option<String> {
    Some(match provider {
        ProviderArg::Mock => return None,
        ProviderArg::Qwen => match endpoint {
            Some(endpoint) if endpoint.region != "Configured endpoint" => format!(
                "Create it in Model Studio under the {} region.",
                endpoint.region
            ),
            _ => "Create it in Model Studio for the workspace this endpoint belongs to.".to_owned(),
        },
        ProviderArg::Anthropic => "Create one in the Claude Console under API keys.".to_owned(),
        ProviderArg::Gemini => "Create one in Google AI Studio under Get API key.".to_owned(),
        ProviderArg::OpenAi => "Create one on the OpenAI platform under API keys.".to_owned(),
        ProviderArg::OpenRouter => "Create one on OpenRouter under Keys.".to_owned(),
        ProviderArg::Compatible => {
            "Only needed when the server asks for one, as a gateway or proxy might.".to_owned()
        }
    })
}

fn account(
    options: &ProviderOptions,
    endpoint: Option<snout_tui::Endpoint>,
    listed: bool,
) -> Result<Account> {
    let env = options.read_env_file()?;
    // Before the model list loads there may be no model to name yet.
    let models = options.models(&env).unwrap_or_default();
    let provider = options.provider();
    let key_variable = provider.key_variable();
    let access = credential_access(provider, &env);
    let base_url = provider
        .configured_base_url(&env)
        .or_else(|| provider.default_base_url().map(str::to_owned));
    Ok(Account {
        name: provider.display_name().to_owned(),
        kind: accounts::kind_id(provider),
        provider: provider.display_name().to_owned(),
        access,
        key_variable,
        models,
        base_url,
        key_help: key_help(provider, endpoint.as_ref()),
        endpoint,
        listed,
        saved: false,
    })
}

fn credential_access(provider: ProviderArg, env: &ProviderEnvFile) -> AccountAccess {
    if provider == ProviderArg::Mock {
        AccountAccess::NoKeyRequired
    } else if env.file_key().is_some() {
        AccountAccess::Configured
    } else if provider.environment_key().is_some() {
        AccountAccess::Environment
    } else if auth::Scope::configured(provider, env)
        .and_then(|scope| scope.load().ok().flatten())
        .is_some()
    {
        AccountAccess::Keyring
    } else if provider.key_optional() {
        AccountAccess::NoKeyRequired
    } else {
        AccountAccess::MissingKey
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Cli, Command};
    use clap::Parser;

    #[test]
    fn terminal_preferences_keep_the_allowed_models_and_explicit_overrides() {
        let env = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(env.path(), "OPENAI_MODEL=gpt-5-mini\n").unwrap();
        let options = |extra: &[&str]| {
            let mut args = vec![
                "snout",
                "tui",
                "--provider",
                "openai",
                "--env-file",
                env.path().to_str().unwrap(),
            ];
            args.extend_from_slice(extra);
            let Some(Command::Tui(args)) = Cli::try_parse_from(args).unwrap().command else {
                panic!("expected TUI command");
            };
            args.options
        };
        let registry = std::sync::Arc::new(snout::server::ModelRegistry::default());
        registry
            .register(snout::server::ModelInfo {
                reasoning: Some(true),
                effort_levels: Some(vec!["low".into(), "high".into()]),
                ..snout::server::ModelInfo::new("openai/gpt-5")
            })
            .unwrap();
        let mut restored = options(&["--allow-model", "gpt-5"]);
        let preferences = SavedSettings {
            model: "openai/gpt-5".to_owned(),
            effort: ThinkingLevel::Low,
            tool_profile: ToolProfile::ReadOnly,
        };
        restored.provider.registry = Some(registry);
        preferences.restore(&mut restored, false).unwrap();
        let models = |options: &SessionOptions| {
            let env = options.provider.read_env_file().unwrap();
            options.provider.models(&env).unwrap()
        };
        assert_eq!(models(&restored), ["openai/gpt-5", "openai/gpt-5-mini"]);
        assert_eq!(restored.effort, Some(ThinkingLevel::Low));
        assert_eq!(
            restored.tool_options.tool_profile,
            Some(ToolProfile::ReadOnly)
        );

        let mut restricted = options(&["--allow-model", "gpt-4.1", "--tool-profile", "none"]);
        preferences.restore(&mut restricted, false).unwrap();
        assert_eq!(models(&restricted), ["openai/gpt-5-mini", "openai/gpt-4.1"]);
        assert_eq!(restricted.effort, None);
        assert_eq!(
            restricted.tool_options.tool_profile,
            Some(ToolProfile::None)
        );

        let mut overridden = options(&["--model", "gpt-5", "--effort", "high"]);
        preferences.restore(&mut overridden, true).unwrap();
        assert_eq!(models(&overridden), ["openai/gpt-5"]);
        assert_eq!(overridden.effort, Some(ThinkingLevel::High));
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;
    use snout::server::ModelInfo;

    #[test]
    fn newer_model_notice_shows_once_per_model_per_day_across_restarts() {
        let config = tempfile::tempdir().unwrap();
        let path = config.path().join("newer-model-notices.json");
        let registry = ModelRegistry::builder().build();
        let opus = "anthropic/claude-opus-5-5";
        let sonnet = "anthropic/claude-sonnet-5-5";
        let newest = "anthropic/claude-opus-5-6";
        for (id, name, created_at) in [
            (opus, "Claude Opus 5.5", 1),
            (sonnet, "Claude Sonnet 5.5", 1),
            (newest, "Claude Opus 5.6", 2),
            ("anthropic/claude-sonnet-5-6", "Claude Sonnet 5.6", 2),
        ] {
            registry
                .register(ModelInfo {
                    display_name: Some(name.to_owned()),
                    created_at: Some(created_at),
                    ..ModelInfo::new(id)
                })
                .unwrap();
        }

        let choices = [newest.to_owned()];
        let show = |day, model| {
            daily_model_notice(&registry, &path, day, model, &choices, &mut BTreeMap::new())
        };
        assert_eq!(
            show(1, opus).as_deref(),
            Some("Claude Opus 5.6 is available · /model to switch")
        );
        assert_eq!(show(1, opus), None);
        assert_eq!(
            show(1, sonnet).as_deref(),
            Some("Claude Sonnet 5.6 is available")
        );
        assert_eq!(show(1, newest), None);
        assert!(show(2, opus).is_some());
        assert_eq!(show(2, opus), None);
    }
}
