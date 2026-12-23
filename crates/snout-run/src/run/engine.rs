//! A run's loop: for each agent with a task, a worker that takes the task
//! from where it stands, one step at a time, writing each step in the log
//! before the next. The log is the truth; a restart carries on from it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result};
use futures::channel::{mpsc, oneshot};
use futures::future::{AbortHandle, BoxFuture, Either};
use futures::lock::Mutex as Turn;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use snout::server::{ToolCall, ToolDecision, ToolEnded};

use super::book::{Book, Phase, Step};
use super::handle::RunHost;
use super::log::{CardKind, Goal, RunEvent, RunLog, task_choices};
use super::prompt::{ROLE, RULES, commit_message, prompt};
use super::records::{AgentId, TaskId};
use super::stops::{Mark, Stop};
use crate::harness::{AgentReply, AgentTurn, CheckJob, GoalOutcome, Question, TurnEvents};
use crate::workspaces::{Attempt, Completed, Keep, Landed, Line};

/// What a run's handle and its loop share.
pub(crate) struct Inner {
    pub host: RunHost,
    pub(super) answerer: Option<Arc<dyn super::Answerer>>,
    pub line: Line,
    pub session: Option<String>,
    pub log: RunLog,
    /// Where the eval's output goes.
    pub evals: PathBuf,
    pub(super) service: Option<Arc<dyn crate::Evals>>,
    /// What the run allows each task before it moves on.
    pub(super) limits: super::Limits,
    book: Mutex<Told>,
    pub(super) updates: tokio::sync::watch::Sender<()>,
    /// One eval runs at a time across the run.
    evaluating: Turn<()>,
    /// One landing at a time across the run.
    pub(super) landing: Turn<()>,
    /// Questions turns asked, by card, waiting for the person.
    asks: Mutex<HashMap<u64, oneshot::Sender<usize>>>,
    /// The workers under way, by task, to stop them.
    workers: Mutex<HashMap<TaskId, Worker>>,
    /// The last status the watcher heard, so an older one never follows it.
    heard: Mutex<u64>,
    pausing: AtomicBool,
    pub(super) stopping: AtomicBool,
    /// Whether its people hold the run, and for how long they have.
    pub(super) hold: tokio::sync::watch::Sender<bool>,
    pub(super) held: Mutex<super::hold::HeldTime>,
}

/// A worker under way: the agent it works for, and how to stop it.
#[derive(Clone)]
pub(crate) struct Worker {
    pub agent: AgentId,
    pub abort: AbortHandle,
}

/// The book, and how many changes it has had.
struct Told {
    book: Book,
    changes: u64,
}

impl Inner {
    pub(crate) fn new(
        host: RunHost,
        line: Line,
        session: Option<String>,
        log: RunLog,
        evals: PathBuf,
        book: Book,
        answerer: Option<Arc<dyn super::Answerer>>,
    ) -> Self {
        let held = book.held.is_some();
        let inner = Self {
            host,
            answerer,
            line,
            session,
            log,
            evals,
            service: None,
            limits: super::Limits::default(),
            updates: tokio::sync::watch::channel(()).0,
            book: Mutex::new(Told { book, changes: 0 }),
            evaluating: Turn::new(()),
            landing: Turn::new(()),
            asks: Mutex::default(),
            workers: Mutex::default(),
            heard: Mutex::new(0),
            pausing: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            hold: tokio::sync::watch::channel(false).0,
            held: Mutex::default(),
        };
        inner.set_held(held);
        inner
    }

