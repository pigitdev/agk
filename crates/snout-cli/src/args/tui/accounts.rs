//! The terminal's accounts on the host side: the built-in account for each
//! provider endpoint, and the accounts added in `/accounts`, which live in
//! `accounts.toml` with their keys in the system keyring under their ids.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use snout::server::{ModelRegistry, SecretString};
use snout_tui::{Account, AccountAccess, AccountDraft, KeyCheck, KeyTarget, Preset, ProviderKind};

use super::super::accounts_file::{self, SavedAccount};
use super::super::{
    ProviderArg, ProviderEnvFile, ProviderOptions, auth, model_catalogue, preferences,
};
use super::{DASHSCOPE_REGIONS, host_of, key_help, provider_options};

const NAME_LIMIT: usize = 40;

/// One account as the host connects it.
pub(super) struct HostAccount {
    pub options: ProviderOptions,
    /// The model registry of the account's last connection.
    pub registry: Arc<Mutex<Option<Arc<ModelRegistry>>>>,
    /// Set for accounts added in `/accounts`.
    pub saved: Option<SavedAccount>,
    pub removed: bool,
}

impl HostAccount {
    pub fn new(options: ProviderOptions, saved: Option<SavedAccount>) -> Self {
        Self {
            options,
            registry: Arc::new(Mutex::new(None)),
            saved,
            removed: false,
        }
    }

    fn name(&self) -> &str {
        self.saved.as_ref().map_or_else(
            || self.options.provider().display_name(),
            |saved| saved.name.as_str(),
        )
    }

    /// The key the account would connect with, without asking for one.
    pub fn stored_key(&self) -> Option<SecretString> {
        let key = match &self.saved {
            Some(saved) => auth::Scope::account(&saved.id)?.load().ok().flatten(),
            None => self
                .options
                .read_env_file()
                .ok()?
                .key(self.options.provider())
                .ok(),
        };
        key.filter(|key| !key.expose().is_empty())
    }

    /// Where the account sends requests.
    pub fn base_url(&self) -> Option<String> {
        let provider = self.options.provider();
        let env = self.options.read_env_file().ok()?;
        provider
            .configured_base_url(&env)
            .or_else(|| provider.default_base_url().map(str::to_owned))
    }
}

pub(super) type Shared = Rc<RefCell<Vec<HostAccount>>>;

/// The account chosen last in `/accounts`, which the terminal starts with:
/// an account added there, by id, or a provider's own account, by endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DefaultAccount {
    Saved {
        id: String,
    },
    Provider {
        provider: String,
        base_url: Option<String>,
    },
}

impl DefaultAccount {
    /// The default account in `file`, if one was chosen.
    pub fn load(file: &std::path::Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(file).ok()?).ok()
    }

    /// Which of `accounts` it is, if it is still there.
    pub fn position(&self, accounts: &[HostAccount]) -> Option<usize> {
        accounts
            .iter()
            .position(|account| !account.removed && account.identity() == *self)
    }
}

impl HostAccount {
    fn identity(&self) -> DefaultAccount {
        match &self.saved {
            Some(saved) => DefaultAccount::Saved {
                id: saved.id.clone(),
            },
            None => DefaultAccount::Provider {
                provider: kind_id(self.options.provider()),
                base_url: self.base_url(),
            },
        }
    }
}

/// The id `/accounts` and `accounts.toml` use for a provider.
pub(super) fn kind_id(provider: ProviderArg) -> String {
    provider
        .to_possible_value()
        .map(|value| value.get_name().to_owned())
        .unwrap_or_default()
}

pub(super) fn provider_from_kind(kind: &str) -> Option<ProviderArg> {
    ProviderArg::from_str(kind, false).ok()
}

