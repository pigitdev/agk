//! A person's words become an item before the host is told. One
//! decision in the log accounts for every change to the task and item.

use anyhow::{Context as _, Result, ensure};

use super::book::{Book, Phase};
use super::engine::TaskEvents;
use super::log::RunEvent;
use super::prompt::in_full;
use super::{
    Absorbed, RunHandle, SteerId, SteerRead, Steerer, TaskId, TodoFrom, TodoId, TodoState,
};

impl Book {
    pub(super) fn notice(&self, steer: SteerId) -> Option<SteerRead> {
        let s = self.steers.get(&steer)?;
        let (Steerer::Person(by) | Steerer::Direct(by)) = &s.by else {
            return None;
        };
        Some(SteerRead {
            steer,
            agent: s.agent,
            task: s.task,
            by: by.clone(),
            text: s.text.clone(),
        })
    }

    pub(super) fn waiting(&self) -> Vec<SteerRead> {
        self.steers
            .iter()
            .filter(|(_, s)| s.read && s.taken.is_none() && matches!(s.by, Steerer::Person(_)))
            .filter_map(|(id, _)| self.notice(*id))
            .collect()
    }

    pub(super) fn read_steer(&mut self, steer: SteerId) {
        let Some(s) = self.steers.get_mut(&steer) else {
            return;
        };
        if std::mem::replace(&mut s.read, true) {
            return;
        }
        let Some(todo) = s.todo else { return };
        let from = match &s.by {
            Steerer::Person(by) => TodoFrom::Person {
                by: by.clone(),
                steer,
            },
            Steerer::Direct(by) => TodoFrom::Direct {
                by: by.clone(),
                steer,
            },
            Steerer::Host { todo: Some(basis) } => TodoFrom::Host {
                basis: basis.clone(),
            },
            Steerer::Host { todo: None } => return,
        };
        self.due.push_back(RunEvent::TodoAdded {
            announce: false,
            task: s.task,
            todo,
            text: s.text.clone(),
            from,
        });
    }

    pub(super) fn absorbed(&mut self, steer: SteerId, how: &Absorbed) {
        let Some(s) = self.steers.get_mut(&steer) else {
            return;
        };
        let Some(todo) = s.todo else { return };
        let task = s.task;
        let held = s.taken.replace(how.clone()).is_some();
        let Some(entry) = self.tasks.get_mut(&task) else {
            return;
        };
        let state = match how {
            Absorbed::Same if !held => return,
            Absorbed::Same => TodoState::Open,
            Absorbed::Conflict => TodoState::Held,
            Absorbed::Withdrawn { why } => TodoState::Dropped {
                reason: Some(why.clone()),
            },
            Absorbed::GoalChanged { goal, eval } => {
                entry.new.goal.clone_from(goal);
                entry.new.eval.clone_from(eval);
                if let Some(agent) = entry.agent {
                    let text = in_full(task, entry);
                    self.due.push_back(RunEvent::Steered {
                        steer: self.next_steer(),
                        agent,
                        task,
                        text,
                        by: Steerer::Host { todo: None },
                    });
                }
                TodoState::Absorbed
            }
            Absorbed::NewTask(new) => {
                let agent = entry.agent;
                if let Some(item) = entry.todos.iter().find(|t| t.id == todo).cloned() {
                    let next = self.next_task();
                    let mut new = new.clone();
                    new.origin = format!("steer {}", steer.0);
                    self.due.push_back(RunEvent::TaskAdded { task: next, new });
                    self.due.push_back(RunEvent::TodoAdded {
                        announce: false,
                        task: next,
                        todo: TodoId(1),
                        text: item.text,
                        from: item.from,
                    });
                    if let Some(agent) = agent {
                        self.due.push_back(RunEvent::Assigned { task: next, agent });
                    }
                }
                TodoState::Absorbed
            }
        };
        self.due
            .push_back(RunEvent::TodoMoved { task, todo, state });
    }
}

impl RunHandle {
    /// Tell the run what a person's steer meant. A conflict may be
    /// decided later. A new task returns its number.
    pub async fn absorb(&self, steer: SteerId, how: Absorbed) -> Result<Option<TaskId>> {
        let next = self.inner.record_with(|book| {
            let entry = book.steers.get(&steer).context("No such steer")?;
            ensure!(
                entry.read && matches!(entry.by, Steerer::Person(_)),
                "No person's words to take in"
            );
            ensure!(
                matches!(entry.taken, None | Some(Absorbed::Conflict)),
                "The steer was already taken in"
            );
            let task = book.task(entry.task).context("No such task")?;
            ensure!(
                !matches!(
                    task.phase,
                    Phase::Landed(_) | Phase::Landing | Phase::Dropped
                ) || matches!(how, Absorbed::Withdrawn { .. } | Absorbed::NewTask(_)),
                "The task is over or landing"
            );
            let next = match &how {
                Absorbed::NewTask(new) => {
                    ensure!(
                        !new.sentence.trim().is_empty() && !new.goal.trim().is_empty(),
                        "A task needs a sentence and a goal"
                    );
                    Some(book.next_task())
                }
                Absorbed::GoalChanged { goal, .. } => {
                    ensure!(!goal.trim().is_empty(), "A task needs a goal");
                    None
                }
                Absorbed::Withdrawn { why } => {
                    ensure!(!why.trim().is_empty(), "Withdrawing an item needs a reason");
                    None
                }
                _ => None,
            };
            Ok((RunEvent::Absorbed { steer, how }, next))
        })?;
        self.wake();
        Ok(next)
    }
}

impl TaskEvents {
    pub(super) async fn settled(&self, live: bool) -> bool {
        let mut updates = self.inner.updates.subscribe();
        while self
            .inner
            .book()
            .waiting()
            .iter()
            .any(|s| s.task == self.task)
        {
            if (live && !self.active.load(std::sync::atomic::Ordering::SeqCst))
                || updates.changed().await.is_err()
            {
                return false;
            }
        }
        true
    }
}
