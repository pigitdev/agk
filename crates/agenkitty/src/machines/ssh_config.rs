//! Read-only parser for `~/.ssh/config` host aliases.
//!
//! Used by `/machines` to complete the Host field from the user's existing SSH
//! setup and to show each alias's resolved `user@host` address.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// One concrete `Host` alias found in `~/.ssh/config`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshHostEntry {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
}

impl SshHostEntry {
    /// Human-readable address as shown in `/machines` (e.g. `mambisi@build-box`,
    /// `ops@gpu-1.lan`, or `build-box`).
    pub fn display_address(&self) -> String {
        let host = self.hostname.as_deref().unwrap_or(&self.alias);
        let base = match &self.user {
            Some(user) => format!("{user}@{host}"),
            None => host.to_owned(),
        };
        match self.port {
            Some(port) if port != 22 => format!("{base}:{port}"),
            _ => base,
        }
    }
}

/// Where the user's SSH config lives under `home` (`~/.ssh/config`).
pub fn ssh_config_path(home: &Path) -> PathBuf {
    home.join(".ssh").join("config")
}

/// Load concrete `Host` entries from `path`, following any `Include` files
/// relative to `path`'s parent directory. Missing or unreadable files yield an
/// empty list rather than failing `/machines`.
pub fn load_ssh_config(path: &Path) -> Vec<SshHostEntry> {
    let mut visited = HashSet::new();
    let mut entries = Vec::new();
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    load_recursive(path, base_dir, &mut visited, &mut entries);
    dedup_entries(entries)
}

/// Parse concrete `Host` entries from SSH config text (without reading `Include`
/// files on disk).
pub fn parse_ssh_config(text: &str) -> Vec<SshHostEntry> {
    let entries = parse_text_with_includes(text)
        .into_iter()
        .filter_map(|item| match item {
            Item::Host(entry) => Some(entry),
            Item::Include(_) => None,
        })
        .collect();
    dedup_entries(entries)
}

/// One line of meaning in an SSH config, in file order. `ssh` reads an
/// `Include` where it stands and keeps the first value it sees, so order
/// decides which `User` or `HostName` wins.
enum Item {
    Host(SshHostEntry),
    Include(String),
}

/// Resolve the display address for a machine's `host` field using `~/.ssh/config`.
pub fn resolve_display_address(host: &str, entries: &[SshHostEntry]) -> String {
    if let Some(entry) = entries.iter().find(|entry| entry.alias == host) {
        return entry.display_address();
    }
    host.to_owned()
}

fn load_recursive(
    path: &Path,
    ssh_dir: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<SshHostEntry>,
) {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    for item in parse_text_with_includes(&text) {
        match item {
            Item::Host(entry) => out.push(entry),
            Item::Include(pattern) => {
                for included in expand_include(&pattern, ssh_dir) {
                    load_recursive(&included, ssh_dir, visited, out);
                }
            }
        }
    }
}

fn parse_text_with_includes(text: &str) -> Vec<Item> {
    // Entries stay editable while their block is read; `order` keeps each
    // entry's place among the includes by index.
    enum Slot {
        Host(usize),
        Include(String),
    }
    let mut entries: Vec<SshHostEntry> = Vec::new();
    let mut order: Vec<Slot> = Vec::new();
    let mut active_indices: Vec<usize> = Vec::new();
    let mut in_match = false;

    for raw_line in text.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((keyword, value)) = split_directive(line) else {
            continue;
        };
        if keyword.eq_ignore_ascii_case("include") {
            for token in split_tokens(value) {
                if !token.is_empty() {
                    order.push(Slot::Include(token));
                }
            }
            continue;
        }
        if keyword.eq_ignore_ascii_case("match") {
            active_indices.clear();
            in_match = true;
            continue;
        }
        if keyword.eq_ignore_ascii_case("host") {
            in_match = false;
            active_indices.clear();
            for pattern in split_tokens(value) {
                if is_concrete_alias(&pattern) {
                    let index = entries.len();
                    entries.push(SshHostEntry {
                        alias: pattern,
                        hostname: None,
                        user: None,
                        port: None,
                    });
                    order.push(Slot::Host(index));
                    active_indices.push(index);
                }
            }
            continue;
        }
        if in_match || active_indices.is_empty() {
            continue;
        }
        let Some(first_value) = split_tokens(value).into_iter().next() else {
            continue;
        };
        if keyword.eq_ignore_ascii_case("hostname") {
            for &index in &active_indices {
                if entries[index].hostname.is_none() {
                    entries[index].hostname = Some(first_value.clone());
                }
            }
        } else if keyword.eq_ignore_ascii_case("user") {
            for &index in &active_indices {
                if entries[index].user.is_none() {
                    entries[index].user = Some(first_value.clone());
                }
            }
        } else if keyword.eq_ignore_ascii_case("port")
            && let Ok(port) = first_value.parse::<u16>()
            && port > 0
        {
            for &index in &active_indices {
                if entries[index].port.is_none() {
                    entries[index].port = Some(port);
                }
            }
        }
    }

    let mut entries: Vec<Option<SshHostEntry>> = entries.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|slot| match slot {
            Slot::Host(index) => entries
                .get_mut(index)
                .and_then(Option::take)
                .map(Item::Host),
            Slot::Include(pattern) => Some(Item::Include(pattern)),
        })
        .collect()
}