    /// The run's state, for as long as the guard lives. Never held across an
    /// await.
    pub(crate) fn book(&self) -> BookGuard<'_> {
        BookGuard(self.book.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Write the event `make` gives, which it reads the book to make, and
    /// keep it; then tell the watcher. Refused when `make` refuses.
    pub(crate) fn record_with<T>(
        &self,
        make: impl FnOnce(&Book) -> Result<(RunEvent, T)>,
    ) -> Result<T> {
        let (value, changes, status) = {
            let mut told = self.book.lock().unwrap_or_else(PoisonError::into_inner);
            told.book.finish_writing(&self.log)?;
            let (event, value) = make(&told.book)?;
            self.log.add(&event)?;
            told.book.apply(&event);
            told.book.finish_writing(&self.log)?;
            told.changes += 1;
            self.updates.send_replace(());
            (value, told.changes, told.book.status(&self.line.name))
        };
        let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        if changes > *heard {
            *heard = changes;
            self.host.watcher.run_status(&status);
        }
        Ok(value)
    }

    pub(crate) fn record(&self, event: RunEvent) -> Result<()> {
        self.record_with(|_| Ok((event, ())))
    }

    /// Tell the watcher how the run stands now.
    pub(crate) fn tell(&self) {
        let (changes, status) = {
            let told = self.book.lock().unwrap_or_else(PoisonError::into_inner);
            (told.changes, told.book.status(&self.line.name))
        };
        let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        if changes >= *heard {
            *heard = changes;
            self.host.watcher.run_status(&status);
        }
    }

    /// Put a card about `task` to the person.
    pub(crate) fn ask(
        &self,
        task: Option<TaskId>,
        kind: CardKind,
        title: String,
        detail: Option<String>,
        choices: Vec<String>,
    ) -> Result<u64> {
        self.record_with(|book| {
            let card = book.next_card();
            Ok((
                RunEvent::Asked {
                    question: None,
                    lean: None,
                    thread: None,
                    agent: None,
                    card,
                    task,
                    kind,
                    title,
                    detail,
                    choices,
                },
                card,
            ))
        })
    }

    /// The task failed for `reason`: it waits on a card.
    pub(crate) fn fail(&self, task: TaskId, reason: String) -> Result<()> {
        self.record(RunEvent::TaskFailed {
            task,
            reason: reason.clone(),
        })?;
        self.ask(
            Some(task),
            CardKind::Failed,
            format!("Task {task} failed"),
            Some(reason),
            task_choices(),
        )?;
        Ok(())
    }

    /// Stop `task`'s try for `why`. The first stops of a try start its
    /// agent afresh, as many as the limits allow; the next puts it on a card.
    pub(crate) fn stop_try(&self, task: TaskId, why: Stop) -> Result<()> {
        self.record(RunEvent::TryStopped {
            task,
            why: why.clone(),
        })?;
        let restarts = self.book().tried(task).map_or(0, |tried| tried.restarts);
        if restarts < self.limits.fresh_starts {
            self.record(RunEvent::Restarted { task, why })
        } else {
            self.fail(task, why.sentence())
        }
    }

    /// After a failed eval, stop the try when one of its stops is due.
    /// Words the agent hasn't read yet come first.
    pub(crate) fn stop_if_due(&self, task: TaskId) -> Result<()> {
        let due = {
            let book = self.book();
            if book.unread(task).next().is_some() {
                None
            } else {
                book.tried(task).and_then(|tried| tried.due(&self.limits))
            }
        };
        match due {
            Some(why) => self.stop_try(task, why),
            None => Ok(()),
        }
    }

    /// The folders whose paths differ from one run to the next, which a
    /// failure's mark leaves out.
    pub(crate) fn run_folders(&self) -> [&std::path::Path; 3] {
        [
            self.line.folder.as_path(),
            self.line.workspace.as_path(),
            self.evals.as_path(),
        ]
    }

    pub(crate) fn asks(&self) -> MutexGuard<'_, HashMap<u64, oneshot::Sender<usize>>> {
        self.asks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn workers(&self) -> MutexGuard<'_, HashMap<TaskId, Worker>> {
        self.workers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn pause(&self) -> bool {
        !self.pausing.swap(true, Ordering::SeqCst)
    }

    pub(crate) fn stop(&self) -> bool {
        !self.stopping.swap(true, Ordering::SeqCst)
    }

    /// The run ends once what is under way is done.
    pub(super) fn ending(&self) -> bool {
        self.pausing.load(Ordering::SeqCst) || self.stopping.load(Ordering::SeqCst)
    }

    /// Nothing new starts: the run ends, or its people hold it.
    pub(super) fn holding(&self) -> bool {
        self.ending() || self.on_hold()
    }

    /// Keep what a dropped task's try did, and free its folder; and the
    /// same of a try an agent that ended left on it.
    pub(crate) async fn put_away(&self, task: TaskId) -> Result<()> {
        let (attempt, released, message) = {
            let book = self.book();
            let Some(book_task) = book.task(task) else {
                return Ok(());
            };
            let Some(attempt) = book.attempt(task) else {
                return Ok(());
            };
            (
                attempt,
                book_task.released,
                format!("{} (dropped)", commit_message(task, book_task)),
            )
        };
        if let Some(released) = released {
            self.release(released, &message).await?;
        }
        let workspaces = &self.host.workspaces;
        if workspaces.find(&self.line, attempt).await?.is_some() {
            workspaces.complete(&self.line, attempt, &message).await?;
            workspaces.close(&self.line, attempt, Keep::Work).await?;
        }
        Ok(())
    }
}

impl Inner {
    /// Keep the work of a try whose agent ended, under the name a try set
    /// aside takes, and free its folder; when it still has its folder.
    pub(crate) async fn release(&self, attempt: Attempt, message: &str) -> Result<()> {
        let workspaces = &self.host.workspaces;
        if workspaces.find(&self.line, attempt).await?.is_none() {
            return Ok(());
        }
        // What the workspaces answer hands back before work is kept goes
        // with the agent that ended.
        workspaces.complete(&self.line, attempt, message).await?;
        workspaces.set_aside(&self.line, attempt).await
    }
}

pub(crate) struct BookGuard<'a>(MutexGuard<'a, Told>);

