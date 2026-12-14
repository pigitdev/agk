//! A plan's run: the script's steps in order, each group's tasks done by
//! workers at most `at_once` at a time, each group taken in one commit on
//! the plan's branch, the checks between, and a card whenever it needs the
//! person. Everything it does goes in its log, so it carries on from there.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::{
    AnswersPolicy, CheckRunState, NOTE_META, Plan, PlanRunStatus, PlanTask, ProgressKind, RunCard,
    RunState, RunStep, RunTask, TaskMark, TaskRunState, TaskStatus, add_progress_in_text, parse,
    set_field_in_text, set_task_mark_in_text,
};
use anyhow::{Context as _, Result, anyhow, bail};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use tokio::sync::{mpsc, oneshot};

use crate::plan::draft::plans_dir_inside;
use crate::tools::session::redact_text;

use super::git::{self, Taken};
use super::goal_check::{self, GoalCheck, GoalVerdict};
use super::harness::{AgentHarness, CheckJob, Checker, Question, RunWatcher, Unstarted};
use super::log::{Ended, Progress, ReplanKind, RunEvent, RunLog, Setup};
use super::recover::{self, Coordinator, Failing, Limits, Recovery, Replan, ReplanCause};
use super::script::{ScriptTask, Step, plan_steps};
use super::task::{self, Crew, Finished, Job, Why};

/// What a run hears while it goes.
pub(super) enum Control {
    Pause,
    /// Stop now: agents at work stop where they are.
    Stop,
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
    /// Where agk keeps the plans it trusts. A plan its coordinator rewrote
    /// stays trusted.
    pub trust: Option<crate::plan::PlanTrust>,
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

    /// Stop now: agents at work stop where they are, and the plan can carry
    /// on later from its log.
    pub fn stop(&self) {
        self.stop_reading.store(true, Ordering::Release);
        let _ = self.control.send(Control::Stop);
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
    /// The coordinator rewrote the plan's tasks, and the run carries on
    /// with them.
    Replanned,
    /// Part of the group was taken and a task set aside runs again on top
    /// of it, so the group's tasks run again.
    Again,
}

/// A replan the run makes once its agents are idle.
struct PendingReplan {
    /// The task whose failure or drop led to it, when one did.
    task: Option<u32>,
    cause: ReplanCause,
}

/// What a group's tasks run with.
struct GroupContext<'a> {
    crew: &'a Arc<Crew>,
    coordinator: &'a Arc<Coordinator>,
    plan: &'a Plan,
    setup: &'a Setup,
    plan_tree: &'a Path,
    tasks: &'a [ScriptTask],
}

