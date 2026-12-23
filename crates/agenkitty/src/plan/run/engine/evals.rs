//! A task's eval (RFC-129): once its agent finished, the commands its brief
//! names run on its commit, in a slot of their own, and the answer says
//! whether the task is finished, goes back to its agent, or waits on the
//! person.

use std::io::{Read as _, Seek as _, SeekFrom};

use agenkitty_core::plan::{EvalNow, EvalResult, EvalTry, RunEval};
use agenkitty_run::Receipt;
use agenkitty_run::evals::{EvalJob, EvalProgress, Evals, LocalEvals, LocalSettings, Outcome};

use super::super::log::Owed;
use super::*;

/// The task's commit, and what its eval made of it.
pub(super) struct Answer {
    commit: String,
    receipt: Result<Receipt>,
}

pub(super) type Checking = FuturesUnordered<BoxFuture<'static, (u32, Result<Answer>)>>;

/// Take a failed task as it is, though its eval didn't pass.
pub(super) const UNCHECKED: &str = "Take it unchecked";

/// Where a run keeps its evals, beside its worktrees.
pub(in crate::plan::run) fn evals_folder(worktrees: &Path) -> PathBuf {
    worktrees.join("evals")
}

/// The commit a task's folder stands on, with its tree.
async fn candidate(crew: &Crew, attempt: Attempt) -> Result<(String, String)> {
    let place = crew
        .workspaces
        .find(&crew.line, attempt)
        .await?
        .context("The task's worktree is gone")?;
    let names =
        agenkitty_run::git::git(&place.folder, &["rev-parse", "HEAD", "HEAD^{tree}"]).await?;
    let mut names = names.lines().map(str::to_owned);
    names
        .next()
        .zip(names.next())
        .context("Git named no commit for the task's work")
}

async fn evaluate(
    crew: Arc<Crew>,
    service: Arc<LocalEvals>,
    task: u32,
    attempt: Attempt,
    commands: Vec<String>,
) -> Result<Answer> {
    let (commit, tree) = candidate(&crew, attempt).await?;
    let receipt = answer(&crew, &service, task, &commit, tree, commands).await;
    Ok(Answer { commit, receipt })
}