impl std::ops::Deref for BookGuard<'_> {
    type Target = Book;

    fn deref(&self) -> &Book {
        &self.0.book
    }
}

/// Run the loop until the run is paused or stopped, or its handles are gone
/// and nothing is left to do.
pub(crate) async fn drive(inner: Arc<Inner>, mut wake: mpsc::UnboundedReceiver<()>) -> Result<()> {
    let mut running: HashSet<AgentId> = HashSet::new();
    let mut workers = FuturesUnordered::new();
    let mut handled = true;
    let batches = inner.host.workspaces.batches().is_some();
    let mut landing = false;
    let mut changed = inner.updates.subscribe();
    // Base jobs run one at a time, on the run's own evaluator slots only:
    // a host's own service has no idle queue to keep them out of a
    // candidate's way.
    let checks_bases = batches && inner.service.is_none();
    let mut bases = FuturesUnordered::new();
    let mut started: HashSet<(TaskId, u32, Vec<String>)> = HashSet::new();
    loop {
        let direct = inner.book().direct.ready(&running, inner.holding());
        for agent in direct {
            running.insert(agent);
            let shared = inner.clone();
            workers.push(
                async move {
                    (
                        Some(agent),
                        None,
                        Ok(super::direct::work(shared, agent).await),
                    )
                }
                .boxed(),
            );
        }
        if !inner.holding() {
            if checks_bases
                && bases.is_empty()
                && let Some((attempt, commands)) = inner.book().base_due(&started)
            {
                let task = TaskId(attempt.task);
                started.insert((task, attempt.number, commands.clone()));
                bases.push(super::base::check(inner.clone(), task, attempt, commands).boxed());
            }
            if batches && !landing {
                let first = {
                    let book = inner.book();
                    book.batches
                        .active
                        .first()
                        .copied()
                        .or_else(|| book.window().first().copied())
                };
                if let Some(task) = first {
                    let run = inner.clone();
                    landing = true;
                    workers
                        .push(async move { (None, Some(task), Ok(run.batch(task).await)) }.boxed());
                }
            }
            let ready = inner.book().ready(&running);
            for (agent, task) in ready {
                if batches && matches!(inner.book().step(task), Some(Step::Eval | Step::Land)) {
                    continue;
                }
                running.insert(agent);
                let (worker, abort) = futures::future::abortable(work(inner.clone(), agent, task));
                inner.workers().insert(task, Worker { agent, abort });
                workers.push(
                    worker
                        .map(move |result| (Some(agent), Some(task), result))
                        .boxed(),
                );
            }
        }
        if workers.is_empty() && (inner.ending() || !handled) {
            inner.asks().clear();
            // Nothing waits for a base job: one under way is let go.
            return Ok(());
        }
        let next = tokio::select! {
            done=workers.next(),if !workers.is_empty()=>Either::Left(done),
            woke=wake.next(),if handled=>Either::Right(woke),
            // Staging releases an agent before the receipt arrives; a try
            // whose agent is at work may have a base to check.
            _=changed.changed(),if landing || (checks_bases && bases.is_empty())=>continue,
            checked=bases.next(),if !bases.is_empty()=>{
                if let Some(Err(error))=checked{
                    tracing::warn!(%error,"a try's base wasn't checked");
                }
                continue
            }
        };
        match next {
            Either::Left(Some((None, _, result))) => {
                landing = false;
                if let Ok(done) = result {
                    done?;
                }
            }
            Either::Left(Some((Some(agent), task, result))) => {
                running.remove(&agent);
                let Some(task) = task else {
                    if let Ok(done) = result {
                        done?;
                    }
                    continue;
                };
                {
                    // A task whose agent ended may have another's worker now.
                    let mut workers = inner.workers();
                    if workers
                        .get(&task)
                        .is_some_and(|worker| worker.agent == agent)
                    {
                        workers.remove(&task);
                    }
                }
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) if !inner.book().holds(agent, task) => {}
                    Ok(Err(error)) if inner.book().batches.active.contains(&task) => {
                        return Err(error);
                    }
                    Ok(Err(error)) => inner.fail(task, format!("{error:#}"))?,
                    // Stopped: a dropped task's work is kept; any other
                    // carries on when the run starts again.
                    Err(_) => {
                        let dropped = inner
                            .book()
                            .task(task)
                            .is_some_and(|task| task.phase == Phase::Dropped);
                        if dropped && let Err(error) = inner.put_away(task).await {
                            tracing::warn!(%error, task = task.0, "a dropped task's try wasn't put away");
                        }
                    }
                }
            }
            Either::Left(None) | Either::Right(Some(())) => {}
            Either::Right(None) => handled = false,
        }
    }
}