type Running = FuturesUnordered<BoxFuture<'static, (u32, Result<Finished>)>>;
type Recovering = FuturesUnordered<BoxFuture<'static, (u32, Result<Recovery>)>>;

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
const REPLAN: &str = "Replan";
const DROP: &str = "Drop it";
const STOP: &str = "Stop the plan";
const CHECK_AGAIN: &str = "Check the goal again";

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
    /// The models the harness offers, when it says.
    offered: Vec<String>,
    replan: Option<PendingReplan>,
    /// The failed tasks the coordinator is looking at now.
    looking: BTreeSet<u32>,
    /// Tasks dropped in the group under way, which groups after it may
    /// have counted on.
    dropped_lately: Vec<u32>,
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
            note: None,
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
            offered: Vec::new(),
            replan: None,
            looking: BTreeSet::new(),
            dropped_lately: Vec::new(),
        };
        Ok((run, handle))
    }

    /// Run until the plan is done, paused, stopped or can't go on, and hand
    /// back how it ended and the plan's lock.
    pub async fn run(mut self) -> (PlanRunStatus, RunLock) {
        // A plan its coordinator rewrote runs on from the new script.
        let outcome = loop {
            match self.drive().await {
                Ok(Flow::Replanned) => {}
                outcome => break outcome,
            }
        };
        let (event, state) = match outcome {
            Ok(Flow::Continue) => (RunEvent::Done, RunState::Done),
            Ok(Flow::Paused | Flow::Replanned | Flow::Again) => {
                (RunEvent::Paused, RunState::Paused)
            }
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
                self.status.note = None;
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
        self.offered = self.host.harness.models(&self.request.workspace).await;
        let coordinator = Arc::new(Coordinator {
            harness: self.host.harness.clone(),
            workspace: self.request.workspace.clone(),
            session: setup.session.clone(),
            model: plan.front_matter.coordinator.model.clone(),
            effort: plan.front_matter.coordinator.effort,
        });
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
                    let at = GroupContext {
                        crew: &crew,
                        coordinator: &coordinator,
                        plan: &plan,
                        setup: &setup,
                        plan_tree: &plan_tree,
                        tasks,
                    };
                    let flow = self.run_group(&at, name).await?;
                    let dropped = std::mem::take(&mut self.dropped_lately);
                    let later = steps[index + 1..].iter().any(|step| {
                        matches!(step, Step::Group { name, .. } if !self.progress.taken.contains_key(name))
                    });
                    // Groups after a dropped task may count on its work, so
                    // the coordinator looks at what they need.
                    if matches!(flow, Flow::Continue) && later && !dropped.is_empty() {
                        let pending = PendingReplan {
                            task: dropped.first().copied(),
                            cause: ReplanCause::Dropped(dropped),
                        };
                        self.replan(&at, pending).await?.unwrap_or(Flow::Continue)
                    } else {
                        flow
                    }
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
        // Every group is taken: the plan is done only when its goal holds
        // on its branch.
        let at = GroupContext {
            crew: &crew,
            coordinator: &coordinator,
            plan: &plan,
            setup: &setup,
            plan_tree: &plan_tree,
            tasks: &[],
        };
        self.check_goal(&at).await
    }

    /// Check the plan's goal on its branch: done when met, a replan for
    /// what is missing when not yet, and a card when it is stuck or
    /// couldn't be checked.
    async fn check_goal(&mut self, at: &GroupContext<'_>) -> Result<Flow> {
        let markdown = std::fs::read_to_string(&self.markdown)
            .with_context(|| format!("Could not read {}", self.markdown.display()))?;
        let current =
            parse(&markdown).map_err(|error| anyhow!("The plan doesn't parse: {error}"))?;
        let root = at.plan_tree.join(&at.crew.prefix);
        let check = GoalCheck {
            plan: &current,
            tree: at.plan_tree,
            root: &root,
            base: &at.setup.base,
            checks: self
                .progress
                .checks_done
                .iter()
                .map(|(_, command)| command.clone())
                .collect(),
        };
        self.status.note = Some("The coordinator checks the plan's goal".to_owned());
        self.publish();
        let checking = goal_check::check_goal(at.coordinator, &check);
        tokio::pin!(checking);
        let verdict = loop {
            tokio::select! {
                verdict = &mut checking => break verdict,
                Some(control) = self.control.recv() => {
                    self.handle(control, &mut VecDeque::new())?;
                    // The check changes nothing, so a pause doesn't wait
                    // on it: it runs again when the plan carries on.
                    if self.stopping || self.pausing {
                        self.status.note = None;
                        return Ok(self.halted());
                    }
                }
            }
        };
        self.status.note = None;
        match verdict {
            Ok(GoalVerdict::Met(why)) => {
                self.note_with(ProgressKind::Checked, "the goal is met", None, Some(&why));
                Ok(Flow::Continue)
            }
            Ok(GoalVerdict::NotYet { why, missing }) => {
                let why = redact_text(&why);
                let missing = redact_text(&missing);
                self.note_with(
                    ProgressKind::Checked,
                    "the goal isn't met yet",
                    None,
                    Some(&format!("{why}\n{missing}")),
                );
                let pending = PendingReplan {
                    task: None,
                    cause: ReplanCause::GoalNotMet(missing),
                };
                Ok(self.replan(at, pending).await?.unwrap_or(Flow::Paused))
            }
            Ok(GoalVerdict::Stuck(why)) => {
                let why = redact_text(&why);
                self.note_with(ProgressKind::Checked, "the goal is stuck", None, Some(&why));
                self.goal_card("The plan's goal is stuck", &why).await
            }
            Err(error) => {
                let message = redact_text(&format!("{error:#}"));
                self.note_with(
                    ProgressKind::Failed,
                    "the goal couldn't be checked",
                    None,
                    Some(&message),
                );
                self.goal_card("The plan's goal couldn't be checked", &message)
                    .await
            }
        }
    }

    /// The plan's goal needs the person: they check it again or stop the
    /// plan.
    async fn goal_card(&mut self, title: &str, detail: &str) -> Result<Flow> {
        let card = self.add_card(
            None,
            Question {
                title: title.to_owned(),
                detail: Some(detail.to_owned()),
                choices: vec![CHECK_AGAIN.to_owned(), STOP.to_owned()],
            },
            CardAction::Blocking,
        )?;
        self.publish();
        match self.wait_for(card).await? {
            None => Ok(self.halted()),
            // The run reads the plan again, and every group is taken, so the
            // goal is checked again.
            Some(0) => Ok(Flow::Replanned),
            Some(_) => Ok(Flow::Stopped),
        }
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

    /// Start the plan's branch, from `HEAD` or from the `base` its draft
    /// names, and record where the run keeps its worktrees.
    async fn set_up(&mut self, repo: &Path) -> Result<Setup> {
        let root = self
            .host
            .worktrees
            .clone()
            .context("agk has no folder for plan worktrees; set AGK_DATA_DIR")?;
        // A goal handed from its session brings the session's work: its
        // commit, or a snapshot of it (RFC-123). A plan that ran before
        // has a branch, and starts again from `HEAD`.
        let planned = std::fs::read_to_string(&self.markdown)
            .ok()
            .and_then(|text| parse(&text).ok())
            .filter(|plan| plan.front_matter.branch.is_none())
            .and_then(|plan| plan.front_matter.base);
        let base = match planned {
            Some(base) if base.is_empty() || !base.chars().all(|c| c.is_ascii_hexdigit()) => {
                bail!("The plan starts from {base}, which isn't a commit id")
            }
            Some(base) => git::git(
                repo,
                &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
            )
            .await
            .with_context(|| format!("The plan starts from {base}, which isn't a commit here"))?,
            None => git::head(&self.request.workspace).await?,
        };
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
        // A plan written by hand belongs to the session that starts it.
        let owned = std::fs::read_to_string(&self.markdown)
            .ok()
            .and_then(|text| parse(&text).ok())
            .is_some_and(|plan| plan.front_matter.session.is_some());
        if !owned {
            let session = setup.session.clone();
            self.edit_plan(|text| set_field_in_text(text, "session", &session));
        }
        self.note(&format!(
            "Started on {branch}{NOTE_META}{}",
            git::short(&base)
        ));
        Ok(setup)
    }

    async fn run_group(&mut self, at: &GroupContext<'_>, name: &str) -> Result<Flow> {
        loop {
            if let Some(flow) = self.run_tasks(at).await? {
                return Ok(flow);
            }
            match self
                .take_group(at.plan, at.setup, at.plan_tree, name, at.tasks)
                .await?
            {
                Flow::Again => {}
                flow => return Ok(flow),
            }
        }
    }

    /// Run the group's tasks until each is finished or dropped. `None` when
    /// they are, and the group can be taken.
    async fn run_tasks(&mut self, at: &GroupContext<'_>) -> Result<Option<Flow>> {
        let at_once = at.plan.front_matter.at_once.max(1);
        let mut waiting = VecDeque::new();
        let mut recovering = Recovering::new();
        for task in at.tasks {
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
                self.after_failure(task.number, at, &mut waiting, &mut recovering)?;
            } else if progress.thread.is_some() {
                waiting.push_back((task.number, Why::CarryOn));
            } else {
                waiting.push_back((task.number, Why::Fresh));
            }
        }
        let mut running = Running::new();
        loop {
            while !self.pausing
                && !self.stopping
                && self.replan.is_none()
                && running.len() < at_once
            {
                let Some((number, why)) = waiting.pop_front() else {
                    break;
                };
                let Some(script) = at.tasks.iter().find(|task| task.number == number) else {
                    continue;
                };
                let job = self.job(at.plan, at.setup, script, why);
                let effort = job.effort.as_str();
                let model = job.model.clone();
                self.set_task(number, |task| {
                    task.state = TaskRunState::Working;
                    task.note = None;
                    task.model = model;
                    effort.clone_into(&mut task.effort);
                });
                let crew = at.crew.clone();
                running.push(Box::pin(
                    async move { (number, task::work(crew, job).await) },
                ));
            }
            self.publish();
            if self.stopping {
                return Ok(Some(Flow::Stopped));
            }
            // The coordinator's look at a failed task changes nothing until
            // it answers, so a pause doesn't wait on it: the coordinator
            // looks again when the plan carries on.
            if self.pausing && running.is_empty() {
                self.let_go_of_looks();
                return Ok(Some(Flow::Paused));
            }
            if running.is_empty() && recovering.is_empty() {
                if let Some(pending) = self.replan.take() {
                    match self.replan(at, pending).await? {
                        Some(flow) => return Ok(Some(flow)),
                        None => continue,
                    }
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
                    self.task_ended(number, outcome, at, &mut waiting, &mut recovering)?;
                }
                Some((number, outcome)) = recovering.next(), if !recovering.is_empty() => {
                    self.recovered(number, outcome, &mut waiting)?;
                }
                Some(control) = self.control.recv() => self.handle(control, &mut waiting)?,
            }
        }
        Ok(None)
    }

    fn job(&self, plan: &Plan, setup: &Setup, script: &ScriptTask, why: Why) -> Job {
        let task = plan
            .groups
            .iter()
            .flat_map(|group| &group.tasks)
            .find(|task| task.number == script.number);
        let progress = self.progress.tasks.get(&script.number);
        // The coordinator's change to a task that kept failing, if it made one.
        let recovery = progress.and_then(|progress| progress.recovery.clone());
        let brief = match &recovery {
            Some(recovery) => recovery.brief.clone(),
            None => task.map(|task| task.brief.clone()).unwrap_or_default(),
        };
        let base = recovery
            .as_ref()
            .map_or(script.effort, |recovery| recovery.effort);
        // A task that failed runs again with more thought, within the
        // plan's limit.
        let effort = match why {
            Why::Retry(_) => base.raised(plan.front_matter.workers.effort),
            Why::Fresh | Why::CarryOn => base,
        };
        let goal = PlanTask {
            number: script.number,
            status: TaskStatus::Pending,
            title: String::new(),
            brief: brief.clone(),
        }
        .done_when();
        let named = recovery
            .as_ref()
            .map_or_else(|| script.model.clone(), |recovery| recovery.model.clone());
        // A model the account can't run would fail before the agent starts,
        // so the task moves to one the plan allows that it can.
        let limits = Limits::new(plan, &self.offered, &self.progress.unavailable);
        let model = match limits.substitute() {
            Some(other) if !limits.allows(&named) => {
                if why == Why::Fresh {
                    self.note_with(
                        ProgressKind::Moved,
                        &format!("task {} to {other}", script.number),
                        None,
                        Some(&format!("{named} can't run for this account.")),
                    );
                }
                other
            }
            _ => named,
        };
        let set_aside = progress
            .and_then(|progress| progress.set_aside.clone())
            .map(|aside| (aside.saved, aside.files));
        Job {
            number: script.number,
            title: task.map(|task| task.title.clone()).unwrap_or_default(),
            brief,
            goal,
            model,
            effort,
            worktree: setup.worktrees.join(format!("t{}", script.number)),
            branch: task_branch(&setup.branch, script.number),
            thread: progress.and_then(|progress| progress.thread.clone()),
            why,
            recovered: recovery.map(|recovery| recovery.why),
            earlier: self.earlier_reports(plan, script.number),
            set_aside,
        }
    }

    /// What the tasks in the groups before task `number`'s reported, one
    /// line each.
    fn earlier_reports(&self, plan: &Plan, number: u32) -> Vec<String> {
        let Some(at) = plan
            .groups
            .iter()
            .position(|group| group.tasks.iter().any(|task| task.number == number))
        else {
            return Vec::new();
        };
        plan.groups[..at]
            .iter()
            .flat_map(|group| &group.tasks)
            .filter_map(|task| {
                let report = self.progress.tasks.get(&task.number)?.report.as_deref()?;
                (!report.is_empty())
                    .then(|| format!("Task {}, {}: {report}", task.number, task.title))
            })
            .collect()
    }

    fn task_ended(
        &mut self,
        number: u32,
        outcome: Result<Finished>,
        at: &GroupContext<'_>,
        waiting: &mut VecDeque<(u32, Why)>,
        recovering: &mut Recovering,
    ) -> Result<()> {
        // What the task sent before it ended comes first, such as the
        // thread it started, which a retry carries on. A turn that ends in
        // the poll that started it leaves that still queued.
        while let Ok(control) = self.control.try_recv() {
            self.handle(control, waiting)?;
        }
        match outcome {
            Ok(Finished { commit, report }) => {
                self.record(RunEvent::TaskFinished {
                    task: number,
                    commit,
                    report: (!report.is_empty()).then(|| redact_text(&report)),
                })?;
                self.sync_task(number);
                self.set_task(number, |task| task.state = TaskRunState::Finished);
            }
            Err(error) => {
                let blocked = error.downcast_ref::<task::Blocked>().is_some();
                let unstarted = error.downcast_ref::<Unstarted>().is_some();
                let message = redact_text(&format!("{error:#}"));
                let model = self
                    .status
                    .tasks
                    .iter()
                    .find(|task| task.number == number)
                    .map(|task| task.model.clone())
                    .filter(|model| unstarted && !model.is_empty());
                self.record(RunEvent::TaskFailed {
                    task: number,
                    error: message,
                    blocked,
                    unstarted,
                    model,
                })?;
                self.after_failure(number, at, waiting, recovering)?;
            }
        }
        self.publish();
        Ok(())
    }

    /// What a failed task does next. Its first plain failure runs it again
    /// with more thought. A second one, a block, or an agent that never
    /// started goes to the coordinator, which changes the task. When the
    /// changed task fails too, the coordinator rewrites the plan's tasks;
    /// a block after that change waits on the person.
    fn after_failure(
        &mut self,
        number: u32,
        at: &GroupContext<'_>,
        waiting: &mut VecDeque<(u32, Why)>,
        recovering: &mut Recovering,
    ) -> Result<()> {
        let progress = self
            .progress
            .tasks
            .get(&number)
            .cloned()
            .unwrap_or_default();
        let error = progress.last_error.clone().unwrap_or_default();
        if progress.recovery.is_some() {
            if progress.blocked {
                return self.blocked_card(number, &error);
            }
            return self.want_replan(number, &error, false);
        }
        if progress.blocked || progress.unstarted || progress.failures > 1 {
            self.start_recovery(number, &progress, at, recovering);
            return Ok(());
        }
        waiting.push_back((number, Why::Retry(error.clone())));
        self.set_task(number, |task| {
            task.state = TaskRunState::Waiting;
            task.note = Some(format!("Failed once, so it runs again: {error}"));
        });
        Ok(())
    }

    /// Have the coordinator look at why task `number` keeps failing.
    fn start_recovery(
        &mut self,
        number: u32,
        progress: &super::log::TaskProgress,
        at: &GroupContext<'_>,
        recovering: &mut Recovering,
    ) {
        let Some(script) = at.tasks.iter().find(|task| task.number == number) else {
            return;
        };
        let job = self.job(at.plan, at.setup, script, Why::Fresh);
        let own = job.worktree.join(&at.crew.prefix);
        let root = if own.is_dir() {
            own
        } else {
            at.plan_tree.join(&at.crew.prefix)
        };
        let failing = Failing {
            number,
            title: job.title,
            brief: job.brief,
            model: job.model,
            effort: job.effort,
            errors: progress.errors.clone(),
            blocked: progress.blocked,
            unstarted: progress.unstarted,
            root,
        };
        let limits = Limits::new(at.plan, &self.offered, &self.progress.unavailable);
        let coordinator = at.coordinator.clone();
        let plan = at.plan.clone();
        self.set_task(number, |task| {
            task.state = TaskRunState::Failed;
            task.note = Some("The coordinator looks at why it failed".to_owned());
        });
        self.looking.insert(number);
        recovering.push(Box::pin(async move {
            let outcome = recover::recover(&coordinator, &plan, &failing, &limits).await;
            (number, outcome)
        }));
    }

    /// What the coordinator made of a task that kept failing.
    fn recovered(
        &mut self,
        number: u32,
        outcome: Result<Recovery>,
        waiting: &mut VecDeque<(u32, Why)>,
    ) -> Result<()> {
        self.looking.remove(&number);
        let error = self
            .progress
            .tasks
            .get(&number)
            .and_then(|progress| progress.last_error.clone())
            .unwrap_or_default();
        match outcome {
            Ok(Recovery::Retry {
                brief,
                model,
                effort,
                why,
            }) => {
                let why = redact_text(&why);
                self.record(RunEvent::Recovered {
                    task: number,
                    brief,
                    model: model.clone(),
                    effort,
                    why: why.clone(),
                })?;
                self.note_with(
                    ProgressKind::Learned,
                    &format!("task {number} runs again"),
                    Some(&format!("{model} · {}", effort.as_str())),
                    Some(&why),
                );
                waiting.push_back((number, Why::Fresh));
                self.set_task(number, |task| {
                    task.state = TaskRunState::Waiting;
                    task.note = Some(format!("Runs again on {model}: {why}"));
                });
            }
            Ok(Recovery::Replan(why)) => {
                let why = redact_text(&why);
                self.note_with(
                    ProgressKind::Learned,
                    &format!("task {number} can't work as the plan has it"),
                    None,
                    Some(&why),
                );
                self.want_replan(number, &error, false)?;
            }
            Ok(Recovery::Ask(why)) => {
                let why = redact_text(&why);
                self.failed_card(
                    number,
                    format!("Task {number} needs you"),
                    &format!("{error}\n\n{why}"),
                )?;
            }
            Err(failure) => {
                let message = redact_text(&format!("{failure:#}"));
                self.failed_card(
                    number,
                    format!("Task {number} needs you"),
                    &format!("{error}\n\nThe coordinator couldn't look into it: {message}"),
                )?;
            }
        }
        self.publish();
        Ok(())
    }

    /// The run pauses while the coordinator looks at failed tasks: their
    /// looks end unanswered, to start again when the plan carries on.
    fn let_go_of_looks(&mut self) {
        for number in std::mem::take(&mut self.looking) {
            self.set_task(number, |task| {
                task.note = Some("The coordinator looks at it when the plan carries on".to_owned());
            });
        }
    }

    /// Rewrite the plan's tasks once its agents are idle. The same failure
    /// after a replan means replanning isn't getting closer, so the person
    /// decides instead.
    fn want_replan(&mut self, number: u32, error: &str, asked: bool) -> Result<()> {
        if !asked && self.progress.replans.iter().any(|after| after == error) {
            return self.failed_card(
                number,
                format!("Task {number} failed the same way after the plan changed"),
                error,
            );
        }
        if self.replan.is_none() {
            self.replan = Some(PendingReplan {
                task: Some(number),
                cause: if asked {
                    ReplanCause::Asked
                } else {
                    ReplanCause::Failed
                },
            });
        }
        self.set_task(number, |task| {
            task.state = TaskRunState::Failed;
            task.note = Some("The coordinator rewrites the plan's tasks".to_owned());
        });
        Ok(())
    }

    /// Have the coordinator rewrite the plan's tasks. The flow to follow
    /// when it did; `None` when it couldn't, and a card waits.
    async fn replan(
        &mut self,
        at: &GroupContext<'_>,
        pending: PendingReplan,
    ) -> Result<Option<Flow>> {
        let number = pending.task;
        let progress = number
            .and_then(|number| self.progress.tasks.get(&number).cloned())
            .unwrap_or_default();
        // What led here, as the log and the notes say it.
        let error = match &pending.cause {
            ReplanCause::Failed | ReplanCause::Asked => {
                progress.last_error.clone().unwrap_or_default()
            }
            ReplanCause::Dropped(numbers) => format!(
                "task {} dropped",
                numbers
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            ReplanCause::GoalNotMet(missing) => format!("goal not met: {missing}"),
        };
        let markdown = std::fs::read_to_string(&self.markdown)
            .with_context(|| format!("Could not read {}", self.markdown.display()))?;
        let script = std::fs::read_to_string(&self.script)
            .with_context(|| format!("Could not read {}", self.script.display()))?;
        // The plan as it stands now, with the notes and marks of this run.
        let current =
            parse(&markdown).map_err(|error| anyhow!("The plan doesn't parse: {error}"))?;
        let limits = Limits::new(&current, &self.offered, &self.progress.unavailable);
        let request = Replan {
            plan: current,
            markdown,
            script,
            number,
            errors: progress.errors.clone(),
            recovered: progress
                .recovery
                .as_ref()
                .map(|recovery| recovery.why.clone()),
            cause: pending.cause.clone(),
            root: at.plan_tree.join(&at.crew.prefix),
        };
        self.publish();
        let coordinator = at.coordinator.clone();
        let snapshot = self.progress.clone();
        let stop = self.stop_reading.clone();
        let work =
            async move { recover::replan(&coordinator, &request, &snapshot, &limits, stop).await };
        tokio::pin!(work);
        // The coordinator's new plan changes nothing until it is written, so
        // a pause or a stop doesn't wait on it: on carrying on, the task's
        // failure asks for one again.
        let waits_for_new_plan = |task: &mut RunTask| {
            task.note = Some("The coordinator rewrites the plan when it carries on".to_owned());
        };
        let set_waiting = |run: &mut Self| {
            if let Some(number) = number {
                run.set_task(number, waits_for_new_plan);
            }
        };
        let outcome = loop {
            tokio::select! {
                outcome = &mut work => break outcome,
                Some(control) = self.control.recv() => {
                    self.handle(control, &mut VecDeque::new())?;
                    if self.stopping || self.pausing {
                        set_waiting(self);
                        return Ok(Some(self.halted()));
                    }
                }
            }
        };
        // A pause or stop asked for as the answer was read stops its script
        // being read, which isn't the answer's fault.
        if outcome.is_err() && self.stop_reading.load(Ordering::Acquire) {
            while let Ok(control) = self.control.try_recv() {
                self.handle(control, &mut VecDeque::new())?;
            }
            set_waiting(self);
            return Ok(Some(self.halted()));
        }
        let replanned = match outcome {
            Ok(replanned) => replanned,
            Err(failure) => {
                let message = redact_text(&format!("{failure:#}"));
                self.note_with(
                    ProgressKind::Failed,
                    &format!("no new plan after {error}"),
                    None,
                    Some(&message),
                );
                match (number, &pending.cause) {
                    (Some(number), ReplanCause::Failed | ReplanCause::Asked) => {
                        self.failed_card(
                            number,
                            format!("Task {number} needs you"),
                            &format!(
                                "{error}\n\nThe plan's tasks couldn't be rewritten: {message}"
                            ),
                        )?;
                    }
                    // Nothing waits on a dropped task: the tasks after it
                    // run as they are, and their own failures say more.
                    (_, ReplanCause::Dropped(_)) => return Ok(Some(Flow::Continue)),
                    _ => {
                        return self
                            .goal_card(
                                "The plan's goal isn't met, and the tasks couldn't change",
                                &format!("{error}\n\n{message}"),
                            )
                            .await
                            .map(Some);
                    }
                }
                self.publish();
                return Ok(None);
            }
        };
        recover::write_plan(&self.markdown, &self.script, &replanned)?;
        if let Some(trust) = &self.host.trust
            && let Err(error) = trust.trust(&self.request.workspace, &self.request.slug)
        {
            tracing::warn!(%error, "could not trust the rewritten plan");
        }
        let waits = at.plan.front_matter.answers != AnswersPolicy::All;
        let why = redact_text(&replanned.why);
        // Tasks not done yet start again from nothing.
        let unfinished: Vec<u32> = at
            .plan
            .groups
            .iter()
            .flat_map(|group| &group.tasks)
            .map(|task| task.number)
            .filter(|number| {
                !self
                    .progress
                    .tasks
                    .get(number)
                    .is_some_and(|progress| progress.finished.is_some() || progress.dropped)
            })
            .collect();
        self.record(RunEvent::Replanned {
            task: number,
            kind: match pending.cause {
                ReplanCause::Failed | ReplanCause::Asked => ReplanKind::Failed,
                ReplanCause::Dropped(_) => ReplanKind::Dropped,
                ReplanCause::GoalNotMet(_) => ReplanKind::GoalNotMet,
            },
            after: error.clone(),
            why: why.clone(),
            waits,
        })?;
        if let Ok((repo, _)) = git::locate(&self.request.workspace).await {
            for task in unfinished {
                let worktree = at.setup.worktrees.join(format!("t{task}"));
                let branch = task_branch(&at.setup.branch, task);
                if let Err(error) = git::remove_worktree(&repo, &worktree, Some(&branch)).await {
                    tracing::warn!(%error, "could not remove a task's worktree");
                }
            }
        }
        self.cards.clear();
        self.status.cards.clear();
        let headline = match &pending.cause {
            ReplanCause::Failed | ReplanCause::Asked => number.map_or_else(
                || "the tasks changed".to_owned(),
                |number| format!("the tasks changed after task {number} failed"),
            ),
            ReplanCause::Dropped(_) => format!("the tasks changed after {error}"),
            ReplanCause::GoalNotMet(_) => "the tasks changed: the goal isn't met yet".to_owned(),
        };
        self.note_with(ProgressKind::Learned, &headline, None, Some(&why));
        if waits {
            self.status.note.clone_from(&self.progress.note);
            return Ok(Some(Flow::Paused));
        }
        Ok(Some(Flow::Replanned))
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
                choices: vec![
                    RUN_AGAIN.to_owned(),
                    REPLAN.to_owned(),
                    DROP.to_owned(),
                    STOP.to_owned(),
                ],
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
        // Tasks whose work conflicts with the rest of the group: the rest is
        // taken first, and they run again on top of it.
        let mut aside: Vec<(u32, Vec<String>)> = Vec::new();
        loop {
            let before = self
                .progress
                .taken_tasks
                .get(name)
                .cloned()
                .unwrap_or_default();
            let kept: Vec<u32> = group
                .iter()
                .map(|task| task.number)
                .filter(|number| {
                    !self.dropped(*number)
                        && !before.contains(number)
                        && !aside.iter().any(|(task, _)| task == number)
                })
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
                Taken::Committed(commit) if aside.is_empty() => {
                    self.record(RunEvent::GroupTaken {
                        group: name.to_owned(),
                        commit: commit.clone(),
                        tasks: kept.clone(),
                    })?;
                    self.mark_taken(&kept);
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
                    self.note(&format!("Taken: group {name}{NOTE_META}{taken}"));
                    self.publish();
                    self.clear_worktrees(setup, group).await;
                    return Ok(Flow::Continue);
                }
                Taken::Committed(commit) => {
                    self.record(RunEvent::GroupPartTaken {
                        group: name.to_owned(),
                        commit: commit.clone(),
                        tasks: kept.clone(),
                    })?;
                    self.mark_taken(&kept);
                    let taken: Vec<ScriptTask> = group
                        .iter()
                        .filter(|task| kept.contains(&task.number))
                        .cloned()
                        .collect();
                    self.clear_worktrees(setup, &taken).await;
                    let repo = git::locate(&self.request.workspace).await.ok();
                    for (number, files) in std::mem::take(&mut aside) {
                        let tries = self
                            .progress
                            .tasks
                            .get(&number)
                            .map_or(0, |progress| progress.set_aside_count)
                            + 1;
                        let branch = task_branch(&setup.branch, number);
                        let saved = format!("{branch}.try{tries}");
                        self.record(RunEvent::TaskSetAside {
                            task: number,
                            saved: Some(saved.clone()),
                            files: files.clone(),
                        })?;
                        if let Some((repo, _)) = &repo {
                            let worktree = setup.worktrees.join(format!("t{number}"));
                            if let Err(error) =
                                git::set_aside(repo, &worktree, &branch, &saved).await
                            {
                                tracing::warn!(%error, "could not set a task's work aside");
                            }
                        }
                        let shown = if files.is_empty() {
                            String::new()
                        } else {
                            format!(" on {}", files.join(", "))
                        };
                        let part = commit.as_deref().map_or_else(
                            || "no changes".to_owned(),
                            |commit| git::short(commit).to_owned(),
                        );
                        self.note_with(
                            ProgressKind::Moved,
                            &format!("task {number} runs again on top of the rest of group {name}"),
                            Some(&part),
                            Some(&format!(
                                "Its work conflicted with the others'{shown}. Its first try is \
                                 kept on {saved}."
                            )),
                        );
                        self.set_task(number, |task| {
                            task.state = TaskRunState::Waiting;
                            task.note =
                                Some(format!("Runs again on top of the rest of group {name}"));
                        });
                    }
                    self.publish();
                    return Ok(Flow::Again);
                }
                Taken::Conflict { task, files } => {
                    let tried = self
                        .progress
                        .tasks
                        .get(&task)
                        .is_some_and(|progress| progress.set_aside_count > 0);
                    if !tried {
                        aside.push((task, files));
                        continue;
                    }
                    // It already ran again on top of the others' work, and
                    // still conflicts: the person decides.
                    let card = self.add_card(
                        Some(task),
                        Question {
                            title: format!(
                                "Task {task}'s work conflicts with the rest of group {name}"
                            ),
                            detail: Some(format!(
                                "It ran again on top of the others' work and still conflicts{}",
                                if files.is_empty() {
                                    ".".to_owned()
                                } else {
                                    format!(" on:\n{}", files.join("\n"))
                                }
                            )),
                            choices: vec![format!("Drop task {task}"), STOP.to_owned()],
                        },
                        CardAction::Blocking,
                    )?;
                    self.publish();
                    match self.wait_for(card).await? {
                        None => return Ok(self.halted()),
                        Some(0) => self.drop_task(task)?,
                        Some(_) => return Ok(Flow::Stopped),
                    }
                }
            }
        }
    }

    /// Mark `tasks` taken in the plan and its status.
    fn mark_taken(&mut self, tasks: &[u32]) {
        for number in tasks {
            let number = *number;
            self.edit_plan(|text| set_task_mark_in_text(text, number, TaskStatus::Taken));
            self.set_task(number, |task| task.state = TaskRunState::Taken);
        }
    }

    /// Take away the worktrees of `tasks`, whose work is on the plan's
    /// branch now, and their branches. A dropped task keeps its branch: its
    /// work isn't anywhere else.
    async fn clear_worktrees(&self, setup: &Setup, tasks: &[ScriptTask]) {
        let Ok((repo, _)) = git::locate(&self.request.workspace).await else {
            return;
        };
        for task in tasks {
            let worktree = setup.worktrees.join(format!("t{}", task.number));
            let branch = task_branch(&setup.branch, task.number);
            let branch = (!self.dropped(task.number)).then_some(branch.as_str());
            if let Err(error) = git::remove_worktree(&repo, &worktree, branch).await {
                tracing::warn!(%error, "could not remove a task's worktree");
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
                    Some(control) = self.control.recv() => {
                        self.handle(control, &mut VecDeque::new())?;
                        if self.stopping {
                            return Ok(Flow::Stopped);
                        }
                    }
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
                None => return Ok(self.halted()),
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
        self.note_with(
            ProgressKind::Failed,
            &format!("the check `{command}`"),
            None,
            Some("An agent works on a fix."),
        );
        self.publish();
        let fix = task::fix(crew.clone(), job);
        tokio::pin!(fix);
        let outcome = loop {
            tokio::select! {
                outcome = &mut fix => break outcome,
                Some(control) = self.control.recv() => {
                    self.handle(control, &mut VecDeque::new())?;
                    if self.stopping {
                        return Ok(Some(Flow::Stopped));
                    }
                }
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
                self.note(&format!(
                    "Taken: a fix for the check `{command}`{NOTE_META}{fixed}"
                ));
                Ok(Some(Flow::Continue))
            }
            Err(error) => {
                let message = redact_text(&format!("{error:#}"));
                self.note_with(
                    ProgressKind::Failed,
                    &format!("no fix for the check `{command}`"),
                    None,
                    Some(&message),
                );
                Ok(None)
            }
        }
    }

    /// How the run ends when a wait is cut short.
    fn halted(&self) -> Flow {
        if self.stopping {
            Flow::Stopped
        } else {
            Flow::Paused
        }
    }

    /// Wait for the answer to `card`, handling everything else meanwhile.
    /// `None` when the plan is paused or stopped first.
    async fn wait_for(&mut self, card: u64) -> Result<Option<usize>> {
        loop {
            if let Some((answered, choice)) = self.answered.take()
                && answered == card
            {
                return Ok(Some(choice));
            }
            if self.pausing || self.stopping {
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
            Control::Stop => self.stopping = true,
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
                1 => {
                    let error = self
                        .progress
                        .tasks
                        .get(&task)
                        .and_then(|progress| progress.last_error.clone())
                        .unwrap_or_default();
                    self.want_replan(task, &error, true)?;
                }
                2 => self.drop_task(task)?,
                _ => self.stopping = true,
            },
            CardAction::Blocking => self.answered = Some((card, choice)),
        }
        Ok(())
    }

    fn drop_task(&mut self, number: u32) -> Result<()> {
        self.record(RunEvent::TaskDropped { task: number })?;
        self.dropped_lately.push(number);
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

    /// A note as board 19 reads it: a headline, what stands to its right,
    /// such as a model and effort or a commit, and the reasons under it.
    fn note_with(
        &self,
        kind: ProgressKind,
        headline: &str,
        meta: Option<&str>,
        reasons: Option<&str>,
    ) {
        let mut text = format!("{}: {}", kind.as_str(), one_line(headline));
        if let Some(meta) = meta.map(one_line).filter(|meta| !meta.is_empty()) {
            text.push_str(NOTE_META);
            text.push_str(&meta);
        }
        for line in reasons
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            text.push_str("\n  ");
            text.push_str(line);
        }
        self.note(&text);
    }
}

/// `text` on one line, its line breaks as spaces.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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
        note: progress.note.clone(),
    }
}