async fn answer(
    crew: &Crew,
    service: &LocalEvals,
    task: u32,
    commit: &str,
    tree: String,
    commands: Vec<String>,
) -> Result<Receipt> {
    let id = service
        .submit(EvalJob {
            commit: commit.to_owned(),
            tree,
            commands,
            reading: Vec::new(),
            environment: None,
            needs_build: false,
        })
        .await?;
    let progress = service.progress(id);
    let tell = async {
        let Some(mut progress) = progress else {
            return std::future::pending().await;
        };
        loop {
            let log = match &*progress.borrow_and_update() {
                EvalProgress::Queued => None,
                EvalProgress::Running { log } => Some(log.display().to_string()),
            };
            let now = EvalNow {
                commit: commit.to_owned(),
                since_ms: crate::plan::now_ms(),
                log,
            };
            let _ = crew.control.send(Control::Evaluating { task, now });
            if progress.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    };
    tokio::select! {
        biased;
        () = tell => unreachable!("it tells until the answer comes"),
        receipt = service.receipt(id) => receipt?.context("The eval was stopped"),
    }
}

/// The end of an eval's output, for the agent it goes back to: its last
/// lines, as long as a turn can take them in. The log has all of it.
fn end_of(log: &Path) -> String {
    const BYTES: u64 = 16 * 1024;
    let read = || -> std::io::Result<String> {
        let mut file = File::open(log)?;
        let long = file.metadata()?.len();
        file.seek(SeekFrom::Start(long.saturating_sub(BYTES)))?;
        let mut bytes = Vec::new();
        file.take(BYTES).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        // The first line can start in its middle.
        Ok(match text.split_once('\n') {
            Some((_, rest)) if long > BYTES => rest.to_owned(),
            _ => text,
        })
    };
    read().unwrap_or_default().trim_end().to_owned()
}

/// How a failure reads on one line: an eval's has its output under it.
pub(super) fn headline(error: &str) -> &str {
    error.lines().next().unwrap_or_default()
}

/// What `task`'s eval has come to, for the Run view.
pub(super) fn shown(
    commands: Vec<String>,
    own: &super::super::log::TaskProgress,
) -> Option<RunEval> {
    (!commands.is_empty() || !own.evals.is_empty()).then(|| RunEval {
        commands,
        tries: own.evals.clone(),
        now: None,
        unchecked: own.unchecked,
    })
}

/// How a new plan weakens the evals of tasks that aren't finished: each
/// eval it changed or left out, with the old and the new commands.
pub(in crate::plan::run) fn weakened(old: &Plan, new: &Plan, progress: &Progress) -> Vec<String> {
    let tasks = |plan: &Plan| -> Vec<PlanTask> {
        plan.groups
            .iter()
            .flat_map(|group| group.tasks.clone())
            .collect()
    };
    let new = tasks(new);
    let quoted = |commands: &[String]| {
        commands
            .iter()
            .map(|command| format!("`{command}`"))
            .collect::<Vec<_>>()
            .join(", then ")
    };
    tasks(old)
        .into_iter()
        .filter(|task| {
            !progress
                .tasks
                .get(&task.number)
                .is_some_and(|own| own.finished.is_some() || own.dropped)
        })
        .filter_map(|task| {
            let was = task.evals();
            let now = new
                .iter()
                .find(|new| new.number == task.number)
                .map(PlanTask::evals)
                .unwrap_or_default();
            // More commands after the old ones only ask for more.
            if now.starts_with(&was) {
                return None;
            }
            Some(match now.is_empty() {
                true => format!("Task {}'s eval {} is gone.", task.number, quoted(&was)),
                false => format!(
                    "Task {}'s eval was {} and is {} now.",
                    task.number,
                    quoted(&was),
                    quoted(&now)
                ),
            })
        })
        .collect()
}

impl PlanRun {
    /// A task's agent finished: its eval comes next, when it has one.
    pub(super) fn worked(&mut self, number: u32, done: Finished) -> Result<()> {
        let Finished { commit, report } = done;
        let report = (!report.is_empty()).then(|| redact_text(&report));
        if self.commands(number).is_empty() {
            return self.finish(number, Owed { commit, report }, false);
        }
        self.record(RunEvent::EvalOwed {
            task: number,
            commit,
            report,
        })?;
        self.sync_task(number);
        self.owes_eval(number);
        Ok(())
    }

    fn commands(&self, number: u32) -> Vec<String> {
        self.eval_commands.get(&number).cloned().unwrap_or_default()
    }

    /// Have task `number`'s eval run once the plan may start one.
    pub(super) fn owes_eval(&mut self, number: u32) {
        self.to_check.push_back(number);
        self.set_task(number, |task| {
            task.state = TaskRunState::Checking;
            task.note = None;
        });
    }

    fn finish(&mut self, number: u32, work: Owed, unchecked: bool) -> Result<()> {
        self.record(RunEvent::TaskFinished {
            task: number,
            commit: work.commit,
            report: work.report,
            unchecked,
        })?;
        self.sync_task(number);
        self.set_task(number, |task| {
            task.state = TaskRunState::Finished;
            task.note = None;
        });
        Ok(())
    }

    /// Take task `number`'s work as it is, without a pass.
    pub(super) fn take_unchecked(&mut self, number: u32) -> Result<()> {
        let work = self
            .progress
            .tasks
            .get(&number)
            .and_then(|own| own.owed.clone().or_else(|| own.refused.clone()))
            .context("The task has no work to take")?;
        self.finish(number, work, true)
    }

    /// The run's eval service, opened by its first eval.
    async fn eval_service(&mut self, worktrees: &Path) -> Result<Arc<LocalEvals>> {
        if let Some(service) = &self.evals {
            return Ok(service.clone());
        }
        let workspace = &self.request.workspace;
        let config = crate::project::load_project_config(workspace)?.evals;
        let settings = LocalSettings {
            keep: config.keep,
            fast_slots: config.fast_slots,
            slow_slots: config.build_slots,
            fast_limit: config.fast_limit,
            slow_limit: config.limit,
            ..LocalSettings::default()
        };
        let checker = self.host.checker.clone();
        let folder = evals_folder(worktrees);
        let service = LocalEvals::with_checker(workspace, &folder, settings, checker).await?;
        let service = Arc::new(service);
        self.evals = Some(service.clone());
        Ok(service)
    }

    /// Run task `number`'s eval.
    pub(super) async fn check_task(
        &mut self,
        number: u32,
        at: &GroupContext<'_>,
        checking: &mut Checking,
    ) {
        let service = self.eval_service(&at.setup.worktrees).await;
        let crew = at.crew.clone();
        let attempt = self.attempt(number);
        let commands = self.commands(number);
        checking.push(Box::pin(async move {
            let answer = async { evaluate(crew, service?, number, attempt, commands).await };
            (number, answer.await)
        }));
    }

    /// Where the eval under way for task `number` is.
    pub(super) fn evaluating(&mut self, number: u32, now: EvalNow) {
        self.set_task(number, |task| {
            if task.state == TaskRunState::Checking
                && let Some(eval) = &mut task.eval
            {
                eval.now = Some(now);
            }
        });
    }

    /// What task `number`'s eval answered.
    pub(super) fn evaluated(
        &mut self,
        number: u32,
        answer: Result<Answer>,
        waiting: &mut VecDeque<(u32, Why)>,
    ) -> Result<()> {
        let (commit, receipt) = match answer {
            Ok(Answer { commit, receipt }) => (commit, receipt),
            Err(error) => (String::new(), Err(error)),
        };
        let mut tried = EvalTry {
            commit,
            result: EvalResult::CouldntRun,
            command: None,
            ending: None,
            logs: Vec::new(),
            took_ms: 0,
            at_ms: crate::plan::now_ms(),
        };
        let mut last_log = None;
        match receipt {
            Ok(receipt) => {
                tried.logs = receipt
                    .logs
                    .iter()
                    .map(|log| log.display().to_string())
                    .collect();
                tried.took_ms = millis(receipt.elapsed);
                match receipt.outcome {
                    Outcome::Passed => tried.result = EvalResult::Passed,
                    Outcome::Failed {
                        command,
                        ending,
                        log,
                    } => {
                        tried.result = EvalResult::Failed;
                        tried.command = Some(command);
                        tried.ending = Some(ending);
                        last_log = Some(log);
                    }
                    Outcome::TimedOut { command, after, .. } => {
                        tried.result = EvalResult::TimedOut;
                        tried.command = Some(command);
                        tried.ending = Some(format!("out of time after {} s", after.as_secs()));
                    }
                    Outcome::Cancelled | Outcome::Unanswered { .. } => {
                        tried.ending = Some("It was stopped before it ended".to_owned());
                    }
                }
            }
            Err(error) => tried.ending = Some(redact_text(&format!("{error:#}"))),
        }
        self.record(RunEvent::EvalEnded {
            task: number,
            tried: tried.clone(),
        })?;
        self.sync_task(number);
        let ending = tried.ending.unwrap_or_default();
        match tried.result {
            EvalResult::Passed | EvalResult::TimedOut => {
                let work = self
                    .progress
                    .tasks
                    .get(&number)
                    .and_then(|own| own.owed.clone())
                    .context("The task has no work its eval ran on")?;
                self.finish(number, work, tried.result == EvalResult::TimedOut)?;
            }
            EvalResult::Failed => {
                let command = tried.command.unwrap_or_default();
                let mut error = format!("Its eval failed: `{command}` ended with {ending}");
                let output = last_log.as_deref().map(end_of).unwrap_or_default();
                if output.is_empty() {
                    error.push_str("\nIt printed nothing.");
                } else {
                    error.push_str("\nThe end of its output:\n");
                    error.push_str(&output);
                }
                self.record(RunEvent::TaskFailed {
                    task: number,
                    error: redact_text(&error),
                    blocked: false,
                    unstarted: false,
                    model: None,
                    lost: None,
                    eval: true,
                })?;
                self.after_failure(number, waiting)?;
            }
            EvalResult::CouldntRun => {
                self.add_card(
                    Some(number),
                    Question {
                        title: format!("Task {number}'s eval couldn't run"),
                        detail: Some(ending.clone()),
                        choices: vec![RUN_AGAIN.to_owned(), UNCHECKED.to_owned(), STOP.to_owned()],
                    },
                    CardAction::EvalStuck(number),
                )?;
                self.set_task(number, |task| {
                    task.state = TaskRunState::Failed;
                    task.note = Some(format!("Its eval couldn't run: {ending}"));
                });
            }
        }
        self.publish();
        Ok(())
    }

    /// Stop the evals under way and let the folder go. A plan that is done
    /// keeps each eval's output, and gives back the room its slots took.
    pub(super) async fn close_evals(&mut self, done: bool) {
        if let Some(service) = self.evals.take().and_then(Arc::into_inner) {
            service.close().await;
        }
        if done
            && let Some(setup) = &self.progress.setup
            && let Err(error) = LocalEvals::remove_slots(&evals_folder(&setup.worktrees))
        {
            tracing::warn!(%error, "could not remove a plan's eval slots");
        }
    }
}

fn millis(span: std::time::Duration) -> u64 {
    u64::try_from(span.as_millis()).unwrap_or(u64::MAX)
}