/// Take `task` from where it stands until it lands, waits on the person, or
/// the run holds; or until its agent ends or it goes to another.
async fn work(inner: Arc<Inner>, agent: AgentId, task: TaskId) -> Result<()> {
    loop {
        if inner.holding() {
            return Ok(());
        }
        let step = {
            let book = inner.book();
            if book.holds(agent, task) {
                book.step(task)
            } else {
                None
            }
        };
        let Some(step) = step else {
            return Ok(());
        };
        match step {
            Step::Turn => turn(&inner, agent, task).await?,
            Step::Complete => complete(&inner, task).await?,
            Step::Eval | Step::Land if inner.host.workspaces.batches().is_some() => return Ok(()),
            Step::Eval => eval(&inner, task).await?,
            Step::Land => land(&inner, task).await?,
        }
    }
}

/// What a turn needs from the book.
struct TurnPlan {
    attempt: Attempt,
    /// The try set aside before this one, to finish setting aside.
    aside: Option<Attempt>,
    /// The try an agent that ended left, to put away first.
    released: Option<Attempt>,
    /// What the released try's work is kept as.
    message: String,
    harness: String,
    name: String,
    model: String,
    effort: snout_core::ThinkingLevel,
    profile: snout_agent::ToolProfile,
    thread: Option<String>,
    prompt: String,
    goal: String,
}

