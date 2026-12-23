use std::io::{self, IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use keyring::v1::{Entry, Error};
use snout::server::SecretString;
use snout_primitives::sha256_hex;
use url::{Host, Url};
use zeroize::Zeroizing;

use super::{ProviderArg, ProviderEnvFile, key_file, read_provider_env_file};

const SERVICE: &str = "io.github.pigitdev.snout.provider";
/// Where keys are that were saved while Snout was called AGK.
const SERVICE_BEFORE: &str = "io.github.pigitdev.agk.provider";
const MAX_KEY_BYTES: usize = 4096;
const UNAVAILABLE: &str = "System keyring is unavailable. Unlock it or use the provider's environment variable or --env-file.";

/// Where Snout saves keys on this computer: the system keyring, or its own
/// key file when the computer has no keyring, such as a server over SSH.
pub(super) enum KeyPlace {
    Keyring,
    File(PathBuf),
}

impl KeyPlace {
    /// A computer without a keyring has no keyring service to connect to, so
    /// the keyring library never sets up its store. A keyring that is only
    /// locked still counts as there.
    pub(super) fn here() -> Result<Self> {
        if Entry::store_status().is_ok() {
            Ok(Self::Keyring)
        } else {
            key_file::path().map(Self::File).context(UNAVAILABLE)
        }
    }

    pub(super) fn describe(&self) -> String {
        match self {
            Self::Keyring => "the system keyring".to_owned(),
            Self::File(path) => format!("`{}`", path.display()),
        }
    }
}

/// Snout credentials belong to a provider and the endpoint that receives them.
pub(super) struct Scope(String);

impl Scope {
    pub(super) fn configured(provider: ProviderArg, env: &ProviderEnvFile) -> Option<Self> {
        let configured = provider.configured_base_url(env);
        Self::new(
            provider,
            configured
                .as_deref()
                .or_else(|| provider.default_base_url())?,
        )
    }

    pub(super) fn new(provider: ProviderArg, endpoint: &str) -> Option<Self> {
        provider.env_prefix()?;
        let url = Url::parse(endpoint).ok()?;
        let host = url.host()?;
        let loopback = match host {
            Host::Ipv4(ip) => ip.is_loopback(),
            Host::Ipv6(ip) => ip.is_loopback(),
            Host::Domain(_) => false,
        };
        if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let fingerprint = sha256_hex(url.as_str().trim_end_matches('/').as_bytes());
        Some(Self(format!(
            "{}:{fingerprint}",
            provider.model_namespace()
        )))
    }

    /// The key of an account added in the terminal, under its own id, so two
    /// accounts on one endpoint keep separate keys.
    pub(super) fn account(id: &str) -> Option<Self> {
        let hex = id.strip_prefix("acc_")?;
        (!hex.is_empty() && hex.len() <= 32 && hex.chars().all(|ch| ch.is_ascii_hexdigit()))
            .then(|| Self(format!("account:{id}")))
    }

    fn entry(&self, service: &str) -> Result<Entry> {
        Entry::new(service, &self.0).map_err(|_| anyhow::anyhow!(UNAVAILABLE))
    }

    pub(super) fn load(&self) -> Result<Option<SecretString>> {
        let key = match KeyPlace::here()? {
            KeyPlace::Keyring => match found(self.entry(SERVICE)?.get_password())? {
                Some(key) => Some(key),
                None => found(self.entry(SERVICE_BEFORE)?.get_password())?,
            }
            .map(SecretString::new),
            KeyPlace::File(path) => key_file::load(&path, &self.0)?,
        };
        if let Some(key) = &key {
            ensure!(
                valid_key(key.expose()),
                "The saved API key is invalid. Replace it in /accounts or with snout auth set."
            );
        }
        Ok(key)
    }

    /// Save the key, and say where it went.
    pub(super) fn save(&self, key: &SecretString) -> Result<KeyPlace> {
        ensure!(
            valid_key(key.expose()),
            "Enter a single API key without whitespace."
        );
        let place = KeyPlace::here()?;
        match &place {
            KeyPlace::Keyring => {
                self.entry(SERVICE)?
                    .set_password(key.expose())
                    .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
                // The key this one replaces. One that stays is never read again,
                // and goes when this one is removed.
                let _ = self.entry(SERVICE_BEFORE)?.delete_credential();
            }
            KeyPlace::File(path) => key_file::save(path, &self.0, key)?,
        }
        Ok(place)
    }

    pub(super) fn remove(&self) -> Result<bool> {
        match KeyPlace::here()? {
            KeyPlace::Keyring => {
                let before = found(self.entry(SERVICE_BEFORE)?.delete_credential())?;
                let now = found(self.entry(SERVICE)?.delete_credential())?;
                Ok(before.or(now).is_some())
            }
            KeyPlace::File(path) => key_file::remove(&path, &self.0),
        }
    }
}

/// What the keyring answered, or `None` when it has no such entry.
fn found<T>(answer: std::result::Result<T, Error>) -> Result<Option<T>> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(Error::NoEntry) => Ok(None),
        Err(_) => bail!(UNAVAILABLE),
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_KEY_BYTES
        && key
            .chars()
            .all(|ch| !ch.is_whitespace() && !ch.is_control())
}

