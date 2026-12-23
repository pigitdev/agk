//! Starting a run, and the handle its host keeps to add agents and tasks,
//! answer its cards, and pause or stop it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use futures::channel::mpsc;
use futures::future::BoxFuture;

use super::book::{Book, Phase};
use super::engine::{Inner, drive};
use super::log::{CardKind, DROP_IT, RunEvent, RunLog, TRY_AGAIN};
use super::records::{AgentChange, AgentId, Eval, NewAgent, NewTask, Status, TaskChange, TaskId};
use crate::harness::{AgentHarness, Checker, RunWatcher};
use crate::workspaces::{HostLog, Line, LineStart, Workspaces};

/// What a run asks of its host.
#[derive(Clone)]
pub struct RunHost {
    /// The harnesses that run agents' turns, by the key an agent names.
    pub harnesses: HashMap<String, Arc<dyn AgentHarness>>,
    /// Where tries work and how their work lands.
    pub workspaces: Arc<dyn Workspaces>,
    /// Runs the eval's commands.
    pub checker: Arc<dyn Checker>,
    /// Hears the run's status as it changes.
    pub watcher: Arc<dyn RunWatcher>,
}

/// How to start a run, or start it again.
#[derive(Clone, Debug)]
pub struct RunStart {
    /// The person's own checkout.
    pub workspace: PathBuf,
    /// The line the run adopts and lands on, which exists already.
    pub line: String,
    /// What names the run among the workspace's runs; its folders are made
    /// under it.
    pub key: String,
    /// The session its agents' work belongs to, when it has one.
    pub session: Option<String>,
    /// The run's log. The eval's output goes in a folder `evals` beside it.
    pub log: PathBuf,
    /// What the run allows each task before it moves on.
    pub limits: super::Limits,
}

/// Start a run, or carry on the one its log holds. Returns its handle and
/// its loop, which the host drives until it ends: when the run is paused or
/// stopped, or its handles are gone and nothing is left to do.
pub async fn start(
    host: RunHost,
    start: RunStart,
) -> Result<(RunHandle, BoxFuture<'static, Result<()>>)> {
    begin(host, start, None, None).await
}

/// Start a run with the host that answers its agents' questions.
/// Tool approvals still go to the person's cards.
pub async fn start_with_answerer(
    host: RunHost,
    start: RunStart,
    answerer: Arc<dyn super::Answerer>,
) -> Result<(RunHandle, BoxFuture<'static, Result<()>>)> {
    begin(host, start, Some(answerer), None).await
}

/// Start a run with an eval service chosen by its host. Without one, a
/// batch uses local slots and the host's checker.
pub async fn start_with_evals(
    host: RunHost,
    start: RunStart,
    answerer: Option<Arc<dyn super::Answerer>>,
    evals: Arc<dyn crate::Evals>,
) -> Result<(RunHandle, BoxFuture<'static, Result<()>>)> {
    ensure!(
        host.workspaces.batches().is_some(),
        "An eval service needs pinned candidates"
    );
    begin(host, start, answerer, Some(evals)).await
}

/// The slow limit a run's wait for an eval must outlast: its eval
/// service's when the service says, else the host checker's.
pub(super) fn slow_limit(host: &RunHost, service: Option<&dyn crate::Evals>) -> Result<Duration> {
    service
        .and_then(crate::Evals::slow_limit)
        .or_else(|| host.checker.settings().slow_limit)
        .context("A run needs a slow limit for its evals")
}