async fn turn(inner: &Arc<Inner>, agent: AgentId, task: TaskId) -> Result<()> {
    inner.ask_again(task).await?;
    let (left, out_of_time) = {
        let book = inner.book();
        let tried = book.tried(task).context("No such task")?;
        (
            tried.time_left(&inner.limits),
            tried.out_of_time(&inner.limits),
        )
    };
    if let Some(why) = out_of_time {
        return inner.stop_try(task, why);
    }
    let plan = {
        let book = inner.book();
        let book_task = book.task(task).context("No such task")?;
        let book_agent = book.agent(agent).context("No such agent")?;
        let attempt = book.attempt(task).context("No such task")?;
        TurnPlan {
            attempt,
            aside: (book_task.aside && attempt.number > 1).then_some(Attempt {
                number: attempt.number - 1,
                ..attempt
            }),
            released: book_task.released,
            message: format!("{} (agent ended)", commit_message(task, book_task)),
            harness: book_agent.new.harness.clone(),
            name: book_agent.new.name.clone(),
            model: book_agent.new.model.clone(),
            effort: book_agent.new.effort,
            profile: book_agent.new.profile,
            thread: book_agent.thread.clone(),
            prompt: prompt(task, book_task),
            goal: book_task.new.goal.clone(),
        }
    };
    let line = &inner.line;
    let workspaces = &inner.host.workspaces;
    if let Some(released) = plan.released {
        inner.release(released, &plan.message).await?;
    }
    if let Some(aside) = plan.aside {
        workspaces.set_aside(line, aside).await?;
    }
    let place = workspaces.open(line, plan.attempt).await?;
    inner.sync_conflict(plan.attempt).await?;
    let prompt = match workspaces.turn_context(line, plan.attempt).await? {
        Some(context) => format!("{}\n\n{}", context.trim_end(), plan.prompt),
        None => plan.prompt,
    };
    let harness = inner
        .host
        .harnesses
        .get(&plan.harness)
        .cloned()
        .with_context(|| format!("There is no harness named {}", plan.harness))?;
    let (block, blocked) = oneshot::channel();
    let events = Arc::new(TaskEvents {
        inner: inner.clone(),
        task,
        agent,
        attempt: plan.attempt,
        started: AtomicBool::new(false),
        error: Mutex::new(None),
        active: AtomicBool::new(true),
        offered: Mutex::default(),
        carried: Mutex::default(),
        previous: Mutex::default(),
        folder: place.folder,
        through: std::sync::atomic::AtomicUsize::new(0),
        looking: Turn::new(()),
        blocked: Mutex::new(Some(block)),
    });
    let changes = events.others(true).await?;
    let prompt = if changes.is_empty() {
        prompt
    } else {
        format!("{changes}\n\n{prompt}")
    };
    let prompt = events.with_list(prompt);
    let carried = events.pending();
    let prompt = super::steers::prepend(&carried, prompt);
    let turn = AgentTurn {
        machine: None,
        tools: super::tools::tools(),
        workspace: line.workspace.clone(),
        root: place.root,
        session: inner.session.clone(),
        thread: plan.thread,
        role: ROLE.to_owned(),
        name: plan.name,
        model: plan.model,
        effort: plan.effort,
        profile: plan.profile,
        instructions: RULES.to_owned(),
        prompt,
        goal: Some(plan.goal),
    };
    let _active = super::steers::Active(&events);
    let working = inner.begin_work();
    let run = Box::pin(events.run(&*harness, turn, carried));
    // A turn past the try's time stops as a dropped task's does, and its
    // work stays in the folder. Time on hold doesn't count.
    let cut = futures::future::select(blocked, Box::pin(inner.run_out(&working, left)));
    let mut timed_out = false;
    let reply = match futures::future::select(cut, run).await {
        Either::Right((reply, _)) => reply?,
        Either::Left((ended, _)) => {
            timed_out = matches!(ended, Either::Right(_));
            AgentReply {
                thread: String::new(),
                text: String::new(),
                goal: None,
            }
        }
    };
    let spent_ms = u64::try_from(inner.worked(&working).as_millis()).unwrap_or(u64::MAX);
    events.started(&reply.thread);
    drop(_active);
    events.settled(false).await;
    if let Some(error) = events
        .error
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        return Err(error);
    }
    workspaces.turn_ended(line, plan.attempt).await?;
    inner.sync_conflict(plan.attempt).await?;
    let goal = {
        let book = inner.book();
        let entry = book.task(task).context("No such task")?;
        if timed_out {
            Goal::None
        } else if events
            .blocked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
            || (entry.open() && entry.returned == Some(entry.progress))
        {
            Goal::Stuck {
                reason: entry.list(task),
            }
        } else {
            goal(&reply)
        }
    };
    inner.record(RunEvent::TurnEnded {
        task,
        goal: goal.clone(),
        spent_ms,
    })?;
    if timed_out {
        let why = inner
            .book()
            .tried(task)
            .and_then(|tried| tried.out_of_time(&inner.limits));
        if let Some(why) = why {
            return inner.stop_try(task, why);
        }
    }
    let waiting = matches!(
        inner.book().task(task).map(|task| &task.phase),
        Some(Phase::Waiting(_))
    );
    if waiting && let Goal::Stuck { reason } = goal {
        inner.ask(
            Some(task),
            CardKind::Stuck,
            format!("Task {task} is stuck"),
            Some(reason),
            task_choices(),
        )?;
    }
    Ok(())
}

