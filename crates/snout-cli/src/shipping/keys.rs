//! Files that look like they hold a key, which a commit leaves out.

use std::path::Path;

/// How the tokens of common services start, and how long one is at least.
const TOKENS: [(&str, usize); 9] = [
    ("sk-ant-", 24),
    ("sk-proj-", 24),
    ("ghp_", 30),
    ("gho_", 30),
    ("github_pat_", 40),
    ("glpat-", 20),
    ("xoxb-", 24),
    ("AKIA", 20),
    ("AIza", 39),
];

/// Whether the name of `path` says it holds a key.
pub(super) fn is_key_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    // Examples of an environment file are there to be committed.
    let example = [".example", ".sample", ".template", ".dist"]
        .iter()
        .any(|end| name.ends_with(end));
    !example && crate::tools::fs::is_secret_path(path)
}

/// Whether `text` holds what looks like a real key.
pub(super) fn holds_key(text: &str) -> bool {
    if text
        .lines()
        .any(|line| line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----"))
    {
        return true;
    }
    text.split(|char: char| !(char.is_ascii_alphanumeric() || matches!(char, '-' | '_')))
        .any(|word| {
            TOKENS
                .iter()
                .any(|(start, length)| word.starts_with(start) && word.len() >= *length)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_told_from_code_about_keys() {
        for name in [".env.local", "certs/site.pem", "id_ed25519"] {
            assert!(is_key_file(Path::new(name)), "{name}");
        }
        for name in [".env.example", "src/tokens.rs", "README.md"] {
            assert!(!is_key_file(Path::new(name)), "{name}");
        }
        let token = format!("KEY=\"ghp_{}\"", "a1".repeat(18));
        assert!(holds_key(&token));
        let pem = ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat();
        assert!(holds_key(&pem));
        for code in [
            "let api_key: SecretString = read();",
            "token.starts_with(\"ghp_\")",
            "password = prompt()",
        ] {
            assert!(!holds_key(code), "{code}");
        }
    }
}