async fn begin(
    host: RunHost,
    start: RunStart,
    answerer: Option<Arc<dyn super::Answerer>>,
    service: Option<Arc<dyn crate::Evals>>,
) -> Result<(RunHandle, BoxFuture<'static, Result<()>>)> {
    start.limits.check(slow_limit(&host, service.as_deref())?)?;
    let log = RunLog::new(start.log.clone());
    let mut book = Book::read(log.read()?);
    let add = |book: &mut Book, event: RunEvent| -> Result<()> {
        log.add(&event)?;
        book.apply(&event);
        Ok(())
    };
    book.finish_writing(&log)?;
    let fresh = book.begun.is_none();
    match &book.begun {
        Some(begun) => ensure!(
            begun.line == start.line && begun.workspace == start.workspace,
            "{} is the log of a run on {}, not {}",
            log.path().display(),
            begun.line,
            start.line
        ),
        None => add(
            &mut book,
            RunEvent::Started {
                workspace: start.workspace.clone(),
                line: start.line.clone(),
                key: start.key.clone(),
                session: start.session.clone(),
            },
        )?,
    }
    let host_log = {
        let log = log.clone();
        HostLog::new(move |record| {
            log.add(&RunEvent::Host {
                kind: record.kind.clone(),
                body: record.body.clone(),
            })
        })
    };
    let line = match book.adopted.clone() {
        Some((base, folder)) => Line {
            workspace: start.workspace.clone(),
            name: start.line.clone(),
            base,
            folder,
            log: host_log,
        },
        None => {
            let line = host
                .workspaces
                .adopt(&LineStart {
                    workspace: start.workspace.clone(),
                    name: start.line.clone(),
                    base: None,
                    key: start.key.clone(),
                    log: host_log,
                })
                .await?;
            add(
                &mut book,
                RunEvent::Adopted {
                    base: line.base.clone(),
                    folder: line.folder.clone(),
                },
            )?;
            line
        }
    };
    if !fresh {
        add(&mut book, RunEvent::Resumed)?;
    }
    host.workspaces.recover(&line, &book.host).await?;
    let session = book.begun.as_ref().and_then(|begun| begun.session.clone());
    let evals = start
        .log
        .parent()
        .map_or_else(|| PathBuf::from("evals"), |folder| folder.join("evals"));
    let mut inner = Inner::new(host, line, session, log, evals, book, answerer);
    inner.service = service;
    inner.limits = start.limits;
    let inner = Arc::new(inner);
    inner.tell();
    let waiting = inner.book().waiting();
    for read in waiting {
        inner.host.watcher.steer_read(&read);
    }
    let (wake, woken) = mpsc::unbounded();
    let driver = Box::pin(drive(inner.clone(), woken));
    Ok((RunHandle { inner, wake }, driver))
}

/// What a host keeps of a run: it adds agents and tasks, answers cards, and
/// pauses or stops the run. Clones share the run.
#[derive(Clone)]
pub struct RunHandle {
    pub(super) inner: Arc<Inner>,
    wake: mpsc::UnboundedSender<()>,
}

impl RunHandle {
    /// How the run stands now.
    #[must_use]
    pub fn status(&self) -> Status {
        self.inner.book().status(&self.inner.line.name)
    }

    /// The line the run lands on.
    #[must_use]
    pub fn line(&self) -> &Line {
        &self.inner.line
    }

    /// Add an agent, idle until a task is assigned to it. Refused without a
    /// name or a model, with a name another agent that hasn't ended has, or
    /// with a harness the host doesn't have.
    pub async fn add_agent(&self, agent: NewAgent) -> Result<AgentId> {
        ensure!(!agent.name.trim().is_empty(), "An agent needs a name");
        ensure!(
            self.inner.host.harnesses.contains_key(&agent.harness),
            "There is no harness named {}",
            agent.harness
        );
        ensure!(!agent.model.trim().is_empty(), "An agent needs a model");
        let id = self.inner.record_with(|book| {
            ensure!(
                !book.named(&agent.name, None),
                "An agent is named {} already",
                agent.name.trim()
            );
            let id = book.next_agent();
            Ok((
                RunEvent::AgentAdded {
                    agent: id,
                    new: agent,
                },
                id,
            ))
        })?;
        self.wake();
        Ok(id)
    }

    /// Change an agent. A turn under way keeps what it started with; the
    /// agent's next turn takes the change. Refused for an agent that has
    /// ended, for an empty name or model, and for a name another agent that
    /// hasn't ended has.
    pub async fn change_agent(&self, agent: AgentId, change: AgentChange) -> Result<()> {
        if let Some(name) = &change.name {
            ensure!(!name.trim().is_empty(), "An agent needs a name");
        }
        if let Some(model) = &change.model {
            ensure!(!model.trim().is_empty(), "An agent needs a model");
        }
        self.inner.record_with(|book| {
            let book_agent = book
                .agent(agent)
                .with_context(|| format!("There is no agent {agent}"))?;
            ensure!(!book_agent.ended, "Agent {agent} has ended");
            if let Some(name) = &change.name {
                ensure!(
                    !book.named(name, Some(agent)),
                    "An agent is named {} already",
                    name.trim()
                );
            }
            Ok((RunEvent::AgentChanged { agent, change }, ()))
        })
    }