/// How a turn's goal stood: stuck when its agent said something outside the
/// task stops it.
fn goal(reply: &AgentReply) -> Goal {
    if let Some(reason) = reply.text.trim_start().strip_prefix("BLOCKED:") {
        return Goal::Stuck {
            reason: reason.trim().to_owned(),
        };
    }
    match &reply.goal {
        Some(GoalOutcome::Met) => Goal::Met,
        Some(GoalOutcome::Stuck(reason)) => Goal::Stuck {
            reason: reason.clone(),
        },
        Some(GoalOutcome::Unchecked(reason)) => Goal::Unchecked {
            reason: reason.clone(),
        },
        None => Goal::None,
    }
}

async fn complete(inner: &Inner, task: TaskId) -> Result<()> {
    let (attempt, message) = {
        let book = inner.book();
        let book_task = book.task(task).context("No such task")?;
        (
            book.attempt(task).context("No such task")?,
            commit_message(task, book_task),
        )
    };
    let result = inner
        .host
        .workspaces
        .complete(&inner.line, attempt, &message)
        .await?;
    inner.sync_conflict(attempt).await?;
    match result {
        Completed::Ready(commit) => inner.record(RunEvent::Completed { task, commit }),
        Completed::Back(message) => inner.record(RunEvent::Back { task, message }),
    }
}

