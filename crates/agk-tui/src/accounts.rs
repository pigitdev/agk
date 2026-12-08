use agk_primitives::SecretString;
use zeroize::Zeroizing;

const KEY_LIMIT: usize = 4096;

/// Credential status exposed to the terminal.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AccountAccess {
    NoKeyRequired,
    Environment,
    Configured,
    Keyring,
    Session,
    MissingKey,
}

/// Model and credential metadata supplied by the host.
pub struct Account {
    pub name: String,
    pub access: AccountAccess,
    pub key_variable: Option<String>,
    pub models: Vec<String>,
}

pub(crate) struct KeyEntry {
    pub account: usize,
    pub model: usize,
    text: Zeroizing<String>,
}

impl KeyEntry {
    pub fn new(account: usize, model: usize) -> Self {
        Self {
            account,
            model,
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
        }
    }

    pub fn backspace(&mut self) {
        self.text.pop();
    }

    pub fn mask(&self) -> String {
        "*".repeat(self.text.chars().count().min(40))
    }

    pub fn finish(self) -> Option<SecretString> {
        (!self.text.is_empty()).then(|| SecretString::new(self.text.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::KeyEntry;

    #[test]
    fn key_entry_mask_is_separate_from_the_secret() {
        let mut entry = KeyEntry::new(1, 0);
        entry.insert("dummy-key");
        entry.insert("ignored\ninput");
        entry.backspace();
        assert_eq!(entry.mask(), "********");
        let key = entry.finish().unwrap();
        assert_eq!(key.expose(), "dummy-ke");
    }
}