/// The APIs accounts can be added for, in the order `/accounts` offers them.
pub(super) fn provider_kinds() -> Vec<ProviderKind> {
    [
        ProviderArg::Anthropic,
        ProviderArg::OpenAi,
        ProviderArg::Gemini,
        ProviderArg::OpenRouter,
        ProviderArg::Qwen,
        ProviderArg::Compatible,
    ]
    .into_iter()
    .map(|provider| {
        let default = provider.default_base_url();
        let presets = match provider {
            ProviderArg::Qwen => DASHSCOPE_REGIONS
                .iter()
                .map(|(label, url)| Preset {
                    label: (*label).to_owned(),
                    url: (*url).to_owned(),
                })
                .collect(),
            _ => default
                .map(|url| Preset {
                    label: "Official API".to_owned(),
                    url: url.to_owned(),
                })
                .into_iter()
                .collect(),
        };
        let summary = match provider {
            ProviderArg::Qwen => "DashScope region or Model Studio URL".to_owned(),
            ProviderArg::Compatible => "any server with /v1/chat/completions".to_owned(),
            _ => default.and_then(host_of).unwrap_or_default(),
        };
        ProviderKind {
            id: kind_id(provider),
            name: provider.display_name().to_owned(),
            summary,
            presets,
            key_optional: provider.key_optional(),
            key_help: key_help(provider, None),
        }
    })
    .collect()
}

/// The connection settings of a saved account. Its endpoint, model and key
/// are its own: the provider's environment variables do not reach it.
pub(super) fn saved_options(
    template: &ProviderOptions,
    saved: &SavedAccount,
) -> Option<ProviderOptions> {
    let provider = provider_from_kind(&saved.provider).filter(|p| *p != ProviderArg::Mock)?;
    auth::Scope::new(provider, &saved.base_url)?;
    let mut options = provider_options(template, provider);
    options.model = saved.model.clone();
    options.allow_model.clear();
    options.api_key = None;
    options.env_snapshot = Some(ProviderEnvFile {
        api_key: None,
        base_url: Some(saved.base_url.clone()),
        model: saved.model.clone(),
        isolated: true,
    });
    Some(options)
}

/// The account added in `/accounts` that `wanted` names, by its id or, ignoring
/// case, its name. A name two accounts share is an error that lists their ids.
fn find_saved<'a>(accounts: &'a [SavedAccount], wanted: &str) -> Result<&'a SavedAccount> {
    let wanted = wanted.trim();
    if let Some(saved) = accounts.iter().find(|saved| saved.id == wanted) {
        return Ok(saved);
    }
    let named: Vec<_> = accounts
        .iter()
        .filter(|saved| saved.name.eq_ignore_ascii_case(wanted))
        .collect();
    match named.as_slice() {
        [saved] => Ok(saved),
        [] => {
            let names: Vec<_> = accounts
                .iter()
                .map(|saved| format!("{} ({})", saved.name, saved.id))
                .collect();
            if names.is_empty() {
                bail!("No account is named `{wanted}`. Add one in the TUI's /accounts");
            }
            bail!(
                "No account is named `{wanted}`. The accounts are: {}",
                names.join(", ")
            )
        }
        several => {
            let ids: Vec<_> = several.iter().map(|saved| saved.id.as_str()).collect();
            bail!(
                "{} accounts are named `{wanted}`. Choose one by its id: {}",
                several.len(),
                ids.join(", ")
            )
        }
    }
}

/// The connection settings of the account added in `/accounts` that `wanted`
/// names, with its own key, for a run without the TUI. A model given on the
/// command line replaces the account's own.
pub(in crate::args) fn options_for_run(
    template: &ProviderOptions,
    wanted: &str,
) -> Result<ProviderOptions> {
    let path = preferences::config_directory()
        .context("Snout could not find its settings folder")?
        .join("accounts.toml");
    let accounts = accounts_file::load(&path)?;
    let saved = find_saved(&accounts, wanted)?;
    let mut options = saved_options(template, saved)
        .with_context(|| format!("Snout could not use the account {}", saved.name))?;
    if template.model.is_some() {
        options.model.clone_from(&template.model);
    }
    let key = match auth::Scope::account(&saved.id) {
        Some(scope) => scope
            .load()
            .with_context(|| format!("read the saved key of {}", saved.name))?,
        None => None,
    };
    ensure!(
        key.is_some() || options.provider().key_optional(),
        "No key is saved for {}. Press k in the TUI's /accounts to add one",
        saved.name
    );
    options.api_key = key;
    Ok(options)
}

fn saved_access(provider: ProviderArg, saved: &SavedAccount) -> AccountAccess {
    let has_key = auth::Scope::account(&saved.id)
        .and_then(|scope| scope.load().ok().flatten())
        .is_some();
    if has_key {
        AccountAccess::Keyring
    } else if provider.key_optional() {
        AccountAccess::NoKeyRequired
    } else {
        AccountAccess::MissingKey
    }
}