async fn eval(inner: &Inner, task: TaskId) -> Result<()> {
    let (attempt, commands) = {
        let book = inner.book();
        let book_task = book.task(task).context("No such task")?;
        (
            book.attempt(task).context("No such task")?,
            book_task.new.eval.commands.clone(),
        )
    };
    if commands.is_empty() {
        return inner.record(RunEvent::EvalUnchecked {
            task,
            why: super::Unchecked::NoCommands,
        });
    }
    // Without batches one eval runs at a time. The wait covers the task's
    // turn for the lock and its commands, each of which has no more than
    // the slow limit.
    let wait = inner.limits.eval_wait;
    let waited = || {
        inner.record(RunEvent::EvalUnchecked {
            task,
            why: super::Unchecked::Wait {
                after_ms: wait.map_or(u64::MAX, |wait| {
                    u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)
                }),
            },
        })
    };
    let since = tokio::time::Instant::now();
    let _evaluating = match wait {
        Some(wait) => match tokio::time::timeout(wait, inner.evaluating.lock()).await {
            Ok(evaluating) => evaluating,
            Err(_) => return waited(),
        },
        None => inner.evaluating.lock().await,
    };
    let place = inner.host.workspaces.open(&inner.line, attempt).await?;
    std::fs::create_dir_all(&inner.evals)
        .with_context(|| format!("Could not create {}", inner.evals.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    for (index, command) in commands.iter().enumerate() {
        let log = inner.evals.join(format!(
            "t{task}.{}.{stamp}.{}.log",
            attempt.number,
            index + 1
        ));
        let slow = inner.host.checker.settings().slow_limit;
        let left = wait.map(|wait| wait.saturating_sub(since.elapsed()));
        let limit = left.into_iter().chain(slow).min();
        let run = inner
            .host
            .checker
            .bounded(
                CheckJob {
                    command,
                    workspace: &inner.line.workspace,
                    worktree: &place.folder,
                    cwd: &place.root,
                    log: &log,
                },
                limit,
            )
            .await?;
        let Some(run) = run else {
            // The wait ran out before the checker's own limit did.
            if slow.is_none_or(|slow| limit.is_some_and(|limit| limit < slow)) {
                return waited();
            }
            return inner.record(RunEvent::EvalTimedOut {
                task,
                command: command.clone(),
                log,
            });
        };
        if run.passed {
            continue;
        }
        let [line_folder, workspace, evals] = inner.run_folders();
        let mark = Mark::new(
            index,
            &run.ending,
            &log,
            &[
                place.folder.as_path(),
                place.root.as_path(),
                line_folder,
                workspace,
                evals,
            ],
        );
        inner.record(RunEvent::EvalFailed {
            task,
            command: command.clone(),
            ending: run.ending,
            log,
            mark: Some(mark),
        })?;
        return inner.stop_if_due(task);
    }
    inner.record(RunEvent::EvalPassed {
        task,
        guarded: false,
    })
}

async fn land(inner: &Inner, task: TaskId) -> Result<()> {
    let (attempt, message) = {
        let book = inner.book();
        let book_task = book.task(task).context("No such task")?;
        (
            book.attempt(task).context("No such task")?,
            commit_message(task, book_task),
        )
    };
    let _landing = inner.landing.lock().await;
    let workspaces = &inner.host.workspaces;
    match workspaces.land(&inner.line, &[attempt], &message).await? {
        Landed::Taken { commit, files } => {
            inner.record(RunEvent::Landed {
                task,
                commit,
                files,
            })?;
            workspaces.close(&inner.line, attempt, Keep::Nothing).await
        }
        // Written before it is done: the next turn sets the try aside, again
        // if the run stopped in between.
        Landed::Conflict { files, .. } => inner.record(RunEvent::SetAside {
            task,
            saved: workspaces.aside_name(&inner.line, attempt),
            files,
        }),
    }
}

/// What a task's turn tells the run, and its tool calls sent to the answer
/// whose folder it works in.
pub(super) struct TaskEvents {
    pub(super) inner: Arc<Inner>,
    pub(super) task: TaskId,
    pub(super) agent: AgentId,
    pub(super) attempt: Attempt,
    pub(super) active: AtomicBool,
    pub(super) offered: Mutex<HashSet<super::SteerId>>,
    pub(super) carried: Mutex<Vec<super::SteerId>>,
    pub(super) through: std::sync::atomic::AtomicUsize,
    pub(super) looking: Turn<()>,
    pub(super) previous: Mutex<Option<super::todos::Progress>>,
    pub(super) folder: PathBuf,
    pub(super) blocked: Mutex<Option<oneshot::Sender<()>>>,
    started: AtomicBool,
    /// The log couldn't be written when the turn started.
    pub(super) error: Mutex<Option<anyhow::Error>>,
}

impl TurnEvents for TaskEvents {
    fn assignment(&self) -> Option<(AgentId, TaskId)> {
        Some((self.agent, self.task))
    }

    fn hold(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        Some(self.inner.hold_signal())
    }

    fn carry_on(&self) -> String {
        self.inner.carry_on(self.task).unwrap_or_else(|error| {
            tracing::warn!(%error, "an agent couldn't be told of its task's change");
            super::hold::CARRY_ON.to_owned()
        })
    }

    fn compacted(&self) {
        self.restore();
    }
    fn own_steps(&self, steps: &[super::OwnStep]) {
        self.steps(steps);
    }
    fn call<'a>(
        &'a self,
        tool: &'a str,
        input: &'a serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move { self.call_tool(tool, input).await.map_err(|e| e.to_string()) })
    }

    fn steered(&self, id: super::SteerId, read: Result<(), String>) {
        self.report(id, read);
    }

    fn stopping<'a>(&'a self, _: &'a str) -> BoxFuture<'a, super::Stopping> {
        Box::pin(async move {
            self.inner.released().await;
            self.stop_check().await
        })
    }
    fn started(&self, thread: &str) {
        if !self.active.load(Ordering::SeqCst) || self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Err(error) = self.inner.record(RunEvent::TurnStarted {
            through: self.through.load(Ordering::SeqCst),
            task: self.task,
            attempt: self.attempt.number,
            agent: self.agent,
            thread: thread.to_owned(),
        }) {
            *self.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
        } else {
            self.opened();
        }
    }

    fn ask(&self, question: Question) -> BoxFuture<'static, Option<usize>> {
        self.inner.ask_person(Some(self.task), question)
    }

    fn before_tool<'a>(&'a self, call: &'a ToolCall) -> BoxFuture<'a, ToolDecision> {
        Box::pin(async move {
            self.inner.released().await;
            let answer = self
                .inner
                .host
                .workspaces
                .before_tool(&self.inner.line, self.attempt, call)
                .await;
            if matches!(answer, ToolDecision::Block { .. })
                && let Err(error) = self.inner.sync_conflict(self.attempt).await
            {
                return ToolDecision::Block {
                    reason: error.to_string(),
                };
            }
            answer
        })
    }

    fn tools_ended<'a>(&'a self, ended: &'a [ToolEnded]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if ended.iter().any(|end| !end.files.is_empty()) {
                self.previous
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
            }
            if let Err(error) = self
                .inner
                .host
                .workspaces
                .tools_ended(&self.inner.line, self.attempt, ended)
                .await
            {
                tracing::warn!(%error, "the workspaces answer couldn't take a tool batch");
            } else if let Err(error) = self.inner.sync_conflict(self.attempt).await {
                *self.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
            }
        })
    }
}

impl Inner {
    pub(super) fn ask_person(
        &self,
        task: Option<TaskId>,
        question: Question,
    ) -> BoxFuture<'static, Option<usize>> {
        let (reply, answer) = oneshot::channel();
        let asked = self.record_with(|book| {
            let card = book.next_card();
            {
                // A check may finish after stop has drained the questions.
                // Do not leave its worker waiting for an answer that cannot come.
                let mut asks = self.asks();
                anyhow::ensure!(!self.stopping.load(Ordering::SeqCst), "The run has stopped");
                asks.insert(card, reply);
            }
            Ok((
                RunEvent::Asked {
                    question: None,
                    lean: None,
                    thread: None,
                    agent: None,
                    card,
                    task,
                    kind: CardKind::Turn,
                    title: question.title,
                    detail: question.detail,
                    choices: question.choices,
                },
                (),
            ))
        });
        match asked {
            Ok(()) => Box::pin(async move { answer.await.ok() }),
            Err(error) => {
                tracing::warn!(%error, "a turn's question couldn't be put to the person");
                Box::pin(async { None })
            }
        }
    }
}
