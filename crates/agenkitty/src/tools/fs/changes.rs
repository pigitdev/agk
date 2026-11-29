use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use agk::server::AiToolContext;
use agk_core::ToolFileChange;

use super::common::{
    checked_descendant_target_path, checked_existing_entry_path, reject_secret_path,
};

/// An unavailable snapshot differs from a file that is absent. Skip the former
/// so a large, binary, or unreadable file never looks like an add or deletion.
enum Snapshot {
    Missing,
    Text(String),
}

impl Snapshot {
    fn read(root: &Path, path: &str, tool: &str) -> Option<Self> {
        let candidate = checked_descendant_target_path(root, path, tool).ok()?;
        match fs::symlink_metadata(&candidate) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Some(Self::Missing),
            Ok(info) if info.is_file() && info.len() <= ToolFileChange::MAX_TEXT_BYTES as u64 => {}
            _ => return None,
        }
        let file_path = checked_existing_entry_path(root, path, tool, false).ok()?;
        let file = open_snapshot(root, &file_path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(ToolFileChange::MAX_TEXT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > ToolFileChange::MAX_TEXT_BYTES || bytes.contains(&0) {
            return None;
        }
        String::from_utf8(bytes).ok().map(Self::Text)
    }

    fn text(self) -> Option<String> {
        match self {
            Self::Missing => None,
            Self::Text(text) => Some(text),
        }
    }
}

#[cfg(unix)]
fn open_snapshot(root: &Path, file: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};

    let relative = file.strip_prefix(root).map_err(std::io::Error::other)?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut parent = open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    let mut names = relative.iter().peekable();
    while let Some(name) = names.next() {
        if names.peek().is_none() {
            let file = openat(&parent, name, flags | OFlags::NONBLOCK, Mode::empty())?;
            return Ok(File::from(file));
        }
        parent = openat(&parent, name, flags | OFlags::DIRECTORY, Mode::empty())?;
    }
    Err(std::io::Error::from(ErrorKind::InvalidInput))
}

#[cfg(not(unix))]
fn open_snapshot(_root: &Path, file: &Path) -> std::io::Result<File> {
    File::open(file)
}

#[derive(Default)]
pub(crate) struct FileSnapshots(Vec<(String, Snapshot)>);

impl FileSnapshots {
    pub fn capture_tree(
        ctx: &AiToolContext,
        root: &Path,
        tool: &str,
        source: &str,
        targets: &[&str],
    ) -> Self {
        if !ctx.captures_file_changes() {
            return Self::default();
        }
        let Ok(directory) = checked_existing_entry_path(root, source, tool, false) else {
            return Self::capture(ctx, root, tool, targets.iter().copied());
        };
        if !directory.is_dir() {
            return Self::capture(ctx, root, tool, targets.iter().copied());
        }
        let mut paths = Vec::new();
        for suffix in tree_files(root, &directory, tool) {
            for target in targets {
                if let Some(path) = Path::new(target).join(&suffix).to_str() {
                    paths.push(path.to_owned());
                }
            }
        }
        Self::capture(ctx, root, tool, paths.iter().map(String::as_str))
    }

    pub fn capture<'a>(
        ctx: &AiToolContext,
        root: &Path,
        tool: &str,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        if !ctx.captures_file_changes() {
            return Self::default();
        }
        Self(
            paths
                .into_iter()
                .take(ToolFileChange::MAX_FILES)
                .filter_map(|path| {
                    Snapshot::read(root, path, tool).map(|before| (path.to_owned(), before))
                })
                .collect(),
        )
    }

    pub fn record(self, ctx: &AiToolContext, root: &Path, tool: &str) {
        ctx.record_file_changes(self.0.into_iter().filter_map(|(path, before)| {
            let new_text = Snapshot::read(root, &path, tool)?.text();
            let old_text = before.text();
            let path = root.join(path).to_str()?.to_owned();
            Some(ToolFileChange {
                path,
                old_text,
                new_text,
            })
        }));
    }
}

fn tree_files(root: &Path, tree: &Path, tool: &str) -> Vec<PathBuf> {
    const MAX_VISITED_ENTRIES: usize = 256;
    let mut folders = VecDeque::from([tree.to_path_buf()]);
    let mut files = Vec::new();
    let mut visited = 0;
    'walk: while let Some(folder) = folders.pop_front() {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        for entry in entries {
            visited += 1;
            if visited > MAX_VISITED_ENTRIES || files.len() == ToolFileChange::MAX_FILES {
                break 'walk;
            }
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            if reject_secret_path(relative, tool).is_err() {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                folders.push_back(path);
            } else if kind.is_file()
                && let Ok(suffix) = path.strip_prefix(tree)
            {
                files.push(suffix.to_path_buf());
            }
        }
    }
    files.sort();
    files
}
