//! The list belongs to the task. Only the harness's own steps are
//! replaced when it sends a new list.

use std::fmt::Write as _;
use std::sync::{PoisonError, atomic::Ordering};

use anyhow::{Context as _, Result, ensure};

use super::book::{Book, Phase, TaskBook};
use super::engine::TaskEvents;
use super::log::RunEvent;
use super::{
    Basis, Owed, OwnStep, RunHandle, Steerer, Stopping, TaskId, TodoFrom, TodoId, TodoState,
};

/// The same path can change again between two stops. Some harnesses
/// report the files a tool wrote. For others compare the files named
/// by the workspace in the try's own folder.
#[derive(PartialEq, Eq)]
pub(super) struct Progress {
    items: u64,
    files: Vec<File>,
}

#[derive(PartialEq, Eq)]
struct File {
    path: std::path::PathBuf,
    size: Option<u64>,
    modified: Option<std::time::SystemTime>,
}

impl TaskBook {
    pub(super) fn list(&self, id: TaskId) -> String {
        let mut text = format!("Task {id}: {}\nTo do", self.new.sentence.trim());
        for item in &self.todos {
            let state = match &item.state {
                TodoState::Open => "open",
                TodoState::Doing => "doing",
                TodoState::Done => "done",
                TodoState::Held => "held",
                TodoState::Absorbed => "absorbed",
                TodoState::Dropped { .. } => "dropped",
            };
            let from = match &item.from {
                TodoFrom::Person { by, .. } | TodoFrom::Direct { by, .. } => {
                    format!("{by}, in your session")
                }
                TodoFrom::Host { .. } => "the host".to_owned(),
                TodoFrom::Engine(_) => "the engine closes this".to_owned(),
                TodoFrom::Agent => "yours".to_owned(),
            };
            let _ = write!(text, "\n  {}  {state}  {}  {from}", item.id.0, item.text);
            if let TodoState::Dropped { reason: Some(why) } = &item.state {
                let _ = write!(text, "  Reason: {why}");
            }
        }
        text
    }

    pub(super) fn open(&self) -> bool {
        self.todos.iter().any(|item| {
            !matches!(item.from, TodoFrom::Engine(_))
                && matches!(item.state, TodoState::Open | TodoState::Doing)
        })
    }
}

impl Book {
    pub(super) fn announce(&mut self, task: TaskId, todo: TodoId, text: &str) {
        if let Some(t) = self.task(task)
            && t.phase == Phase::Working
            && let Some(agent) = t.agent
        {
            self.due.push_back(RunEvent::Steered {
                steer: self.next_steer(),
                task,
                agent,
                by: Steerer::Host { todo: None },
                text: format!("To do, item {}: {text}", todo.0),
            });
        }
    }

    pub(super) fn owe(&mut self, task: TaskId, text: String, owed: Owed) {
        if let Some(t) = self.task(task) {
            self.due.push_back(RunEvent::TodoAdded {
                task,
                todo: TodoId(t.last_todo + 1),
                text,
                from: TodoFrom::Engine(owed),
                announce: false,
            });
        }
    }

    pub(super) fn close_owed(&mut self, task: TaskId, landed: bool) {
        if let Some(t) = self.tasks.get(&task) {
            for item in &t.todos {
                if let TodoFrom::Engine(owed) = &item.from
                    && matches!(owed, Owed::Conflict { .. }) == landed
                    && item.state != TodoState::Done
                {
                    self.due.push_back(RunEvent::TodoMoved {
                        task,
                        todo: item.id,
                        state: TodoState::Done,
                    });
                }
            }
        }
    }

    pub(super) fn rewrite(&mut self, task: TaskId, steps: &[(String, TodoState)]) {
        let Some(t) = self.tasks.get_mut(&task) else {
            return;
        };
        let old = std::mem::take(&mut t.own);
        let mut last = t.last_todo;
        let mut additions = String::new();
        for (index, (text, state)) in steps.iter().enumerate() {
            let item = old
                .get(index)
                .and_then(|id| t.todos.iter().find(|i| i.id == *id && i.text == *text));
            let (todo, before) = match item {
                Some(item) => (item.id, &item.state),
                None => {
                    last += 1;
                    let todo = TodoId(last);
                    let _ = writeln!(additions, "  {last}  {text}");
                    self.due.push_back(RunEvent::TodoAdded {
                        task,
                        todo,
                        text: text.clone(),
                        from: TodoFrom::Agent,
                        announce: false,
                    });
                    (todo, &TodoState::Open)
                }
            };
            t.own.push(todo);
            if state != before {
                self.due.push_back(RunEvent::TodoMoved {
                    task,
                    todo,
                    state: state.clone(),
                });
            }
        }
        for todo in old {
            if !t.own.contains(&todo) {
                self.due.push_back(RunEvent::TodoMoved {
                    task,
                    todo,
                    state: TodoState::Dropped { reason: None },
                });
            }
        }
        if !additions.is_empty()
            && let Some(agent) = t.agent
        {
            self.due.push_back(RunEvent::Steered {
                steer: self.next_steer(),
                task,
                agent,
                by: Steerer::Host { todo: None },
                text: format!("Your new items on task {task}\n{additions}"),
            });
        }
    }
}