/// A saved account as `/accounts` lists it.
pub(super) fn saved_account(options: &ProviderOptions, saved: &SavedAccount) -> Result<Account> {
    let provider = options.provider();
    let env = options.read_env_file()?;
    Ok(Account {
        name: saved.name.clone(),
        kind: kind_id(provider),
        provider: provider.display_name().to_owned(),
        access: saved_access(provider, saved),
        key_variable: None,
        models: options.models(&env)?,
        base_url: Some(saved.base_url.clone()),
        endpoint: None,
        listed: true,
        key_help: key_help(provider, None),
        saved: true,
    })
}

/// Check a key against an account or an endpoint that is not saved yet,
/// before anything is stored.
pub(super) fn check(
    shared: &Shared,
    target: &KeyTarget,
    key: Option<SecretString>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = KeyCheck>>> {
    let state = shared.borrow();
    let account = target.account.and_then(|index| state.get(index));
    let provider = provider_from_kind(&target.kind).or(account.map(|a| a.options.provider()));
    let base = target
        .base_url
        .clone()
        .or_else(|| account.and_then(HostAccount::base_url));
    let key = key.or_else(|| account.and_then(HostAccount::stored_key));
    drop(state);
    Box::pin(async move {
        let Some(provider) = provider else {
            return KeyCheck::Unchecked;
        };
        if provider == ProviderArg::Mock {
            return KeyCheck::Accepted(Vec::new());
        }
        // Keys go only where the keyring would keep them: https, or http on loopback.
        match base.filter(|base| auth::Scope::new(provider, base).is_some()) {
            Some(base) => model_catalogue::check_key(provider, &base, key).await,
            None => KeyCheck::Unchecked,
        }
    })
}

/// Saves accounts added, edited or removed in `/accounts`.
pub(super) struct Store {
    pub shared: Shared,
    pub template: ProviderOptions,
    pub file: Option<PathBuf>,
    /// Where the account to start with is kept.
    pub default_file: Option<PathBuf>,
}

impl Store {
    fn file(&self) -> Result<&std::path::Path> {
        self.file
            .as_deref()
            .context("Snout has no configuration directory to keep accounts in")
    }

    /// The draft's provider, once its name, endpoint and model are usable.
    fn validate(&self, draft: &AccountDraft, except: Option<usize>) -> Result<ProviderArg> {
        let provider = provider_from_kind(&draft.kind)
            .filter(|provider| *provider != ProviderArg::Mock)
            .context("Snout cannot add accounts for this provider")?;
        let name = draft.name.trim();
        ensure!(!name.is_empty(), "Give the account a name");
        ensure!(
            name.chars().count() <= NAME_LIMIT && !name.chars().any(char::is_control),
            "Use a name of at most {NAME_LIMIT} characters"
        );
        let state = self.shared.borrow();
        ensure!(
            !state.iter().enumerate().any(|(index, account)| {
                Some(index) != except
                    && !account.removed
                    && account.name().eq_ignore_ascii_case(name)
            }),
            "Another account is called {name}"
        );
        ensure!(
            auth::Scope::new(provider, &draft.base_url).is_some(),
            "Keys go only to https endpoints, or plain http on 127.0.0.1 or ::1"
        );
        if let Some(model) = &draft.model {
            ensure!(
                !model.is_empty()
                    && !model
                        .chars()
                        .any(|ch| ch.is_whitespace() || ch.is_control()),
                "The endpoint listed a model name Snout cannot use"
            );
        }
        Ok(provider)
    }

    fn saved_id(&self, index: usize) -> Result<String> {
        self.shared
            .borrow()
            .get(index)
            .filter(|account| !account.removed)
            .and_then(|account| account.saved.as_ref())
            .map(|saved| saved.id.clone())
            .context("Only accounts added in /accounts can be changed there")
    }
}

impl snout_tui::AccountStore for Store {
    fn add(&self, draft: &AccountDraft, key: Option<&SecretString>) -> Result<Account> {
        let file = self.file()?;
        let provider = self.validate(draft, None)?;
        if key.is_none() && !provider.key_optional() {
            bail!("A key is needed for this endpoint");
        }
        let saved = accounts_file::update(file, |accounts| {
            let saved = SavedAccount {
                id: accounts_file::new_id(accounts),
                name: draft.name.trim().to_owned(),
                provider: kind_id(provider),
                base_url: draft.base_url.trim().to_owned(),
                model: draft.model.clone(),
            };
            // The key goes in first, so the file never lists an account whose key was lost.
            if let Some(key) = key {
                auth::Scope::account(&saved.id)
                    .context("Invalid account id")?
                    .save(key)?;
            }
            accounts.push(saved.clone());
            Ok(saved)
        })?;
        let options =
            saved_options(&self.template, &saved).context("Snout could not use this account")?;
        let account = saved_account(&options, &saved)?;
        self.shared
            .borrow_mut()
            .push(HostAccount::new(options, Some(saved)));
        Ok(account)
    }

    fn update(
        &self,
        index: usize,
        draft: &AccountDraft,
        key: Option<&SecretString>,
    ) -> Result<Account> {
        let id = self.saved_id(index)?;
        let file = self.file()?;
        let provider = self.validate(draft, Some(index))?;
        ensure!(
            self.shared.borrow()[index].options.provider() == provider,
            "An account keeps its provider. Add a new account for another one"
        );
        if let Some(key) = key {
            auth::Scope::account(&id)
                .context("Invalid account id")?
                .save(key)?;
        }
        let saved = accounts_file::update(file, |accounts| {
            let entry = accounts
                .iter_mut()
                .find(|account| account.id == id)
                .context("This account was removed in another Snout window")?;
            entry.name = draft.name.trim().to_owned();
            entry.base_url = draft.base_url.trim().to_owned();
            if draft.model.is_some() {
                entry.model = draft.model.clone();
            }
            Ok(entry.clone())
        })?;
        let options =
            saved_options(&self.template, &saved).context("Snout could not use this account")?;
        let account = saved_account(&options, &saved)?;
        let mut state = self.shared.borrow_mut();
        state[index].options = options;
        state[index].saved = Some(saved);
        Ok(account)
    }

    fn remove(&self, index: usize) -> Result<()> {
        let id = self.saved_id(index)?;
        let file = self.file()?;
        // The key goes first: if the keyring is locked, nothing changes.
        if let Some(scope) = auth::Scope::account(&id) {
            scope.remove()?;
        }
        accounts_file::update(file, |accounts| {
            accounts.retain(|account| account.id != id);
            Ok(())
        })?;
        self.shared.borrow_mut()[index].removed = true;
        Ok(())
    }

    fn select(&self, index: usize) -> Result<()> {
        let Some(file) = &self.default_file else {
            return Ok(());
        };
        let identity = self
            .shared
            .borrow()
            .get(index)
            .filter(|account| !account.removed)
            .map(HostAccount::identity)
            .context("Unknown account")?;
        preferences::save(file, &serde_json::to_vec(&identity)?)
            .context("Could not remember the account to start with")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_template() -> ProviderOptions {
        use crate::args::{Cli, Command};
        use clap::Parser;
        let Some(Command::Tui(args)) = Cli::try_parse_from(["snout", "tui"]).unwrap().command
        else {
            panic!("expected the TUI command");
        };
        args.options.provider
    }

    fn saved(provider: &str, base_url: &str) -> SavedAccount {
        SavedAccount {
            id: "acc_7f3c9e".to_owned(),
            name: "Qwen workspace".to_owned(),
            provider: provider.to_owned(),
            base_url: base_url.to_owned(),
            model: Some("qwen3-coder-plus".to_owned()),
        }
    }

    #[test]
    fn a_run_finds_its_account_by_id_or_by_name_in_any_case() {
        let qwen = saved(
            "qwen",
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        );
        let mut work = qwen.clone();
        work.id = "acc_000001".to_owned();
        work.name = "Work".to_owned();
        let accounts = [qwen.clone(), work.clone()];
        assert_eq!(find_saved(&accounts, "acc_7f3c9e").unwrap(), &qwen);
        assert_eq!(find_saved(&accounts, " qwen WORKSPACE ").unwrap(), &qwen);
        assert_eq!(find_saved(&accounts, "work").unwrap(), &work);

        let missing = find_saved(&accounts, "home").unwrap_err().to_string();
        assert!(missing.contains("Qwen workspace (acc_7f3c9e)"), "{missing}");
        assert!(
            find_saved(&[], "home")
                .unwrap_err()
                .to_string()
                .contains("/accounts")
        );

        let mut twin = work.clone();
        twin.id = "acc_000002".to_owned();
        let shared = find_saved(&[work, twin], "Work").unwrap_err().to_string();
        assert!(shared.contains("acc_000001, acc_000002"), "{shared}");
    }

    #[test]
    fn saved_accounts_keep_their_own_endpoint_and_model() {
        let template = default_template();
        let account = saved(
            "qwen",
            "https://ws-7f3c9e.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
        );
        let options = saved_options(&template, &account).unwrap();
        let env = options.read_env_file().unwrap();
        assert!(env.isolated);
        assert_eq!(
            ProviderArg::Qwen.configured_base_url(&env).as_deref(),
            Some(account.base_url.as_str())
        );
        assert_eq!(options.models(&env).unwrap(), ["qwen/qwen3-coder-plus"]);
        // No key of its own: the account never borrows the provider's.
        assert!(env.key(ProviderArg::Qwen).is_err());

        // A keyless server connects with an empty key.
        let local = saved("openai-compatible", "http://127.0.0.1:8000/v1");
        let options = saved_options(&template, &local).unwrap();
        let env = options.read_env_file().unwrap();
        assert_eq!(env.key(ProviderArg::Compatible).unwrap().expose(), "");

        // Endpoints the keyring refuses are not loaded.
        assert!(
            saved_options(
                &template,
                &saved("openai-compatible", "http://10.0.4.12/v1")
            )
            .is_none()
        );
        assert!(saved_options(&template, &saved("mock", "https://example.com")).is_none());
        assert!(saved_options(&template, &saved("nonsense", "https://example.com")).is_none());
    }

    #[test]
    fn every_offered_kind_parses_back_to_its_provider() {
        let kinds = provider_kinds();
        assert_eq!(
            kinds.last().map(|kind| kind.id.as_str()),
            Some("openai-compatible")
        );
        for kind in &kinds {
            assert!(provider_from_kind(&kind.id).is_some(), "{}", kind.id);
        }
        let qwen = kinds.iter().find(|kind| kind.id == "qwen").unwrap();
        assert_eq!(qwen.presets.len(), 3);
        assert!(
            kinds
                .iter()
                .find(|kind| kind.id == "openai-compatible")
                .unwrap()
                .key_optional
        );
    }

    #[test]
    fn account_scopes_take_only_account_ids() {
        assert!(auth::Scope::account("acc_7f3c9e").is_some());
        assert!(auth::Scope::account("acc_").is_none());
        assert!(auth::Scope::account("qwen:abc").is_none());
        assert!(auth::Scope::account("acc_zz").is_none());
    }

    #[test]
    fn the_account_chosen_last_is_found_again_at_the_next_start() {
        let template = default_template();
        let qwen = saved(
            "qwen",
            "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
        );
        let mut built_in = provider_options(&template, ProviderArg::OpenAi);
        built_in.env_snapshot = Some(ProviderEnvFile {
            api_key: None,
            base_url: Some("https://api.openai.com/v1".to_owned()),
            model: None,
            isolated: true,
        });
        let accounts = vec![
            HostAccount::new(built_in, None),
            HostAccount::new(saved_options(&template, &qwen).unwrap(), Some(qwen)),
        ];
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("default-account.json");
        let store = Store {
            shared: Rc::new(RefCell::new(accounts)),
            template,
            file: None,
            default_file: Some(file.clone()),
        };
        assert!(DefaultAccount::load(&file).is_none());
        for index in [1, 0] {
            snout_tui::AccountStore::select(&store, index).unwrap();
            let chosen = DefaultAccount::load(&file).unwrap();
            assert_eq!(chosen.position(&store.shared.borrow()), Some(index));
        }
        assert_eq!(
            DefaultAccount::load(&file),
            Some(DefaultAccount::Provider {
                provider: "openai".to_owned(),
                base_url: Some("https://api.openai.com/v1".to_owned()),
            })
        );

        // A removed account is no longer the one to start with.
        snout_tui::AccountStore::select(&store, 1).unwrap();
        store.shared.borrow_mut()[1].removed = true;
        let chosen = DefaultAccount::load(&file).unwrap();
        assert_eq!(
            chosen,
            DefaultAccount::Saved {
                id: "acc_7f3c9e".to_owned()
            }
        );
        assert_eq!(chosen.position(&store.shared.borrow()), None);
        assert!(snout_tui::AccountStore::select(&store, 1).is_err());
    }
}
