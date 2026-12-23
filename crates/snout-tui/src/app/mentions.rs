use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

use super::search::Query;

const FILE_LIMIT: usize = 20_000;
const MATCH_LIMIT: usize = 12;

#[derive(Default)]
pub(super) struct Mentions {
    files: Vec<String>,
    pub choices: Vec<String>,
    pub selected: usize,
    pub scan: Option<JoinHandle<Vec<String>>>,
    pub query: Option<String>,
    dismissed: Option<String>,
    scanned_at: Option<Instant>,
}

impl Mentions {
    pub fn update(&mut self, workspace: &Path, token: Option<&str>) {
        if self.dismissed.as_deref() == token && token.is_some() {
            return;
        }
        self.dismissed = None;
        if token == self.query.as_deref() {
            return;
        }
        let opened = self.query.is_none() && token.is_some();
        self.query = token.map(str::to_owned);
        self.selected = 0;
        if opened
            && self.scan.is_none()
            && self
                .scanned_at
                .is_none_or(|at| at.elapsed() > Duration::from_secs(3))
        {
            let workspace = workspace.to_owned();
            self.scan = Some(tokio::task::spawn_blocking(move || {
                workspace_files(workspace)
            }));
        }
        self.filter();
    }

    pub fn dismiss(&mut self) {
        self.dismissed = self.query.take();
        self.choices.clear();
    }

    pub fn loaded(&mut self, files: Vec<String>) {
        self.scan = None;
        self.scanned_at = Some(Instant::now());
        self.files = files;
        self.filter();
        self.selected = self.selected.min(self.choices.len().saturating_sub(1));
    }

    fn filter(&mut self) {
        self.choices.clear();
        let Some(text) = &self.query else { return };
        if text.is_empty() {
            self.choices
                .extend(self.files.iter().take(MATCH_LIMIT).cloned());
            return;
        }
        let query = Query::new(text);
        let mut matches: Vec<_> = self
            .files
            .iter()
            .filter_map(|path| {
                let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
                Some((query.score(&[(name, 200), (path, 0)])?, path))
            })
            .collect();
        matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        self.choices.extend(
            matches
                .into_iter()
                .take(MATCH_LIMIT)
                .map(|(_, path)| path.clone()),
        );
    }
}

fn workspace_files(workspace: PathBuf) -> Vec<String> {
    let mut files: Vec<_> = ignore::WalkBuilder::new(&workspace)
        .hidden(true)
        .follow_links(false)
        .require_git(false)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            Some(
                entry
                    .path()
                    .strip_prefix(&workspace)
                    .ok()?
                    .to_str()?
                    .to_owned(),
            )
        })
        .take(FILE_LIMIT)
        .collect();
    files.sort_unstable();
    files
}