#[derive(Debug, Args)]
pub(super) struct AuthArgs {
    /// Read the selected provider's endpoint from a dotenv-style file.
    #[arg(long, global = true, value_name = "PATH")]
    env_file: Option<PathBuf>,
    #[command(subcommand)]
    command: AuthCommand,
}

#[derive(Debug, Subcommand)]
enum AuthCommand {
    /// Save or replace an API key read from standard input.
    Set { provider: ProviderArg },
    /// Show whether a key is saved for each provider's configured endpoint.
    Status { provider: Option<ProviderArg> },
    /// Remove the API key saved for a provider's configured endpoint.
    Remove { provider: ProviderArg },
}

pub(super) async fn run(args: AuthArgs) -> Result<()> {
    tokio::task::spawn_blocking(move || execute(args)).await?
}

fn execute(args: AuthArgs) -> Result<()> {
    let scope = |provider: ProviderArg| -> Result<Option<Scope>> {
        let prefix = provider
            .env_prefix()
            .context("This provider does not use an API key")?;
        let env = read_provider_env_file(args.env_file.as_deref(), prefix)?;
        Ok(Scope::configured(provider, &env))
    };
    let require_scope = |provider| {
        scope(provider)?.context("Set a valid HTTPS provider endpoint before saving a key (HTTP loopback is also supported).")
    };
    match args.command {
        AuthCommand::Set { provider } => {
            let scope = require_scope(provider)?;
            let key = read_key()?;
            let place = scope.save(&key)?;
            println!(
                "{} key saved in {}",
                provider.model_namespace(),
                place.describe()
            );
        }
        AuthCommand::Remove { provider } => {
            let status = if require_scope(provider)?.remove()? {
                format!("key removed from {}", KeyPlace::here()?.describe())
            } else {
                "no saved key".to_owned()
            };
            println!("{}  {status}", provider.model_namespace());
        }
        AuthCommand::Status { provider } => {
            let providers = provider.map_or_else(
                || {
                    ProviderArg::value_variants()
                        .iter()
                        .copied()
                        .filter(|provider| provider.env_prefix().is_some())
                        .collect()
                },
                |provider| vec![provider],
            );
            let saved = format!("Saved in {}", KeyPlace::here()?.describe());
            for provider in providers {
                let status = match scope(provider)? {
                    None => "Configure a supported HTTPS endpoint",
                    Some(scope) => match scope.load()? {
                        Some(_) => saved.as_str(),
                        None => "No saved key",
                    },
                };
                println!("{}  {status}", provider.model_namespace());
            }
        }
    }
    Ok(())
}

fn read_key() -> Result<SecretString> {
    let input = io::stdin();
    ensure!(
        !input.is_terminal(),
        "Use /accounts for masked entry, or pipe the API key to snout auth set."
    );
    let mut raw = Zeroizing::new(String::with_capacity(MAX_KEY_BYTES + 3));
    input
        .lock()
        .take((MAX_KEY_BYTES + 3) as u64)
        .read_to_string(&mut raw)
        .map_err(|_| anyhow::anyhow!("Could not read an API key from standard input"))?;
    let key = raw.trim_end_matches(['\r', '\n']);
    ensure!(
        raw.len() <= MAX_KEY_BYTES + 2 && valid_key(key),
        "Enter a single API key without whitespace."
    );
    Ok(SecretString::new(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_providers_and_custom_endpoints() {
        let scope = |provider, endpoint| Scope::new(provider, endpoint).unwrap().0;
        let builtin = scope(ProviderArg::OpenAi, "https://api.openai.com/v1");
        assert_eq!(
            builtin,
            scope(ProviderArg::OpenAi, "https://API.OPENAI.COM:443/v1/")
        );
        assert_ne!(
            builtin,
            scope(ProviderArg::OpenRouter, "https://api.openai.com/v1")
        );
        assert_ne!(
            builtin,
            scope(ProviderArg::OpenAi, "https://api.openai.com/v2")
        );
        assert_ne!(
            builtin,
            scope(ProviderArg::OpenAi, "https://other.example/v1")
        );
    }

    #[test]
    fn rejects_unsupported_endpoints_without_storing_their_details() {
        let scope = |endpoint| Scope::new(ProviderArg::Gemini, endpoint);
        for url in [
            "http://api.example/v1",
            "file:///api",
            "https://user:secret@api.example/v1",
            "https://api.example/v1?token=secret",
            "https://api.example/v1#token",
        ] {
            assert!(scope(url).is_none());
        }
        assert!(scope("http://127.0.0.1:1234/v1").is_some());
        assert!(scope("http://[::1]:1234/v1").is_some());
    }
}
