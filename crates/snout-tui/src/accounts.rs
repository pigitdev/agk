use snout_primitives::SecretString;
use zeroize::Zeroizing;

const KEY_LIMIT: usize = 4096;

/// Credential status exposed to the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountAccess {
    NoKeyRequired,
    Environment,
    Configured,
    /// Saved by Snout: in the system keyring, or in Snout's key file on a
    /// computer without one.
    Keyring,
    Session,
    MissingKey,
}

/// Model and credential metadata supplied by the host.
///
/// Accounts with the same name are one provider reached through different
/// endpoints, such as DashScope's regions. The terminal shows them as one row
/// and asks for the endpoint before the key, because each endpoint accepts
/// only its own keys. Accounts added in `/accounts` have names of their own.
pub struct Account {
    pub name: String,
    /// The API the account speaks, as a [`ProviderKind::id`].
    pub kind: String,
    /// The provider's display name, such as `Anthropic` or `OpenAI-compatible`.
    pub provider: String,
    pub access: AccountAccess,
    pub key_variable: Option<String>,
    pub models: Vec<String>,
    /// Where requests go, when the host knows it.
    pub base_url: Option<String>,
    /// The endpoint this account sends requests to, when the provider has more
    /// than one.
    pub endpoint: Option<Endpoint>,
    /// Whether `/accounts` lists this account. Hosts hide test providers.
    pub listed: bool,
    /// Where to create a key, shown under the key field.
    pub key_help: Option<String>,
    /// Added in `/accounts`, so it can be edited and removed there.
    pub saved: bool,
}

/// One of a provider's endpoints, by region and host name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub region: String,
    pub host: String,
}

/// An API that accounts can be added for, offered by the host.
#[derive(Clone, Debug)]
pub struct ProviderKind {
    pub id: String,
    pub name: String,
    /// One line about where it connects, such as its host.
    pub summary: String,
    /// Endpoints to choose from before typing a URL. The first is the default.
    pub presets: Vec<Preset>,
    /// The endpoint can be used without a key.
    pub key_optional: bool,
    pub key_help: Option<String>,
}

/// A named endpoint for a provider kind.
#[derive(Clone, Debug)]
pub struct Preset {
    pub label: String,
    pub url: String,
}

/// An account as typed in the add and edit forms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountDraft {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    /// The account's default model, from the endpoint's list.
    pub model: Option<String>,
}

/// Saves accounts added in `/accounts`. Account numbers stay the same for the
/// whole process: a new account comes after the others, and a removed one
/// keeps its number but is no longer listed.
pub trait AccountStore {
    /// Save a new account and its key, and return it as `/accounts` lists it.
    fn add(&self, draft: &AccountDraft, key: Option<&SecretString>) -> anyhow::Result<Account>;
    /// Change a saved account. `None` keeps its key.
    fn update(
        &self,
        account: usize,
        draft: &AccountDraft,
        key: Option<&SecretString>,
    ) -> anyhow::Result<Account>;
    /// Forget a saved account and its key.
    fn remove(&self, account: usize) -> anyhow::Result<()>;
    /// Remember the account chosen in `/accounts`, so Snout starts with it.
    fn select(&self, account: usize) -> anyhow::Result<()> {
        let _ = account;
        Ok(())
    }
}

/// What a key is checked against: an account as it is, or an endpoint that
/// is not saved yet. A target without a key uses the account's saved key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyTarget {
    pub kind: String,
    pub base_url: Option<String>,
    pub account: Option<usize>,
}

/// What a provider said about a key before Snout saves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyCheck {
    /// The endpoint accepted the key and listed these models.
    Accepted(Vec<String>),
    /// The endpoint refused the key with this HTTP status.
    Rejected(u16),
    /// The endpoint could not be asked. Snout uses the key for this session
    /// only, and does not save it.
    Unchecked,
}

/// Ask an endpoint whether it accepts a key.
pub type KeyChecker = dyn Fn(
    KeyTarget,
    Option<SecretString>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = KeyCheck>>>;

/// Whether a base URL can receive a key, and how to describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UrlCheck {
    Empty,
    Valid {
        scheme: String,
        host: String,
        path: String,
    },
    Invalid(String, Option<String>),
}

/// Keys go only to HTTPS endpoints, or plain HTTP on this machine, and never
/// in a URL that carries credentials or a query.
pub(crate) fn check_url(text: &str) -> UrlCheck {
    let text = text.trim();
    if text.is_empty() {
        return UrlCheck::Empty;
    }
    let Ok(url) = url::Url::parse(text) else {
        return UrlCheck::Invalid("Not a URL. Start with https://".to_owned(), None);
    };
    let Some(host) = url.host() else {
        return UrlCheck::Invalid("The URL needs a host name.".to_owned(), None);
    };
    let (loopback, named_localhost) = match &host {
        url::Host::Ipv4(ip) => (ip.is_loopback(), false),
        url::Host::Ipv6(ip) => (ip.is_loopback(), false),
        url::Host::Domain(name) => (false, name.eq_ignore_ascii_case("localhost")),
    };
    let host = url.host_str().unwrap_or_default().to_owned();
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        "http" if named_localhost => {
            return UrlCheck::Invalid(
                "Plain http only reaches this machine by address: 127.0.0.1 or ::1.".to_owned(),
                Some("Write 127.0.0.1 in place of localhost.".to_owned()),
            );
        }
        "http" => {
            return UrlCheck::Invalid(
                "Plain http only reaches this machine: 127.0.0.1 or ::1.".to_owned(),
                Some(format!(
                    "Use https for {host}, or forward the port to 127.0.0.1."
                )),
            );
        }
        scheme => {
            return UrlCheck::Invalid(format!("{scheme}: is not a web address."), None);
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return UrlCheck::Invalid(
            "Leave the key out of the URL. Snout asks for it next.".to_owned(),
            None,
        );
    }
    if url.query().is_some() || url.fragment().is_some() {
        return UrlCheck::Invalid(
            "Remove the part after ? or #. The base URL ends at the path.".to_owned(),
            None,
        );
    }
    UrlCheck::Valid {
        scheme: url.scheme().to_owned(),
        host,
        path: url.path().to_owned(),
    }
}