impl RunHandle {
    /// Give the task an item, with the host's basis for it.
    pub async fn todo(&self, task: TaskId, text: String, basis: Basis) -> Result<TodoId> {
        ensure!(!text.trim().is_empty(), "An item needs words");
        let id = self.inner.record_with(|book| {
            let entry = book.task(task).context("No such task")?;
            ensure!(
                !matches!(
                    entry.phase,
                    Phase::Landing | Phase::Landed(_) | Phase::Dropped
                ),
                "The task is over or landing"
            );
            let todo = TodoId(entry.last_todo + 1);
            Ok((
                RunEvent::TodoAdded {
                    task,
                    todo,
                    text,
                    from: TodoFrom::Host { basis },
                    announce: true,
                },
                todo,
            ))
        })?;
        self.wake();
        Ok(id)
    }
}

impl TaskEvents {
    pub(super) fn current<'a>(&self, book: &'a Book) -> Result<&'a TaskBook> {
        let task = book.task(self.task).context("No such task")?;
        ensure!(
            self.active.load(Ordering::SeqCst)
                && book.holds(self.agent, self.task)
                && task.phase == Phase::Working
                && task.attempt == self.attempt.number,
            "The turn is over"
        );
        Ok(task)
    }

    pub(super) fn with_list(&self, prompt: String) -> String {
        let book = self.inner.book();
        let Some(task) = book.task(self.task) else {
            return prompt;
        };
        if task.todos.is_empty() {
            return prompt;
        }
        let list = task.list(self.task);
        // Keep the failing command as the heading of a retry.
        if let Some((heading, rest)) = prompt.split_once("\n\n")
            && matches!(task.notes.first(),Some(super::book::Note::EvalFailed{command,..}) if heading.starts_with(&format!("`{command}`")))
        {
            return format!("{heading}\n\n{list}\n\n{rest}");
        }
        format!("{list}\n\n{prompt}")
    }

    pub(super) fn restore(&self) {
        self.keep(self.inner.record_with(|book| {
            let text = self.current(book)?.list(self.task);
            Ok((
                RunEvent::Steered {
                    steer: book.next_steer(),
                    agent: self.agent,
                    task: self.task,
                    by: Steerer::Host { todo: None },
                    text,
                },
                (),
            ))
        }));
    }

    pub(super) fn keep(&self, result: Result<()>) {
        if let Err(error) = result {
            *self.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
        }
    }

    pub(super) fn steps(&self, steps: &[OwnStep]) {
        self.keep(self.inner.record_with(|book| {
            self.current(book)?;
            ensure!(
                steps.iter().all(|s| !s.text.trim().is_empty()
                    && matches!(
                        s.state,
                        TodoState::Open | TodoState::Doing | TodoState::Done
                    )),
                "Invalid step"
            );
            let steps = steps
                .iter()
                .map(|s| (s.text.clone(), s.state.clone()))
                .collect();
            Ok((
                RunEvent::OwnSteps {
                    task: self.task,
                    steps,
                },
                (),
            ))
        }));
    }

    pub(super) async fn check_list(&self) -> Option<Stopping> {
        let mut paths = match self
            .inner
            .host
            .workspaces
            .changed(&self.inner.line, self.attempt)
            .await
        {
            Ok(paths) => paths,
            Err(error) => {
                self.keep(Err(error));
                Vec::new()
            }
        };
        paths.sort();
        let root = self.folder.canonicalize().ok();
        let files = paths
            .into_iter()
            .map(|path| {
                let metadata = root.as_ref().and_then(|root| {
                    if !path
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                    {
                        return None;
                    }
                    let file = root.join(&path);
                    if !file.parent()?.canonicalize().ok()?.starts_with(root) {
                        return None;
                    }
                    file.symlink_metadata().ok()
                });
                File {
                    path,
                    size: metadata.as_ref().map(|m| m.len()),
                    modified: metadata.and_then(|m| m.modified().ok()),
                }
            })
            .collect();
        let book = self.inner.book();
        let Ok(task) = self.current(&book) else {
            return Some(Stopping::CarryOn("This turn is over.".into()));
        };
        // A steer may have arrived while the workspaces answer was reading files.
        if book.unread(self.task).next().is_some()
            || book.waiting().iter().any(|s| s.task == self.task)
        {
            return None;
        }
        let todos = task.list(self.task);
        let mut previous = self.previous.lock().unwrap_or_else(PoisonError::into_inner);
        if !task.open() {
            *previous = None;
            return Some(Stopping::Check {
                goal: task.new.goal.clone(),
                todos,
            });
        }
        let now = Progress {
            items: task.progress,
            files,
        };
        if previous.as_ref() == Some(&now)
            && let Some(stop) = self
                .blocked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
        {
            let _ = stop.send(());
        }
        *previous = Some(now);
        Some(Stopping::CarryOn(format!(
            "Finish or drop the open items before stopping.\n\n{todos}"
        )))
    }
}