    /// End an agent. Its turn under way stops, and its conversation stays
    /// to be read. Each task it held that isn't over goes back to the queue
    /// with no agent, its cards gone; the try it had open keeps its work
    /// under the name a try set aside takes, which the task's next agent
    /// hears of. Refused while one of its tasks is landing.
    pub async fn end_agent(&self, agent: AgentId) -> Result<()> {
        let ended = self
            .inner
            .book()
            .agent(agent)
            .is_some_and(|book_agent| book_agent.ended);
        if ended {
            return Ok(());
        }
        let (open, cards) = self.inner.record_with(|book| {
            ensure!(book.agent(agent).is_some(), "There is no agent {agent}");
            ensure!(
                !book.direct.work.contains_key(&agent),
                "Land, hand over or discard this agent's direct work first."
            );
            let held = book.held(agent);
            if let Some(landing) = held.iter().find(|task| {
                book.task(**task)
                    .is_some_and(|book_task| book_task.phase == Phase::Landing)
            }) {
                bail!("Agent {agent}'s task {landing} is landing; end it once it has landed");
            }
            let open = book.open_try(agent);
            let saved = open
                .filter(|(task, _)| book.task(*task).is_some_and(|book_task| book_task.told))
                .map(|(_, attempt)| {
                    self.inner
                        .host
                        .workspaces
                        .aside_name(&self.inner.line, attempt)
                });
            let cards = book.cards_about(&held);
            Ok((
                RunEvent::AgentEnded { agent, saved },
                (open.map(|(task, _)| task), cards),
            ))
        })?;
        {
            let mut asks = self.inner.asks();
            for card in cards {
                asks.remove(&card);
            }
        }
        let worker = open.and_then(|task| {
            self.inner
                .workers()
                .get(&task)
                .filter(|worker| worker.agent == agent)
                .cloned()
        });
        if let Some(worker) = worker {
            worker.abort.abort();
        }
        self.wake();
        Ok(())
    }

    /// Add a task, queued until it is assigned. Refused with no sentence or
    /// no goal, and for one that waits for a task that isn't there.
    pub async fn add_task(&self, task: NewTask) -> Result<TaskId> {
        ensure!(!task.sentence.trim().is_empty(), "A task needs a sentence");
        ensure!(!task.goal.trim().is_empty(), "A task needs a goal");
        self.admit(&task.eval)?;
        let id = self.inner.record_with(|book| {
            let id = book.next_task();
            if let Some(after) = task.after {
                book.may_wait(id, after)?;
            }
            Ok((
                RunEvent::TaskAdded {
                    task: id,
                    new: task,
                },
                id,
            ))
        })?;
        self.wake();
        Ok(id)
    }

    /// Refused when the checker won't run one of `eval`'s commands.
    fn admit(&self, eval: &Eval) -> Result<()> {
        for command in &eval.commands {
            if let Err(why) = self.inner.host.checker.admit(command) {
                bail!("`{command}` can't run here: {why}");
            }
        }
        Ok(())
    }

    /// Change a task. Its agent hears of it once its turn under way ends.
    /// Refused for a task that has landed, is landing or was dropped, and
    /// for an empty goal.
    pub async fn change_task(&self, task: TaskId, change: TaskChange) -> Result<()> {
        if let Some(goal) = &change.goal {
            ensure!(!goal.trim().is_empty(), "A task needs a goal");
        }
        if let Some(sentence) = &change.sentence {
            ensure!(!sentence.trim().is_empty(), "A task needs a sentence");
        }
        if let Some(eval) = &change.eval {
            self.admit(eval)?;
        }
        self.inner.record_with(|book| {
            let book_task = book
                .task(task)
                .with_context(|| format!("There is no task {task}"))?;
            ensure!(
                !book.batches.proposals.contains_key(&task),
                "This task awaits a landing decision"
            );
            match book_task.phase {
                Phase::Landing => bail!("Task {task} is landing"),
                Phase::Landed(_) => bail!("Task {task} has landed"),
                Phase::Dropped => bail!("Task {task} was dropped"),
                _ => {
                    if let Some(Some(after)) = change.after {
                        ensure!(
                            book_task.phase == Phase::Queued,
                            "Task {task} has started, so it waits for nothing"
                        );
                        book.may_wait(task, after)?;
                    }
                    Ok((RunEvent::TaskChanged { task, change }, ()))
                }
            }
        })?;
        self.wake();
        Ok(())
    }

    /// Drop a task. A turn under way on it stops, and its try is closed with
    /// its work kept. Refused for a task that has landed or is landing.
    pub async fn drop_task(&self, task: TaskId) -> Result<()> {
        let dropped = self
            .inner
            .book()
            .task(task)
            .is_some_and(|book_task| book_task.phase == Phase::Dropped);
        if dropped {
            return Ok(());
        }
        let open = self.inner.record_with(|book| {
            let book_task = book
                .task(task)
                .with_context(|| format!("There is no task {task}"))?;
            let open = match book_task.phase {
                Phase::Landing => bail!("Task {task} is landing"),
                Phase::Landed(_) => bail!("Task {task} has landed"),
                Phase::Queued => book_task.released.is_some(),
                _ => true,
            };
            Ok((RunEvent::TaskDropped { task }, open))
        })?;
        let worker = self.inner.workers().get(&task).cloned();
        match worker {
            // The loop puts its try away once it has stopped.
            Some(worker) => worker.abort.abort(),
            None if open => self.inner.put_away(task).await?,
            None => {}
        }
        self.wake();
        Ok(())
    }