fn dedup_entries(entries: Vec<SshHostEntry>) -> Vec<SshHostEntry> {
    let mut merged: Vec<SshHostEntry> = Vec::new();
    for entry in entries {
        if let Some(existing) = merged.iter_mut().find(|item| item.alias == entry.alias) {
            if existing.hostname.is_none() {
                existing.hostname = entry.hostname;
            }
            if existing.user.is_none() {
                existing.user = entry.user;
            }
            if existing.port.is_none() {
                existing.port = entry.port;
            }
        } else {
            merged.push(entry);
        }
    }
    merged
}

fn is_concrete_alias(pattern: &str) -> bool {
    !pattern.is_empty()
        && !pattern.starts_with('!')
        && !pattern.starts_with('-')
        && !pattern.contains('*')
        && !pattern.contains('?')
        && !pattern.chars().any(char::is_control)
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start();
    let split = trimmed.find(|ch: char| ch.is_whitespace() || ch == '=')?;
    let keyword = &trimmed[..split];
    let rest = trimmed[split..].trim_start();
    let value = rest.strip_prefix('=').map_or(rest, str::trim_start).trim();
    if keyword.is_empty() || value.is_empty() {
        return None;
    }
    Some((keyword, value))
}

fn split_tokens(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in value.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Expand a simple `Include` pattern (supporting `~/...`, relative paths under
/// `ssh_dir`, and a single `*` wildcard in the file name).
fn expand_include(pattern: &str, ssh_dir: &Path) -> Vec<PathBuf> {
    let resolved = if let Some(rest) = pattern.strip_prefix("~/") {
        let Some(home) = ssh_dir.parent() else {
            return Vec::new();
        };
        home.join(rest)
    } else {
        let candidate = Path::new(pattern);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            ssh_dir.join(candidate)
        }
    };

    let Some(file_name) = resolved.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    if !file_name.contains('*') && !file_name.contains('?') {
        return resolved.is_file().then_some(resolved).into_iter().collect();
    }
    let Some(dir) = resolved.parent() else {
        return Vec::new();
    };
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut matched: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| wildcard_matches(file_name, name))
        })
        .collect();
    matched.sort();
    matched
}

fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut backtrack) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            backtrack = ti;
        } else if let Some(star_index) = star {
            pi = star_index + 1;
            backtrack += 1;
            ti = backtrack;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_concrete_hosts_and_skips_wildcards_and_match_blocks() {
        let config = r#"
# Global defaults
Host *
    ServerAliveInterval 60
    IdentityFile ~/.ssh/id_ed25519

Host build-box
    User mambisi
    HostName build-box

Host gpu-1 gpu-backup *.lan !gpu-ignore
    User=ops
    HostName gpu-1.lan
    Port 2222

Match host mini
    User ignored

Host mini
    User pi
    HostName "mini.local" # inline comment
"#;
        let entries = parse_ssh_config(config);
        let aliases: Vec<&str> = entries.iter().map(|entry| entry.alias.as_str()).collect();
        assert_eq!(aliases, ["build-box", "gpu-1", "gpu-backup", "mini"]);
        assert_eq!(entries[0].display_address(), "mambisi@build-box");
        assert_eq!(entries[1].display_address(), "ops@gpu-1.lan:2222");
        assert_eq!(entries[3].display_address(), "pi@mini.local");
        assert_eq!(
            resolve_display_address("build-box", &entries),
            "mambisi@build-box"
        );
        assert_eq!(
            resolve_display_address("unlisted.example", &entries),
            "unlisted.example"
        );
    }

    #[test]
    fn follows_include_directives_and_guards_against_cycles() {
        let dir = tempfile::tempdir().unwrap();
        let ssh_dir = dir.path().join(".ssh");
        let conf_d = ssh_dir.join("config.d");
        fs::create_dir_all(&conf_d).unwrap();
        fs::write(
            ssh_dir.join("config"),
            "Include config.d/*.conf\n\nHost main-box\n  User alice\n",
        )
        .unwrap();
        fs::write(
            conf_d.join("work.conf"),
            "Include ../config\n\nHost build-box\n  User bob\n  HostName 10.0.0.5\n",
        )
        .unwrap();
        let entries = load_ssh_config(&ssh_dir.join("config"));
        let aliases: Vec<&str> = entries.iter().map(|entry| entry.alias.as_str()).collect();
        // The include comes first in the file, so its hosts come first.
        assert_eq!(aliases, ["build-box", "main-box"]);
        assert_eq!(entries[0].display_address(), "bob@10.0.0.5");
    }

    #[test]
    fn an_include_is_read_where_it_stands_so_the_first_value_wins() {
        let dir = tempfile::tempdir().unwrap();
        let ssh_dir = dir.path().join(".ssh");
        fs::create_dir_all(&ssh_dir).unwrap();
        fs::write(
            ssh_dir.join("early.conf"),
            "Host box
  User early
",
        )
        .unwrap();
        fs::write(
            ssh_dir.join("late.conf"),
            "Host box
  User late
  Port 2200
",
        )
        .unwrap();
        fs::write(
            ssh_dir.join("config"),
            "Include early.conf
Host box
  User middle
  HostName box.lan
Include late.conf
",
        )
        .unwrap();
        let entries = load_ssh_config(&ssh_config_path(dir.path()));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].display_address(), "early@box.lan:2200");
    }
}
