use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenkitty_core::ToolProfile;
use agk::server::ModelRegistry;
use agk_core::{ModelRef, ThinkingLevel};
use agk_primitives::sha256_hex;
use agk_tui::{Account, AccountAccess};
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{BufReader, duplex, split};
use tokio::task::JoinSet;

use super::{
    ProviderArg, ProviderEnvFile, ProviderOptions, SessionOptions, auth, canonical_workspace,
    model_catalogue, preferences,
};
use crate::settings::effort_levels;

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
    #[command(flatten)]
    options: SessionOptions,
}

pub(super) async fn run(args: TuiArgs) -> Result<()> {
    let workspace = canonical_workspace(&args.path)?;
    let config_root = preferences::config_directory();
    let theme_file = config_root.as_ref().map(|root| root.join("theme.json"));
    let theme = preferences::load_theme(theme_file.as_deref());
    let save_theme = |theme: agk_tui::Theme| {
        if let Some(path) = &theme_file {
            preferences::save(path, &serde_json::to_vec(&theme)?)?;
        }
        Ok(())
    };
    let status_line_file = config_root
        .as_ref()
        .map(|root| root.join("status-line.json"));
    let save_status_line = |fields: &[agk_tui::StatusField]| {
        if let Some(path) = &status_line_file {
            preferences::save(path, &serde_json::to_vec(fields)?)?;
        }
        Ok(())
    };
    let model_history_file = config_root
        .as_ref()
        .map(|root| root.join("model-history.json"));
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
    let mut options = args.options.with_host_mcp()?;
    options.interactive_tools = true;
    options.thought_summaries = true;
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
            let preferred = saved().and_then(|settings| provider_for_model(&settings.model));
            template.provider = Some(available_provider(&template, preferred)?);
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
        .map(|provider| {
            let mut options = provider_options(&template, provider);
            // Use the endpoint selected on launch for both requests and keyring operations.
            options.env_snapshot = Some(options.read_env_file()?);
            Ok(options)
        })
        .collect::<Result<Vec<_>>>()?;
    let accounts = providers.iter().map(account).collect::<Result<_>>()?;
    let tasks = RefCell::new(JoinSet::new());
    let registries: Vec<_> = providers
        .iter()
        .map(|_| Arc::new(Mutex::new(None)))
        .collect();
    let notice_file = config_root
        .as_ref()
        .map(|root| root.join("newer-model-notices.json"));
    let checked_notices = RefCell::new(BTreeMap::new());
    let model_notice = |index: usize, model: &str, choices: &[String]| {
        let path = notice_file.as_deref()?;
        let today = std::time::UNIX_EPOCH.elapsed().ok()?.as_secs() / 86_400;
        let registry = Arc::clone(registries.get(index)?.lock().ok()?.as_ref()?);
        daily_model_notice(
            &registry,
            path,
            today,
            model,
            choices,
            &mut checked_notices.borrow_mut(),
        )
    };
    let ui = agk_tui::run_with_appearance(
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
            let explicit_model = session.provider.model.is_some();
            let env = session.provider.read_env_file()?;
            if let Some(model) = model_catalogue::interactive_default(&session.provider, &env) {
                session.provider.model = Some(model.to_owned());
            }
            let settings = saved();
            let discover = !explicit_models || session.provider.provider() != template.provider();
            if session.provider.provider() == ProviderArg::Qwen {
                ensure!(
                    ProviderArg::Qwen.configured_base_url(&env).is_some(),
                    "Set QWEN_BASE_URL to use Qwen"
                );
            }
            let (terminal, server) = duplex(64 * 1024);
            let (reader, writer) = split(server);
            let mut tasks = tasks.borrow_mut();
            while tasks.try_join_next().is_some() {}
            let registry = registries[index].clone();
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
            let options = &providers[index];
            auth::Scope::configured(options.provider(), &options.read_env_file()?)
                .context("This provider endpoint cannot use the system keyring")?
                .save(key)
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
        agk_tui::AppearancePreferences {
            status_line: agk_tui::StatusLinePreferences {
                fields: status_line_file
                    .as_ref()
                    .and_then(|path| std::fs::read(path).ok())
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok()),
                save: Some(&save_status_line),
            },
            theme,
            save_theme: Some(&save_theme),
            no_mouse: args.no_mouse,
            notify_when_unfocused: args.notify,
            model_notice: Some(&model_notice),
            prompt_history: agk_tui::PromptHistory {
                entries: preferences::load_prompt_history(prompt_history_file.as_deref()),
                record: Some(&record_prompt),
            },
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
                && !agenkitty_core::looks_like_secret(candidate.id.as_str())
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
        if credential_access(provider, &env) != AccountAccess::MissingKey
            && (provider != ProviderArg::Qwen || provider.configured_base_url(&env).is_some())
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

fn account(options: &ProviderOptions) -> Result<Account> {
    let env = options.read_env_file()?;
    let models = if let Some(model) = model_catalogue::interactive_default(options, &env) {
        let mut options = options.clone();
        options.model = Some(model.to_owned());
        options.models(&env)?
    } else {
        options.models(&env)?
    };
    let provider = options.provider();
    let key_variable = provider.key_variable();
    let access = credential_access(provider, &env);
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
                "agk",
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
        let registry = std::sync::Arc::new(agk::server::ModelRegistry::default());
        registry
            .register(agk::server::ModelInfo {
                reasoning: Some(true),
                effort_levels: Some(vec!["low".into(), "high".into()]),
                ..agk::server::ModelInfo::new("openai/gpt-5")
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
    use agk::server::ModelInfo;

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
