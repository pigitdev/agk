//! A plan's run: the script's steps in order, each group's tasks done by
//! workers at most `at_once` at a time, each group taken in one commit on
//! the plan's branch, the checks between, and a card whenever it needs the
//! person. Everything it does goes in its log, so it carries on from there.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::{
    CheckRunState, Plan, PlanRunStatus, PlanTask, RunCard, RunState, RunStep, RunTask, TaskMark,
    TaskRunState, TaskStatus, add_progress_in_text, parse, set_field_in_text,
    set_task_mark_in_text,
};
use anyhow::{Context as _, Result, anyhow, bail};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use tokio::sync::{mpsc, oneshot};

use crate::plan::draft::plans_dir_inside;
use crate::tools::session::redact_text;

use super::git::{self, Taken};
use super::harness::{AgentHarness, CheckJob, Checker, Question, RunWatcher};
use super::log::{Ended, Progress, RunEvent, RunLog, Setup};
use super::script::{ScriptTask, Step, plan_steps};
use super::task::{self, Crew, Job, Why};

/// What a run hears while it goes.
pub(super) enum Control {
    Pause,
    Answer {
        card: u64,
        /// The index of the choice.
        choice: usize,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// A worker, or the agent fixing a check, asks the person.
    Ask {
        task: Option<u32>,
        question: Question,
        reply: oneshot::Sender<usize>,
    },
    /// A worker's thread, once it has one.
    Started {
        task: u32,
        thread: String,
    },
    /// The thread of the agent fixing a check, once it has one.
    FixStarted {
        step: usize,
        thread: String,
    },
}

/// The plan to run, and who it runs for.
#[derive(Clone, Debug)]
pub struct RunRequest {
    /// The person's own checkout, whose `.agenkitty/plans` holds the plan.
    pub workspace: PathBuf,
    pub slug: String,
    /// The session that starts it. Its workers become part of that session.
    /// A run that carries on keeps the session it started with.
    pub session: String,
    /// The tool profile workers work under; also kept from the first start.
    pub profile: ToolProfile,
}

/// What a run uses from its host.
#[derive(Clone)]
pub struct RunHost {
    pub harness: Arc<dyn AgentHarness>,
    pub checker: Arc<dyn Checker>,
    pub watcher: Arc<dyn RunWatcher>,
    /// The folder a new run makes its worktrees under, outside the
    /// repository. A run that carries on keeps the folder it started with.
    pub worktrees: Option<PathBuf>,
}

/// Holds a plan for one run at a time, across processes.
pub struct RunLock {
    _file: File,
}

impl RunLock {
    /// Take the plan's lock, or say it runs elsewhere.
    pub fn take(workspace: &Path, slug: &str) -> Result<Self> {
        let path = plans_dir_inside(workspace)?.join(format!("{slug}.run.lock"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("Could not open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!("This plan is running in another agk")
            }
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

/// Pauses a run and answers its cards.
#[derive(Clone)]
pub struct RunControl {
    control: mpsc::UnboundedSender<Control>,
    stop_reading: Arc<AtomicBool>,
}

impl RunControl {
    /// Let running agents finish and start nothing new.
    pub fn pause(&self) {
        self.stop_reading.store(true, Ordering::Release);
        let _ = self.control.send(Control::Pause);
    }

    /// Answer card `card` with the choice at `choice`, counted from 0.
    pub async fn answer(&self, card: u64, choice: usize) -> Result<()> {
        let (reply, answered) = oneshot::channel();
        self.control
            .send(Control::Answer {
                card,
                choice,
                reply,
            })
            .map_err(|_| anyhow!("The plan isn't running"))?;
        answered
            .await
            .map_err(|_| anyhow!("The plan stopped before the answer arrived"))?
            .map_err(anyhow::Error::msg)
    }
}

/// How a step, or the run, came out.
enum Flow {
    Continue,
    Paused,
    Stopped,
}

/// What answering a card does.
enum CardAction {
    /// A worker, or a check's fixer, waits for the answer.
    Approval {
        task: Option<u32>,
        reply: oneshot::Sender<usize>,
    },
    /// A task failed twice; it waits until the person says what to do.
    TaskFailed(u32),
    /// The step under way waits for the answer.
    Blocking,
}

const RUN_AGAIN: &str = "Run it again";
const STOP: &str = "Stop the plan";

/// One run of a plan, from where its log left off to a pause, a stop, a
/// failure or the end.
pub struct PlanRun {
    request: RunRequest,
    host: RunHost,
    lock: RunLock,
    log: RunLog,
    markdown: PathBuf,
    script: PathBuf,
    control: mpsc::UnboundedReceiver<Control>,
    control_tx: mpsc::UnboundedSender<Control>,
    stop_reading: Arc<AtomicBool>,
    status: PlanRunStatus,
    progress: Progress,
    cards: Vec<(u64, CardAction)>,
    answered: Option<(u64, usize)>,
    next_card: u64,
    pausing: bool,
    stopping: bool,
}

/// Where a plan's files are.
pub(super) fn plan_files(workspace: &Path, slug: &str) -> Result<(PathBuf, PathBuf, PathBuf)> {
    let dir = plans_dir_inside(workspace)?;
    Ok((
        dir.join(format!("{slug}.md")),
        dir.join(format!("{slug}.js")),
        dir.join(format!("{slug}.log.jsonl")),
    ))
}

impl PlanRun {
    pub fn new(request: RunRequest, host: RunHost, lock: RunLock) -> Result<(Self, RunControl)> {
        let (markdown, script, log) = plan_files(&request.workspace, &request.slug)?;
        let (control_tx, control) = mpsc::unbounded_channel();
        let stop_reading = Arc::new(AtomicBool::new(false));
        let status = PlanRunStatus {
            slug: request.slug.clone(),
            title: request.slug.clone(),
            workspace: request.workspace.display().to_string(),
            state: RunState::Running,
            branch: None,
            step: 0,
            steps: Vec::new(),
            tasks: Vec::new(),
            cards: Vec::new(),
            error: None,
        };
        let handle = RunControl {
            control: control_tx.clone(),
            stop_reading: stop_reading.clone(),
        };
        let run = Self {
            request,
            host,
            lock,
            log: RunLog::new(log),
            markdown,
            script,
            control,
            control_tx,
            stop_reading,
            status,
            progress: Progress::default(),
            cards: Vec::new(),
            answered: None,
            next_card: 1,
            pausing: false,
            stopping: false,
        };
        Ok((run, handle))
    }

    /// Run until the plan is done, paused, stopped or can't go on, and hand
    /// back how it ended and the plan's lock.
    pub async fn run(mut self) -> (PlanRunStatus, RunLock) {
        let outcome = self.drive().await;
        let (event, state) = match outcome {
            Ok(Flow::Continue) => (RunEvent::Done, RunState::Done),
            Ok(Flow::Paused) => (RunEvent::Paused, RunState::Paused),
            Err(_) if self.pausing => (RunEvent::Paused, RunState::Paused),
            Ok(Flow::Stopped) => (RunEvent::Stopped, RunState::Stopped),
            Err(error) => {
                let message = redact_text(&format!("{error:#}"));
                self.status.error = Some(message.clone());
                (RunEvent::Failed { error: message }, RunState::Failed)
            }
        };
        let started = self.progress.setup.is_some();
        if let Err(error) = self.record(event) {
            tracing::warn!(%error, "could not record how the plan run ended");
        }
        if started {
            let word = match state {
                RunState::Done => "done",
                RunState::Stopped => "stopped",
                _ => "paused",
            };
            self.edit_plan(|text| set_field_in_text(text, "state", word));
            match state {
                RunState::Done => self.note("Done."),
                RunState::Failed => {
                    let error = self.status.error.clone().unwrap_or_default();
                    self.note(&format!("Failed: {error}"));
                }
                _ => {}
            }
        }
        if state == RunState::Done
            && let Some(setup) = &self.progress.setup
            && let Ok((repo, _)) = git::locate(&self.request.workspace).await
        {
            let plan_tree = setup.worktrees.join("plan");
            if let Err(error) = git::remove_worktree(&repo, &plan_tree, None).await {
                tracing::warn!(%error, "could not remove the plan's worktree");
            }
        }
        self.cards.clear();
        self.status.cards.clear();
        self.status.state = state;
        let now = crate::plan::now_ms();
        for task in &mut self.status.tasks {
            if matches!(task.state, TaskRunState::Working | TaskRunState::NeedsYou) {
                task.state = TaskRunState::Waiting;
                task.timeline.push(TaskMark {
                    at_ms: now,
                    state: TaskRunState::Waiting,
                });
            }
        }
        self.publish();
        (self.status, self.lock)
    }

    async fn drive(&mut self) -> Result<Flow> {
        let markdown = std::fs::read_to_string(&self.markdown)
            .with_context(|| format!("Could not read {}", self.markdown.display()))?;
        let plan = parse(&markdown).map_err(|error| anyhow!("The plan doesn't parse: {error}"))?;
        self.status.title = plan.title.clone();
        let source = std::fs::read_to_string(&self.script)
            .with_context(|| format!("Could not read {}", self.script.display()))?;
        let reading = plan.clone();
        let stop = self.stop_reading.clone();
        let steps = tokio::task::spawn_blocking(move || plan_steps(&reading, &source, stop))
            .await
            .context("The script reader stopped")??;
        self.progress = Progress::read(&self.log)?;
        if self.progress.ended == Some(Ended::Done) {
            bail!("This plan is done");
        }
        self.next_card = self.progress.last_card + 1;
        self.check_taken_tasks_stay(&steps)?;
        self.status = status_of(
            &self.request.workspace,
            &self.request.slug,
            &plan,
            &steps,
            &self.progress,
        );
        self.status.state = RunState::Running;
        self.publish();

        let (repo, prefix) = git::locate(&self.request.workspace).await?;
        let setup = match self.progress.setup.clone() {
            Some(setup) => {
                self.record(RunEvent::Resumed)?;
                setup
            }
            None => self.set_up(&repo).await?,
        };
        self.status.branch = Some(setup.branch.clone());
        self.edit_plan(|text| set_field_in_text(text, "state", "running"));
        let plan_tree = setup.worktrees.join("plan");
        git::worktree(&repo, &plan_tree, &setup.branch, &setup.base).await?;
        let plan_tree = plan_tree
            .canonicalize()
            .with_context(|| format!("Could not find {}", plan_tree.display()))?;
        let crew = Arc::new(Crew {
            harness: self.host.harness.clone(),
            session: setup.session.clone(),
            profile: setup.profile,
            repo,
            prefix,
            workspace: self.request.workspace.clone(),
            branch: setup.branch.clone(),
            control: self.control_tx.clone(),
            plan_title: plan.title.clone(),
            goal: plan.goal.clone(),
            decisions: plan
                .decisions
                .iter()
                .map(|decision| decision.text.clone())
                .collect(),
        });

        for (index, step) in steps.iter().enumerate() {
            while let Ok(control) = self.control.try_recv() {
                self.handle(control, &mut VecDeque::new())?;
            }
            if self.stopping {
                return Ok(Flow::Stopped);
            }
            if self.pausing {
                return Ok(Flow::Paused);
            }
            self.status.step = index;
            self.publish();
            let flow = match step {
                Step::Group { name, tasks } if !self.progress.taken.contains_key(name) => {
                    self.run_group(&crew, &plan, &setup, &plan_tree, name, tasks)
                        .await?
                }
                Step::Check { command } if !self.progress.check_done(index, command) => {
                    self.run_check(&crew, &plan, index, command, &setup, &plan_tree)
                        .await?
                }
                _ => Flow::Continue,
            };
            if !matches!(flow, Flow::Continue) {
                return Ok(flow);
            }
        }
        Ok(Flow::Continue)
    }

    /// A task already taken stays in the group it was taken with, even in a
    /// script edited while the plan was paused.
    fn check_taken_tasks_stay(&self, steps: &[Step]) -> Result<()> {
        for (group, tasks) in &self.progress.taken_tasks {
            for number in tasks {
                let placed = steps.iter().find_map(|step| match step {
                    Step::Group { name, tasks }
                        if tasks.iter().any(|task| task.number == *number) =>
                    {
                        Some(name)
                    }
                    _ => None,
                });
                if let Some(name) = placed
                    && name != group
                {
                    bail!(
                        "Task {number} was taken with group {group}; it can't move to group {name}"
                    );
                }
            }
        }
        Ok(())
    }

    /// Start the plan's branch from `HEAD` and record where the run keeps
    /// its worktrees.
    async fn set_up(&mut self, repo: &Path) -> Result<Setup> {
        let root = self
            .host
            .worktrees
            .clone()
            .context("agk has no folder for plan worktrees; set AGK_DATA_DIR")?;
        let base = git::head(&self.request.workspace).await?;
        let branch = format!("plan/{}", self.request.slug);
        let worktrees = root.join(repo_key(repo)).join(&self.request.slug);
        if worktrees.exists() {
            bail!(
                "{} is left from an earlier run of this plan; remove it to start again",
                worktrees.display()
            );
        }
        git::create_branch(repo, &branch, &base).await?;
        std::fs::create_dir_all(&worktrees)
            .with_context(|| format!("Could not create {}", worktrees.display()))?;
        let setup = Setup {
            session: self.request.session.clone(),
            profile: self.request.profile,
            branch: branch.clone(),
            base: base.clone(),
            worktrees,
        };
        self.record(RunEvent::Started {
            session: setup.session.clone(),
            profile: setup.profile,
            branch: setup.branch.clone(),
            base: setup.base.clone(),
            worktrees: setup.worktrees.clone(),
        })?;
        self.edit_plan(|text| set_field_in_text(text, "branch", &branch));
        self.edit_plan(|text| set_field_in_text(text, "base", &base));
        self.note(&format!("Started on {branch} from {}.", git::short(&base)));
        Ok(setup)
    }

    async fn run_group(
        &mut self,
        crew: &Arc<Crew>,
        plan: &Plan,
        setup: &Setup,
        plan_tree: &Path,
        name: &str,
        group: &[ScriptTask],
    ) -> Result<Flow> {
        let at_once = plan.front_matter.at_once.max(1);
        let mut waiting = VecDeque::new();
        for task in group {
            let progress = self
                .progress
                .tasks
                .get(&task.number)
                .cloned()
                .unwrap_or_default();
            if progress.finished.is_some() || progress.dropped {
                continue;
            }
            if progress.failed {
                let error = progress.last_error.unwrap_or_default();
                if progress.blocked {
                    self.blocked_card(task.number, &error)?;
                } else if progress.failures <= 1 {
                    waiting.push_back((task.number, Why::Retry(error)));
                } else {
                    self.task_card(task.number, &error)?;
                }
            } else if progress.thread.is_some() {
                waiting.push_back((task.number, Why::CarryOn));
            } else {
                waiting.push_back((task.number, Why::Fresh));
            }
        }
        let mut running: FuturesUnordered<BoxFuture<'static, (u32, Result<Option<String>>)>> =
            FuturesUnordered::new();
        loop {
            while !self.pausing && !self.stopping && running.len() < at_once {
                let Some((number, why)) = waiting.pop_front() else {
                    break;
                };
                let Some(script) = group.iter().find(|task| task.number == number) else {
                    continue;
                };
                let job = self.job(plan, setup, script, why);
                let effort = job.effort.as_str();
                self.set_task(number, |task| {
                    task.state = TaskRunState::Working;
                    task.note = None;
                    effort.clone_into(&mut task.effort);
                });
                let crew = crew.clone();
                running.push(Box::pin(
                    async move { (number, task::work(crew, job).await) },
                ));
            }
            self.publish();
            if self.stopping {
                return Ok(Flow::Stopped);
            }
            if running.is_empty() {
                if self.pausing {
                    return Ok(Flow::Paused);
                }
                let cards = self
                    .cards
                    .iter()
                    .any(|(_, action)| matches!(action, CardAction::TaskFailed(_)));
                if waiting.is_empty() && !cards {
                    break;
                }
            }
            tokio::select! {
                Some((number, outcome)) = running.next(), if !running.is_empty() => {
                    self.task_ended(number, outcome, &mut waiting)?;
                }
                Some(control) = self.control.recv() => self.handle(control, &mut waiting)?,
            }
        }
        self.take_group(plan, setup, plan_tree, name, group).await
    }

    fn job(&self, plan: &Plan, setup: &Setup, script: &ScriptTask, why: Why) -> Job {
        let task = plan
            .groups
            .iter()
            .flat_map(|group| &group.tasks)
            .find(|task| task.number == script.number);
        // A task that failed runs again with more thought, within the
        // plan's limit.
        let effort = match why {
            Why::Retry(_) => script.effort.raised(plan.front_matter.workers.effort),
            Why::Fresh | Why::CarryOn => script.effort,
        };
        Job {
            number: script.number,
            title: task.map(|task| task.title.clone()).unwrap_or_default(),
            brief: task.map(|task| task.brief.clone()).unwrap_or_default(),
            goal: task.and_then(PlanTask::done_when),
            model: script.model.clone(),
            effort,
            worktree: setup.worktrees.join(format!("t{}", script.number)),
            branch: task_branch(&setup.branch, script.number),
            thread: self
                .progress
                .tasks
                .get(&script.number)
                .and_then(|progress| progress.thread.clone()),
            why,
        }
    }

    fn task_ended(
        &mut self,
        number: u32,
        outcome: Result<Option<String>>,
        waiting: &mut VecDeque<(u32, Why)>,
    ) -> Result<()> {
        match outcome {
            Ok(commit) => {
                self.record(RunEvent::TaskFinished {
                    task: number,
                    commit,
                })?;
                self.sync_task(number);
                self.set_task(number, |task| task.state = TaskRunState::Finished);
            }
            Err(error) => {
                let blocked = error.downcast_ref::<task::Blocked>().is_some();
                let message = redact_text(&format!("{error:#}"));
                self.record(RunEvent::TaskFailed {
                    task: number,
                    error: message.clone(),
                    blocked,
                })?;
                let failures = self
                    .progress
                    .tasks
                    .get(&number)
                    .map_or(1, |progress| progress.failures);
                if blocked {
                    self.blocked_card(number, &message)?;
                } else if failures <= 1 {
                    waiting.push_back((number, Why::Retry(message.clone())));
                    self.set_task(number, |task| {
                        task.state = TaskRunState::Waiting;
                        task.note = Some(format!("Failed once, so it runs again: {message}"));
                    });
                } else {
                    self.task_card(number, &message)?;
                }
            }
        }
        self.publish();
        Ok(())
    }

    fn task_card(&mut self, number: u32, error: &str) -> Result<()> {
        self.failed_card(number, format!("Task {number} failed twice"), error)
    }

    /// A task its worker can't finish without the person, such as a broken
    /// tool or access it lacks: running it again wouldn't help yet.
    fn blocked_card(&mut self, number: u32, reason: &str) -> Result<()> {
        self.failed_card(number, format!("Task {number} is blocked"), reason)
    }

    fn failed_card(&mut self, number: u32, title: String, error: &str) -> Result<()> {
        self.add_card(
            Some(number),
            Question {
                title,
                detail: Some(error.to_owned()),
                choices: vec![RUN_AGAIN.to_owned(), "Drop it".to_owned(), STOP.to_owned()],
            },
            CardAction::TaskFailed(number),
        )?;
        self.set_task(number, |task| {
            task.state = TaskRunState::Failed;
            task.note = Some(error.to_owned());
        });
        Ok(())
    }

    /// Put the group's work on the plan's branch in one commit.
    async fn take_group(
        &mut self,
        plan: &Plan,
        setup: &Setup,
        plan_tree: &Path,
        name: &str,
        group: &[ScriptTask],
    ) -> Result<Flow> {
        loop {
            let kept: Vec<u32> = group
                .iter()
                .map(|task| task.number)
                .filter(|number| !self.dropped(*number))
                .collect();
            let mut work = Vec::new();
            for number in &kept {
                let branch = task_branch(&setup.branch, *number);
                work.push((
                    *number,
                    git::task_commits(plan_tree, &setup.branch, &branch).await?,
                ));
            }
            let titles: Vec<String> = kept
                .iter()
                .filter_map(|number| title_of(plan, *number))
                .collect();
            let message = if titles.is_empty() {
                format!("Group {name}")
            } else {
                format!("Group {name}: {}", titles.join("; "))
            };
            match git::take_group(plan_tree, &work, &message).await? {
                Taken::Committed(commit) => {
                    self.record(RunEvent::GroupTaken {
                        group: name.to_owned(),
                        commit: commit.clone(),
                        tasks: kept.clone(),
                    })?;
                    for number in &kept {
                        let number = *number;
                        self.edit_plan(|text| {
                            set_task_mark_in_text(text, number, TaskStatus::Taken)
                        });
                        self.set_task(number, |task| task.state = TaskRunState::Taken);
                    }
                    for step in &mut self.status.steps {
                        if let RunStep::Group {
                            name: group,
                            commit: taken,
                        } = step
                            && group == name
                        {
                            taken.clone_from(&commit);
                        }
                    }
                    let taken = commit.as_deref().map_or_else(
                        || "no changes".to_owned(),
                        |commit| git::short(commit).to_owned(),
                    );
                    self.note(&format!("Taken: group {name}, {taken}."));
                    self.publish();
                    if let Ok((repo, _)) = git::locate(&self.request.workspace).await {
                        for task in group {
                            let worktree = setup.worktrees.join(format!("t{}", task.number));
                            let branch = task_branch(&setup.branch, task.number);
                            if let Err(error) =
                                git::remove_worktree(&repo, &worktree, Some(&branch)).await
                            {
                                tracing::warn!(%error, "could not remove a task's worktree");
                            }
                        }
                    }
                    return Ok(Flow::Continue);
                }
                Taken::Conflict { task, files } => {
                    let card = self.add_card(
                        Some(task),
                        Question {
                            title: format!(
                                "Task {task}'s work conflicts with the rest of group {name}"
                            ),
                            detail: (!files.is_empty()).then(|| files.join("\n")),
                            choices: vec![format!("Drop task {task}"), STOP.to_owned()],
                        },
                        CardAction::Blocking,
                    )?;
                    self.publish();
                    match self.wait_for(card).await? {
                        None => return Ok(Flow::Paused),
                        Some(0) => self.drop_task(task)?,
                        Some(_) => return Ok(Flow::Stopped),
                    }
                }
            }
        }
    }

    async fn run_check(
        &mut self,
        crew: &Arc<Crew>,
        plan: &Plan,
        index: usize,
        command: &str,
        setup: &Setup,
        plan_tree: &Path,
    ) -> Result<Flow> {
        let workspace = self.request.workspace.clone();
        let cwd = plan_tree.join(&crew.prefix);
        let log = setup.worktrees.join(format!("check-{}.log", index + 1));
        let checker = self.host.checker.clone();
        // A failed check goes to an agent to fix once, then runs again;
        // after that, the person decides.
        let mut fixed = false;
        loop {
            self.set_check(index, CheckRunState::Running, Some(&log));
            self.publish();
            let job = CheckJob {
                command,
                workspace: &workspace,
                worktree: plan_tree,
                cwd: &cwd,
                log: &log,
            };
            let check = checker.check(job);
            tokio::pin!(check);
            let outcome = loop {
                tokio::select! {
                    outcome = &mut check => break outcome,
                    Some(control) = self.control.recv() => self.handle(control, &mut VecDeque::new())?,
                }
            };
            let (passed, ending) = match outcome {
                Ok(run) => (run.passed, run.ending),
                Err(error) => (false, format!("{error:#}")),
            };
            if passed {
                self.record(RunEvent::CheckPassed {
                    step: index,
                    command: command.to_owned(),
                })?;
                self.set_check(index, CheckRunState::Passed, Some(&log));
                self.publish();
                return Ok(Flow::Continue);
            }
            self.record(RunEvent::CheckFailed {
                step: index,
                command: command.to_owned(),
                log: log.clone(),
            })?;
            if !fixed {
                fixed = true;
                let job = task::Fix {
                    step: index,
                    command: command.to_owned(),
                    ending: ending.clone(),
                    output: std::fs::read(&log)
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                        .unwrap_or_default(),
                    worktree: plan_tree.to_path_buf(),
                    model: plan.front_matter.coordinator.model.clone(),
                    effort: plan.front_matter.coordinator.effort,
                };
                match self.fix_check(crew, job, &log).await? {
                    Some(Flow::Continue) => continue,
                    Some(flow) => return Ok(flow),
                    None => {}
                }
            }
            self.set_check(index, CheckRunState::Failed, Some(&log));
            // The Run view shows the end of the log, as much as fits.
            let detail = format!(
                "It ended with {ending}. All of its output is in {}",
                log.display()
            );
            let card = self.add_card(
                None,
                Question {
                    title: format!("The check \"{command}\" failed"),
                    detail: Some(detail),
                    choices: vec![RUN_AGAIN.to_owned(), "Skip it".to_owned(), STOP.to_owned()],
                },
                CardAction::Blocking,
            )?;
            self.publish();
            match self.wait_for(card).await? {
                None => return Ok(Flow::Paused),
                Some(0) => {}
                Some(1) => {
                    self.record(RunEvent::CheckSkipped {
                        step: index,
                        command: command.to_owned(),
                    })?;
                    self.set_check(index, CheckRunState::Skipped, Some(&log));
                    self.publish();
                    return Ok(Flow::Continue);
                }
                Some(_) => return Ok(Flow::Stopped),
            }
        }
    }

    /// Have an agent fix what the failed check at `index` shows. `Some`
    /// with the flow to follow when the fix ran or the run must stop, such
    /// as `Continue` to run the check again; `None` when the fix couldn't
    /// be made, so the person decides.
    async fn fix_check(
        &mut self,
        crew: &Arc<Crew>,
        job: task::Fix,
        log: &Path,
    ) -> Result<Option<Flow>> {
        let (index, command) = (job.step, job.command.clone());
        self.set_check(index, CheckRunState::Fixing, Some(log));
        self.note(&format!(
            "Failed: the check {command}. An agent works on a fix."
        ));
        self.publish();
        let fix = task::fix(crew.clone(), job);
        tokio::pin!(fix);
        let outcome = loop {
            tokio::select! {
                outcome = &mut fix => break outcome,
                Some(control) = self.control.recv() => self.handle(control, &mut VecDeque::new())?,
            }
        };
        if self.stopping {
            return Ok(Some(Flow::Stopped));
        }
        match outcome {
            Ok(commit) => {
                let thread = match self.status.steps.get(index) {
                    Some(RunStep::Check { fixer, .. }) => fixer.clone(),
                    _ => None,
                };
                self.record(RunEvent::CheckFixed {
                    step: index,
                    command: command.clone(),
                    commit: commit.clone(),
                    thread,
                })?;
                let fixed = commit.as_deref().map_or_else(
                    || "no changes".to_owned(),
                    |commit| git::short(commit).to_owned(),
                );
                self.note(&format!("Taken: a fix for the check {command}, {fixed}."));
                Ok(Some(Flow::Continue))
            }
            Err(error) => {
                let message = redact_text(&format!("{error:#}"));
                self.note(&format!(
                    "Failed: no fix for the check {command}: {message}"
                ));
                Ok(None)
            }
        }
    }

    /// Wait for the answer to `card`, handling everything else meanwhile.
    /// `None` when the plan is paused first.
    async fn wait_for(&mut self, card: u64) -> Result<Option<usize>> {
        loop {
            if let Some((answered, choice)) = self.answered.take()
                && answered == card
            {
                return Ok(Some(choice));
            }
            if self.pausing {
                return Ok(None);
            }
            let control = self
                .control
                .recv()
                .await
                .context("The plan's controls closed")?;
            self.handle(control, &mut VecDeque::new())?;
        }
    }

    fn handle(&mut self, control: Control, waiting: &mut VecDeque<(u32, Why)>) -> Result<()> {
        match control {
            Control::Pause => {
                self.pausing = true;
                if self.status.state == RunState::Running {
                    self.status.state = RunState::Pausing;
                }
            }
            Control::Started { task, thread } => {
                self.record(RunEvent::TaskStarted { task, thread })?;
                self.sync_task(task);
            }
            Control::Ask {
                task,
                question,
                reply,
            } => {
                self.add_card(task, question, CardAction::Approval { task, reply })?;
                if let Some(task) = task {
                    self.set_task(task, |run| run.state = TaskRunState::NeedsYou);
                }
            }
            Control::FixStarted { step, thread } => {
                if let Some(RunStep::Check { fixer, .. }) = self.status.steps.get_mut(step) {
                    *fixer = Some(thread);
                }
            }
            Control::Answer {
                card,
                choice,
                reply,
            } => self.answer(card, choice, reply, waiting)?,
        }
        self.publish();
        Ok(())
    }

    fn answer(
        &mut self,
        card: u64,
        choice: usize,
        reply: oneshot::Sender<Result<(), String>>,
        waiting: &mut VecDeque<(u32, Why)>,
    ) -> Result<()> {
        let Some(at) = self.cards.iter().position(|(id, _)| *id == card) else {
            let _ = reply.send(Err("That card has been answered already".to_owned()));
            return Ok(());
        };
        let Some(label) = self
            .status
            .cards
            .iter()
            .find(|shown| shown.id == card)
            .and_then(|shown| shown.choices.get(choice))
            .cloned()
        else {
            let _ = reply.send(Err("That card has no such choice".to_owned()));
            return Ok(());
        };
        let (_, action) = self.cards.remove(at);
        self.status.cards.retain(|shown| shown.id != card);
        self.record(RunEvent::Answered {
            card,
            choice: label,
        })?;
        let _ = reply.send(Ok(()));
        match action {
            CardAction::Approval { task, reply } => {
                let _ = reply.send(choice);
                let asking = self.cards.iter().any(|(_, action)| {
                    matches!(action, CardAction::Approval { task: other, .. } if *other == task)
                });
                if let Some(task) = task
                    && !asking
                {
                    self.set_task(task, |run| run.state = TaskRunState::Working);
                }
            }
            CardAction::TaskFailed(task) => match choice {
                0 => {
                    let error = self
                        .progress
                        .tasks
                        .get(&task)
                        .and_then(|progress| progress.last_error.clone())
                        .unwrap_or_default();
                    waiting.push_back((task, Why::Retry(error)));
                    self.set_task(task, |run| run.state = TaskRunState::Waiting);
                }
                1 => self.drop_task(task)?,
                _ => self.stopping = true,
            },
            CardAction::Blocking => self.answered = Some((card, choice)),
        }
        Ok(())
    }

    fn drop_task(&mut self, number: u32) -> Result<()> {
        self.record(RunEvent::TaskDropped { task: number })?;
        self.edit_plan(|text| set_task_mark_in_text(text, number, TaskStatus::Dropped));
        self.set_task(number, |task| task.state = TaskRunState::Dropped);
        Ok(())
    }

    fn dropped(&self, number: u32) -> bool {
        self.progress
            .tasks
            .get(&number)
            .is_some_and(|progress| progress.dropped)
    }

    fn add_card(
        &mut self,
        task: Option<u32>,
        question: Question,
        action: CardAction,
    ) -> Result<u64> {
        let id = self.next_card;
        self.next_card += 1;
        let title = redact_text(&question.title);
        self.record(RunEvent::Asked {
            card: id,
            title: title.clone(),
        })?;
        self.status.cards.push(RunCard {
            id,
            task,
            title,
            detail: question.detail.as_deref().map(redact_text),
            choices: question.choices,
        });
        self.cards.push((id, action));
        Ok(id)
    }

    fn record(&mut self, event: RunEvent) -> Result<()> {
        self.log.add(event.clone())?;
        self.progress.apply(crate::plan::now_ms(), event);
        Ok(())
    }

    fn sync_task(&mut self, number: u32) {
        let progress = self
            .progress
            .tasks
            .get(&number)
            .cloned()
            .unwrap_or_default();
        self.set_task(number, |task| {
            task.attempt = progress.tries();
            task.thread = progress.thread;
            task.started_at_ms = progress.started_at_ms;
            task.finished_at_ms = progress.finished_at_ms;
        });
    }

    fn set_task(&mut self, number: u32, change: impl FnOnce(&mut RunTask)) {
        if let Some(task) = self
            .status
            .tasks
            .iter_mut()
            .find(|task| task.number == number)
        {
            let before = task.state;
            change(task);
            if task.state != before {
                task.timeline.push(TaskMark {
                    at_ms: crate::plan::now_ms(),
                    state: task.state,
                });
            }
        }
    }

    fn set_check(&mut self, index: usize, state: CheckRunState, log: Option<&Path>) {
        if let Some(RunStep::Check {
            state: shown,
            log: shown_log,
            ..
        }) = self.status.steps.get_mut(index)
        {
            *shown = state;
            if let Some(log) = log {
                *shown_log = Some(log.display().to_string());
            }
        }
    }

    fn publish(&self) {
        self.host.watcher.status(&self.status);
    }

    /// Change the plan file in place. The file is the person's too, so an
    /// edit that can't be made, such as while they have it half rewritten,
    /// is left out rather than stopping the run.
    fn edit_plan(&self, edit: impl FnOnce(&str) -> std::result::Result<String, String>) {
        let saved = (|| -> Result<()> {
            let text = std::fs::read_to_string(&self.markdown)?;
            let edited = edit(&text).map_err(anyhow::Error::msg)?;
            let dir = self
                .markdown
                .parent()
                .context("The plan file has no folder")?;
            let file = tempfile::NamedTempFile::new_in(dir)?;
            std::fs::write(file.path(), edited)?;
            if let Ok(meta) = std::fs::metadata(&self.markdown) {
                let _ = std::fs::set_permissions(file.path(), meta.permissions());
            }
            file.persist(&self.markdown).map_err(|error| error.error)?;
            Ok(())
        })();
        if let Err(error) = saved {
            tracing::warn!(%error, "could not update the plan file");
        }
    }

    /// Add a progress note with this computer's local time.
    fn note(&self, text: &str) {
        let time = chrono::Local::now().format("%H:%M");
        let note = format!("- {time} {text}");
        self.edit_plan(|plan| add_progress_in_text(plan, &note));
    }
}

/// The branch a task works on. Not under `plan/<slug>/`: git can't have a
/// branch and a folder of branches by the same name.
fn task_branch(plan_branch: &str, number: u32) -> String {
    format!("{plan_branch}.t{number}")
}

fn title_of(plan: &Plan, number: u32) -> Option<String> {
    plan.groups
        .iter()
        .flat_map(|group| &group.tasks)
        .find(|task| task.number == number)
        .map(|task| task.title.clone())
}

/// A folder name for a repository's worktrees: its own name, and a hash of
/// where it is so two checkouts of one name don't share.
fn repo_key(repo: &Path) -> String {
    let name = repo
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("repo");
    // FNV-1a: stable across builds, unlike the standard hasher.
    let hash = repo
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("{name}-{:08x}", hash as u32)
}

/// The run's state as its log tells it, without reading the script: for a
/// plan that isn't running in this process. `None` when it never started.
pub fn idle_status(workspace: &Path, slug: &str) -> Result<Option<PlanRunStatus>> {
    let (markdown, _, log) = plan_files(workspace, slug)?;
    if !log.exists() {
        return Ok(None);
    }
    let progress = Progress::read(&RunLog::new(log))?;
    let text = std::fs::read_to_string(&markdown)
        .with_context(|| format!("Could not read {}", markdown.display()))?;
    let plan = parse(&text).map_err(|error| anyhow!("The plan doesn't parse: {error}"))?;
    Ok(Some(status_of(workspace, slug, &plan, &[], &progress)))
}

fn status_of(
    workspace: &Path,
    slug: &str,
    plan: &Plan,
    steps: &[Step],
    progress: &Progress,
) -> PlanRunStatus {
    let titles: HashMap<u32, String> = plan
        .groups
        .iter()
        .flat_map(|group| &group.tasks)
        .map(|task| (task.number, task.title.clone()))
        .collect();
    let task = |group: &str, number: u32, model: &str, effort: &str| {
        let own = progress.tasks.get(&number).cloned().unwrap_or_default();
        let state = if own.dropped {
            TaskRunState::Dropped
        } else if progress.taken.contains_key(group) {
            TaskRunState::Taken
        } else if own.finished.is_some() {
            TaskRunState::Finished
        } else if own.failed {
            TaskRunState::Failed
        } else {
            TaskRunState::Waiting
        };
        RunTask {
            number,
            group: group.to_owned(),
            title: titles.get(&number).cloned().unwrap_or_default(),
            model: model.to_owned(),
            effort: effort.to_owned(),
            state,
            attempt: own.tries(),
            started_at_ms: own.started_at_ms,
            finished_at_ms: own.finished_at_ms,
            thread: own.thread,
            note: own.failed.then_some(own.last_error).flatten(),
            timeline: own.marks,
        }
    };
    let mut tasks = Vec::new();
    let mut run_steps = Vec::new();
    let mut step = steps.len();
    if steps.is_empty() {
        for group in &plan.groups {
            let name = group.letter.to_string();
            for planned in &group.tasks {
                tasks.push(task(&name, planned.number, "", ""));
            }
        }
        step = 0;
    }
    for (index, script) in steps.iter().enumerate() {
        let done = match script {
            Step::Group { name, tasks: group } => {
                run_steps.push(RunStep::Group {
                    name: name.clone(),
                    commit: progress.taken.get(name).cloned().flatten(),
                });
                for planned in group {
                    tasks.push(task(
                        name,
                        planned.number,
                        &planned.model,
                        planned.effort.as_str(),
                    ));
                }
                progress.taken.contains_key(name)
            }
            Step::Check { command } => {
                let state = if progress.check_done(index, command) {
                    CheckRunState::Passed
                } else if progress
                    .checks_failed
                    .iter()
                    .any(|(failed, run)| *failed == index && run == command)
                {
                    CheckRunState::Failed
                } else {
                    CheckRunState::Waiting
                };
                run_steps.push(RunStep::Check {
                    command: command.clone(),
                    state,
                    log: None,
                    fixer: progress.fixers.get(&index).cloned(),
                });
                state == CheckRunState::Passed
            }
        };
        if !done && step == steps.len() {
            step = index;
        }
    }
    let state = match (progress.ended, &progress.setup) {
        (Some(Ended::Done), _) => RunState::Done,
        (Some(Ended::Paused), _) => RunState::Paused,
        (Some(Ended::Stopped), _) => RunState::Stopped,
        (Some(Ended::Failed), _) => RunState::Failed,
        (None, Some(_)) => RunState::Running,
        (None, None) => RunState::Paused,
    };
    PlanRunStatus {
        slug: slug.to_owned(),
        title: plan.title.clone(),
        workspace: workspace.display().to_string(),
        state,
        branch: progress.setup.as_ref().map(|setup| setup.branch.clone()),
        step: step.min(steps.len().saturating_sub(1)),
        steps: run_steps,
        tasks,
        cards: Vec::new(),
        error: progress.error.clone(),
    }
}
