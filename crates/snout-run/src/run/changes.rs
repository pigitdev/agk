//! A turn sees landings in log order. A look during the turn advances
//! only that turn's place. The next prompt still covers the whole turn.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;

use anyhow::{Context as _, Result, ensure};

use super::engine::TaskEvents;
use super::{AgentId, TaskId};
use crate::Working;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Landing {
    pub agent: Option<AgentId>,
    pub task: TaskId,
    pub sentence: String,
    pub commit: String,
    pub files: Vec<PathBuf>,
}

impl TaskEvents {
    async fn working(&self) -> Result<Vec<Working>> {
        let mut working = self
            .inner
            .host
            .workspaces
            .working(&self.inner.line, self.attempt)
            .await?;
        working.retain(|w| w.attempt.task != self.task.0 && w.attempt.agent != Some(self.agent.0));
        Ok(working)
    }

    pub(super) async fn others(&self, opening: bool) -> Result<String> {
        let _looking = self.looking.lock().await;
        let (through, mut paths) = {
            let book = self.inner.book();
            let since = if opening {
                book.agent(self.agent).context("No such agent")?.through
            } else {
                self.through.load(Ordering::SeqCst)
            };
            let mut paths = Vec::new();
            for landing in book
                .landings
                .iter()
                .skip(since)
                .filter(|l| l.agent != Some(self.agent))
            {
                for file in &landing.files {
                    paths.push((
                        landing.task,
                        landing.sentence.clone(),
                        file.clone(),
                        "landed",
                    ));
                }
            }
            (book.landings.len(), paths)
        };
        for w in self.working().await? {
            let task = TaskId(w.attempt.task);
            let sentence = self
                .inner
                .book()
                .task(task)
                .map(|t| t.new.sentence.clone())
                .unwrap_or_default();
            paths.push((task, sentence, w.path, "not landed"));
        }
        let mut text = String::new();
        if !paths.is_empty() {
            let own = self
                .inner
                .host
                .workspaces
                .changed(&self.inner.line, self.attempt)
                .await?;
            let since = if opening {
                "your last turn"
            } else {
                "you last looked"
            };
            let _ = write!(text, "Other agents have changed these files since {since}.");
            for (task, sentence, file, state) in paths {
                let _ = write!(
                    text,
                    "\n  {}  task {task} {sentence:?}  {state}",
                    file.display()
                );
                if own.contains(&file) {
                    text.push_str("  you changed this file too");
                }
            }
            text.push_str("\nYou may adjust your work now, or carry on and resolve it when your task is done.");
        }
        self.through.store(through, Ordering::SeqCst);
        Ok(text)
    }

    pub(super) async fn show(&self, task: TaskId, path: &Path) -> Result<String> {
        ensure!(
            task != self.task && path.components().all(|c| matches!(c, Component::Normal(_))),
            "Expected another task and a relative path"
        );
        let commit = self
            .inner
            .book()
            .landings
            .iter()
            .find(|l| {
                l.task == task
                    && l.agent != Some(self.agent)
                    && l.files.iter().any(|p| p.as_os_str() == path.as_os_str())
            })
            .map(|l| l.commit.clone());
        let spaces = &self.inner.host.workspaces;
        let line = &self.inner.line;
        if let Some(commit) = commit {
            return spaces.show(line, &commit, path).await;
        }
        let other = self
            .working()
            .await?
            .into_iter()
            .find(|w| w.attempt.task == task.0 && w.path.as_os_str() == path.as_os_str())
            .context("No such change")?;
        spaces.show_working(line, other.attempt, path).await
    }
}