    /// Give a task to an agent. It waits behind the agent's earlier tasks,
    /// in the order they were assigned. Refused for a task under way with
    /// another agent, one that is over, and an agent that has ended.
    pub async fn assign(&self, task: TaskId, agent: AgentId) -> Result<()> {
        let already = self
            .inner
            .book()
            .task(task)
            .is_some_and(|book_task| book_task.agent == Some(agent));
        if already {
            return Ok(());
        }
        let worker = self.inner.workers().get(&task).map(|worker| worker.agent);
        self.inner.record_with(|book| {
            let book_agent = book
                .agent(agent)
                .with_context(|| format!("There is no agent {agent}"))?;
            ensure!(!book_agent.ended, "Agent {agent} has ended");
            ensure!(!book.direct.held(agent), "This agent is held for a person.");
            // The worker of an agent that ended is only stopping.
            let working = worker.is_some_and(|worker| {
                book.agent(worker)
                    .is_some_and(|worker_agent| !worker_agent.ended)
            });
            let book_task = book
                .task(task)
                .with_context(|| format!("There is no task {task}"))?;
            match book_task.phase {
                Phase::Landed(_) => bail!("Task {task} has landed"),
                Phase::Dropped => bail!("Task {task} was dropped"),
                Phase::Queued if !working => Ok((RunEvent::Assigned { task, agent }, ())),
                _ => bail!(
                    "Task {task} is under way with agent {}",
                    book_task
                        .agent
                        .map_or_else(String::new, |agent| agent.to_string())
                ),
            }
        })?;
        self.wake();
        Ok(())
    }

    /// Start no new turn. The run stops once the turns under way end, and a
    /// later start carries on.
    pub fn pause(&self) {
        if self.inner.pause()
            && let Err(error) = self.inner.record(RunEvent::Paused)
        {
            tracing::warn!(%error, "the run's pause wasn't written");
        }
        self.wake();
    }

    /// Stop the turns under way now. A later start carries on, with each
    /// turn that was under way started again.
    pub fn stop(&self) {
        if self.inner.stop() {
            // A landing owns the folder until close returns. Stopping
            // the checkout in close can leave the index locked when the
            // next run opens that same folder.
            let workers = self.inner.workers().clone();
            for (task, worker) in workers {
                if !self
                    .inner
                    .book()
                    .task(task)
                    .is_some_and(|t| matches!(t.phase, Phase::Landing | Phase::Landed(_)))
                {
                    worker.abort.abort();
                }
            }
            self.inner.asks().clear();
            if let Err(error) = self.inner.record(RunEvent::Stopped) {
                tracing::warn!(%error, "the run's stop wasn't written");
            }
        }
        self.wake();
    }

    /// Answer a card with the index of one of its choices.
    pub async fn answer(&self, card: u64, choice: usize) -> Result<()> {
        self.answer_card(card, choice, None).await
    }

    /// Return the proposed change with the person's instruction for
    /// the next try. The instruction and the refusal are one record.
    pub async fn return_proposal(&self, card: u64, instruction: String) -> Result<()> {
        ensure!(
            !instruction.trim().is_empty(),
            "Tell the agent what to do next"
        );
        self.answer_card(card, 1, Some(instruction)).await
    }

    async fn answer_card(
        &self,
        card: u64,
        choice: usize,
        instruction: Option<String>,
    ) -> Result<()> {
        let (task, kind) = self.inner.record_with(|book| {
            let (open, kind) = book
                .card(card)
                .with_context(|| format!("There is no open card {card}"))?;
            ensure!(
                instruction.is_none() || kind == CardKind::Approval,
                "That question is not a proposal"
            );
            ensure!(
                choice < open.choices.len(),
                "Card {card} has no choice {choice}"
            );
            Ok((
                RunEvent::Answered {
                    card,
                    choice: Some(choice),
                    by: None,
                    text: instruction,
                    basis: None,
                    adds: None,
                },
                (open.task, kind),
            ))
        })?;
        match (kind, task) {
            (CardKind::Approval, _) => {}
            (CardKind::Turn, _) => {
                if let Some(reply) = self.inner.asks().remove(&card) {
                    let _ = reply.send(choice);
                }
            }
            (CardKind::Stuck | CardKind::Failed, Some(task)) if choice == TRY_AGAIN => {
                self.inner.record(RunEvent::Retried { task })?;
            }
            (CardKind::Stuck | CardKind::Failed, Some(task)) if choice == DROP_IT => {
                self.drop_task(task).await?;
            }
            (CardKind::Stuck | CardKind::Failed, _) => {}
        }
        self.wake();
        Ok(())
    }

    pub(super) fn wake(&self) {
        let _ = self.wake.unbounded_send(());
    }
}