/// The host name of a URL, for the account list.
pub(crate) fn host_of(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

/// Why the key field is showing an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeyError {
    Rejected(u16),
    Failed(String),
}

pub(crate) struct KeyEntry {
    pub account: usize,
    pub error: Option<KeyError>,
    text: Zeroizing<String>,
}

impl KeyEntry {
    pub fn new(account: usize) -> Self {
        Self {
            account,
            error: None,
            text: Zeroizing::default(),
        }
    }

    pub fn insert(&mut self, text: &str) {
        if !text.is_empty()
            && text
                .chars()
                .all(|ch| !ch.is_whitespace() && !ch.is_control())
            && self.text.len().saturating_add(text.len()) <= KEY_LIMIT
        {
            // Reserve the full buffer before writing the first secret byte.
            if self.text.capacity() < KEY_LIMIT {
                self.text.reserve(KEY_LIMIT);
            }
            self.text.push_str(text);
            self.error = None;
        }
    }

    pub fn backspace(&mut self) {
        self.text.pop();
        self.error = None;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.error = None;
    }

    /// How many characters the key has, so the user can tell a paste landed.
    pub fn char_count(&self) -> usize {
        self.text.chars().count()
    }

    /// A copy of the key for one connection attempt. The entry keeps its text
    /// so a refused key can be fixed instead of typed again.
    pub fn secret(&self) -> Option<SecretString> {
        (!self.text.is_empty()).then(|| SecretString::new(self.text.as_str()))
    }
}

/// The reason phrase for a status that refuses a key.
pub(crate) fn status_text(status: u16) -> String {
    match status {
        400 => "400 Bad Request".to_owned(),
        401 => "401 Unauthorized".to_owned(),
        403 => "403 Forbidden".to_owned(),
        404 => "404 Not Found".to_owned(),
        status => format!("HTTP {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyEntry, UrlCheck, check_url, host_of};

    #[test]
    fn base_urls_follow_the_keyring_rules() {
        assert_eq!(check_url("  "), UrlCheck::Empty);
        assert!(matches!(
            check_url("https://ws-1.example.com/compatible-mode/v1"),
            UrlCheck::Valid { host, path, .. }
                if host == "ws-1.example.com" && path == "/compatible-mode/v1"
        ));
        assert!(matches!(
            check_url("http://127.0.0.1:8000/v1"),
            UrlCheck::Valid { .. }
        ));
        assert!(matches!(
            check_url("http://localhost:11434/v1"),
            UrlCheck::Invalid(_, Some(hint)) if hint.contains("127.0.0.1")
        ));
        assert!(matches!(
            check_url("http://[::1]:8000/v1"),
            UrlCheck::Valid { .. }
        ));
        let UrlCheck::Invalid(reason, Some(hint)) = check_url("http://10.0.4.12:8000/v1") else {
            panic!("plain http to another machine must be refused");
        };
        assert!(reason.starts_with("Plain http only reaches this machine"));
        assert_eq!(
            hint,
            "Use https for 10.0.4.12, or forward the port to 127.0.0.1."
        );
        assert!(matches!(
            check_url("https://user:pw@example.com/v1"),
            UrlCheck::Invalid(..)
        ));
        assert!(matches!(
            check_url("https://example.com/v1?key=1"),
            UrlCheck::Invalid(..)
        ));
        assert!(matches!(check_url("example.com"), UrlCheck::Invalid(..)));
        assert_eq!(
            host_of("http://127.0.0.1:8000/v1").as_deref(),
            Some("127.0.0.1:8000")
        );
        assert_eq!(
            host_of("https://api.anthropic.com").as_deref(),
            Some("api.anthropic.com")
        );
    }

    #[test]
    fn key_entry_counts_characters_and_keeps_its_text_after_a_try() {
        let mut entry = KeyEntry::new(1);
        entry.insert("dummy-key");
        entry.insert("ignored\ninput");
        entry.backspace();
        assert_eq!(entry.char_count(), 8);
        let key = entry.secret().unwrap();
        assert_eq!(key.expose(), "dummy-ke");
        assert_eq!(entry.char_count(), 8);
        entry.error = Some(super::KeyError::Rejected(401));
        entry.insert("\n");
        assert!(entry.error.is_some());
        entry.insert("x");
        assert!(entry.error.is_none());
        entry.error = Some(super::KeyError::Rejected(401));
        entry.clear();
        assert_eq!(entry.char_count(), 0);
        assert!(entry.secret().is_none());
        assert!(entry.error.is_none());
    }
}
