//! The run's event log, `.agenkitty/plans/<slug>.log.jsonl`: one line per
//! thing that happened, which a restart reads to carry on where the run was.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::{PlanEffort, TaskMark, TaskRunState};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

/// One thing that happened in a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum RunEvent {
    Started {
        /// The session that started the plan. Its workers belong to it.
        session: String,
        /// The tool profile of that session, which workers work under.
        profile: ToolProfile,
        branch: String,
        base: String,
        /// Where the run's worktrees are.
        worktrees: PathBuf,
    },
    Resumed,
    Paused,
    Stopped,
    Done,
    /// The run couldn't go on.
    Failed {
        error: String,
    },
    TaskStarted {
        task: u32,
        thread: String,
    },
    TaskFinished {
        task: u32,
        commit: Option<String>,
    },
    TaskFailed {
        task: u32,
        error: String,
        /// Its worker said something outside the task stops it, or its goal
        /// can't hold without the person: it waits on a card, with no retry.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        blocked: bool,
        /// Its agent never started, so the same turn again can't help.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unstarted: bool,
    },
    /// The plan's coordinator looked at a task that kept failing, and it
    /// runs again from a fresh thread with this brief, model and effort.
    Recovered {
        task: u32,
        brief: Vec<String>,
        model: String,
        effort: PlanEffort,
        why: String,
    },
    /// The coordinator rewrote the plan's tasks and script after a task
    /// failed. Tasks not yet done start again from nothing.
    Replanned {
        task: u32,
        /// The failure that led to it.
        after: String,
        why: String,
        /// The person reads the new plan before the run carries on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        waits: bool,
    },
    /// A failed check's output went to an agent to fix.
    CheckFixed {
        step: usize,
        command: String,
        /// The fix's commit on the plan's branch, when it changed anything.
        commit: Option<String>,
        /// The fixer's thread, for its transcript.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
    TaskDropped {
        task: u32,
    },
    GroupTaken {
        group: String,
        commit: Option<String>,
        /// The tasks whose work it took.
        #[serde(default)]
        tasks: Vec<u32>,
    },
    CheckPassed {
        step: usize,
        command: String,
    },
    CheckFailed {
        step: usize,
        command: String,
        log: PathBuf,
    },
    CheckSkipped {
        step: usize,
        command: String,
    },
    Asked {
        card: u64,
        title: String,
    },
    Answered {
        card: u64,
        choice: String,
    },
}

#[derive(Serialize, Deserialize)]
struct Line {
    at_ms: u64,
    #[serde(flatten)]
    event: RunEvent,
}

pub(super) struct RunLog {
    path: PathBuf,
}

impl RunLog {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub(super) fn add(&self, event: RunEvent) -> Result<()> {
        let mut line = serde_json::to_string(&Line {
            at_ms: crate::plan::now_ms(),
            event,
        })?;
        line.push('\n');
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("Could not open {}", self.path.display()))?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.sync_data())
            .with_context(|| format!("Could not write {}", self.path.display()))
    }

    /// Every event so far. A last line cut short, as a crash can leave it, is
    /// left out; a line that doesn't read anywhere else is an error.
    pub(super) fn read(&self) -> Result<Vec<(u64, RunEvent)>> {
        read_events(&self.path)
    }
}

fn read_events(path: &Path) -> Result<Vec<(u64, RunEvent)>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("Could not read {}", path.display()));
        }
    };
    let complete = text.ends_with('\n');
    let lines: Vec<&str> = text.lines().collect();
    let mut events = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Line>(line) {
            Ok(line) => events.push((line.at_ms, line.event)),
            Err(_) if index + 1 == lines.len() && !complete => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Line {} of {} doesn't read", index + 1, path.display())
                });
            }
        }
    }
    Ok(events)
}

/// How the run's first start set it up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Setup {
    pub session: String,
    pub profile: ToolProfile,
    pub branch: String,
    pub base: String,
    pub worktrees: PathBuf,
}

impl TaskProgress {
    /// How many tries its agent has had: a retry after a failure is a new
    /// try, but carrying on after agk stopped is not.
    pub(super) fn tries(&self) -> u32 {
        self.runs.min(self.failures + 1)
    }
}

/// How the coordinator changed a task that kept failing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TaskRecovery {
    pub brief: Vec<String>,
    pub model: String,
    pub effort: PlanEffort,
    pub why: String,
}

/// Where a task got to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TaskProgress {
    pub thread: Option<String>,
    /// How many times its agent started.
    pub runs: u32,
    pub failures: u32,
    /// Its last news was a failure, so it waits on a retry or a card.
    pub failed: bool,
    /// That failure was a block, which waits on a card.
    pub blocked: bool,
    /// That failure came before its agent started.
    pub unstarted: bool,
    pub last_error: Option<String>,
    /// Every failure since the plan last changed, oldest first.
    pub errors: Vec<String>,
    /// The coordinator's change to it, once it kept failing.
    pub recovery: Option<TaskRecovery>,
    /// Its work's commit, once its agent finished: `Some(None)` when it
    /// changed nothing.
    pub finished: Option<Option<String>>,
    pub dropped: bool,
    pub started_at_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
    /// Each change of state the log shows, for its agent's timeline.
    pub marks: Vec<TaskMark>,
}

impl TaskProgress {
    fn mark(&mut self, at_ms: u64, state: TaskRunState) {
        if self.marks.last().map(|mark| mark.state) != Some(state) {
            self.marks.push(TaskMark { at_ms, state });
        }
    }
}

/// How a run ended last time, if it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    Paused,
    Stopped,
    Done,
    Failed,
}

/// What the log says the run has done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Progress {
    pub setup: Option<Setup>,
    pub tasks: HashMap<u32, TaskProgress>,
    /// Groups taken, with their commit.
    pub taken: HashMap<String, Option<String>>,
    /// The tasks each taken group took.
    pub taken_tasks: HashMap<String, Vec<u32>>,
    /// Checks passed or skipped, by step and command.
    pub checks_done: Vec<(usize, String)>,
    /// Checks whose last run failed.
    pub checks_failed: Vec<(usize, String)>,
    pub ended: Option<Ended>,
    pub error: Option<String>,
    pub last_card: u64,
    /// The thread of the agent that fixed each check, by step.
    pub fixers: HashMap<usize, String>,
    /// The failure behind each replan, oldest first.
    pub replans: Vec<String>,
    /// Why the run waits on the person before it carries on.
    pub note: Option<String>,
}

impl Progress {
    pub(super) fn read(log: &RunLog) -> Result<Self> {
        Ok(Self::from_events(log.read()?))
    }

    pub(super) fn from_events(events: Vec<(u64, RunEvent)>) -> Self {
        let mut progress = Self::default();
        for (at_ms, event) in events {
            progress.apply(at_ms, event);
        }
        progress
    }

    /// Agents at work stop with the run.
    fn idle_all(&mut self, at_ms: u64) {
        for task in self.tasks.values_mut() {
            if task.marks.last().is_some_and(|mark| mark.state.is_active()) {
                task.mark(at_ms, TaskRunState::Waiting);
            }
        }
    }

    pub(super) fn apply(&mut self, at_ms: u64, event: RunEvent) {
        if matches!(
            event,
            RunEvent::Paused | RunEvent::Stopped | RunEvent::Done | RunEvent::Failed { .. }
        ) {
            self.idle_all(at_ms);
        }
        match event {
            RunEvent::Started {
                session,
                profile,
                branch,
                base,
                worktrees,
            } => {
                self.setup = Some(Setup {
                    session,
                    profile,
                    branch,
                    base,
                    worktrees,
                });
                self.ended = None;
            }
            RunEvent::Resumed => {
                self.ended = None;
                self.error = None;
                self.note = None;
            }
            RunEvent::Paused => self.ended = Some(Ended::Paused),
            RunEvent::Stopped => self.ended = Some(Ended::Stopped),
            RunEvent::Done => self.ended = Some(Ended::Done),
            RunEvent::Failed { error } => {
                self.ended = Some(Ended::Failed);
                self.error = Some(error);
            }
            RunEvent::TaskStarted { task, thread } => {
                let task = self.tasks.entry(task).or_default();
                task.thread = Some(thread);
                task.runs += 1;
                task.failed = false;
                task.blocked = false;
                task.unstarted = false;
                task.started_at_ms.get_or_insert(at_ms);
                task.mark(at_ms, TaskRunState::Working);
            }
            RunEvent::TaskFinished { task, commit } => {
                let task = self.tasks.entry(task).or_default();
                task.finished = Some(commit);
                task.failed = false;
                task.finished_at_ms = Some(at_ms);
                task.mark(at_ms, TaskRunState::Finished);
            }
            RunEvent::TaskFailed {
                task,
                error,
                blocked,
                unstarted,
            } => {
                let task = self.tasks.entry(task).or_default();
                task.failures += 1;
                task.failed = true;
                task.blocked = blocked;
                task.unstarted = unstarted;
                task.errors.push(error.clone());
                task.last_error = Some(error);
                task.mark(at_ms, TaskRunState::Failed);
            }
            RunEvent::Recovered {
                task,
                brief,
                model,
                effort,
                why,
            } => {
                let task = self.tasks.entry(task).or_default();
                task.recovery = Some(TaskRecovery {
                    brief,
                    model,
                    effort,
                    why,
                });
                task.failed = false;
                task.blocked = false;
                task.unstarted = false;
                task.thread = None;
                task.mark(at_ms, TaskRunState::Waiting);
            }
            RunEvent::Replanned {
                task,
                after,
                why,
                waits,
            } => {
                for progress in self.tasks.values_mut() {
                    if progress.finished.is_none() && !progress.dropped {
                        let marks = std::mem::take(&mut progress.marks);
                        *progress = TaskProgress {
                            marks,
                            ..TaskProgress::default()
                        };
                        progress.mark(at_ms, TaskRunState::Waiting);
                    }
                }
                self.replans.push(after);
                if waits {
                    self.note = Some(format!(
                        "Replanned after task {task} failed: {why} Read the plan, then carry on."
                    ));
                }
            }
            RunEvent::CheckFixed { step, thread, .. } => {
                if let Some(thread) = thread {
                    self.fixers.insert(step, thread);
                }
            }
            RunEvent::TaskDropped { task } => {
                let task = self.tasks.entry(task).or_default();
                task.dropped = true;
                task.failed = false;
                task.finished_at_ms = Some(at_ms);
                task.mark(at_ms, TaskRunState::Dropped);
            }
            RunEvent::GroupTaken {
                group,
                commit,
                tasks,
            } => {
                for number in &tasks {
                    if let Some(task) = self.tasks.get_mut(number) {
                        task.mark(at_ms, TaskRunState::Taken);
                    }
                }
                self.taken_tasks.insert(group.clone(), tasks);
                self.taken.insert(group, commit);
            }
            RunEvent::CheckPassed { step, command } | RunEvent::CheckSkipped { step, command } => {
                self.checks_failed
                    .retain(|done| *done != (step, command.clone()));
                self.checks_done.push((step, command));
            }
            RunEvent::CheckFailed { step, command, .. } => {
                self.checks_failed.push((step, command));
            }
            RunEvent::Asked { card, .. } => self.last_card = self.last_card.max(card),
            RunEvent::Answered { .. } => {}
        }
    }

    pub(super) fn check_done(&self, step: usize, command: &str) -> bool {
        self.checks_done
            .iter()
            .any(|(done, run)| *done == step && run == command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_reads_back_into_where_the_run_got_to() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let log = RunLog::new(dir.path().join("plan.log.jsonl"));
        for event in [
            RunEvent::Started {
                session: "session-1".to_owned(),
                profile: ToolProfile::Auto,
                branch: "plan/three".to_owned(),
                base: "abc".to_owned(),
                worktrees: dir.path().join("worktrees"),
            },
            RunEvent::TaskStarted {
                task: 1,
                thread: "thread-1".to_owned(),
            },
            RunEvent::TaskFailed {
                task: 1,
                error: "it broke".to_owned(),
                blocked: false,
                unstarted: false,
            },
            RunEvent::TaskStarted {
                task: 1,
                thread: "thread-1".to_owned(),
            },
            RunEvent::TaskFinished {
                task: 1,
                commit: Some("def".to_owned()),
            },
            RunEvent::TaskDropped { task: 2 },
            RunEvent::GroupTaken {
                group: "A".to_owned(),
                commit: Some("123".to_owned()),
                tasks: vec![1],
            },
            RunEvent::CheckFailed {
                step: 1,
                command: "cargo test".to_owned(),
                log: dir.path().join("check.log"),
            },
            RunEvent::CheckPassed {
                step: 1,
                command: "cargo test".to_owned(),
            },
            RunEvent::Asked {
                card: 4,
                title: "Task 3 failed twice".to_owned(),
            },
            RunEvent::Paused,
        ] {
            log.add(event).expect("the event is written");
        }
        let progress = Progress::read(&log).expect("the log reads");
        assert_eq!(
            progress.setup.as_ref().map(|setup| setup.branch.as_str()),
            Some("plan/three")
        );
        let one = &progress.tasks[&1];
        assert_eq!((one.failures, one.failed), (1, false));
        assert_eq!(one.tries(), 2, "the retry after its failure");
        // Carried on after agk stopped: still its first try.
        let carried = TaskProgress {
            runs: 2,
            ..TaskProgress::default()
        };
        assert_eq!(carried.tries(), 1);
        assert_eq!(one.finished, Some(Some("def".to_owned())));
        assert!(progress.tasks[&2].dropped);
        assert_eq!(progress.taken["A"], Some("123".to_owned()));
        assert!(progress.check_done(1, "cargo test"));
        assert!(!progress.check_done(1, "cargo test --workspace"));
        assert!(progress.checks_failed.is_empty());
        assert_eq!(progress.last_card, 4);
        assert_eq!(progress.ended, Some(Ended::Paused));
    }

    #[test]
    fn a_changed_task_and_a_new_plan_start_their_tasks_again() {
        let failed = |task: u32, error: &str| RunEvent::TaskFailed {
            task,
            error: error.to_owned(),
            blocked: false,
            unstarted: task == 2,
        };
        let mut progress = Progress::from_events(vec![
            (1, failed(1, "locked")),
            (2, failed(1, "still locked")),
            (3, failed(2, "no such model")),
            (
                4,
                RunEvent::TaskFinished {
                    task: 3,
                    commit: None,
                },
            ),
        ]);
        let two = &progress.tasks[&2];
        assert!(two.unstarted && two.failed);
        assert_eq!(progress.tasks[&1].errors, ["locked", "still locked"]);

        progress.apply(
            5,
            RunEvent::Recovered {
                task: 1,
                brief: vec!["Done when it's copied.".to_owned()],
                model: "local/other".to_owned(),
                effort: PlanEffort::High,
                why: "It was locked.".to_owned(),
            },
        );
        let one = &progress.tasks[&1];
        assert!(!one.failed);
        assert_eq!(
            one.recovery
                .as_ref()
                .map(|recovery| recovery.model.as_str()),
            Some("local/other")
        );
        assert_eq!(one.failures, 2, "its failures still count");

        progress.apply(
            6,
            RunEvent::Replanned {
                task: 1,
                after: "still locked".to_owned(),
                why: "Task 1 copies instead.".to_owned(),
                waits: true,
            },
        );
        let one = &progress.tasks[&1];
        assert!(one.recovery.is_none() && one.errors.is_empty() && one.failures == 0);
        assert!(
            !progress.tasks[&2].unstarted,
            "every unfinished task starts again"
        );
        assert!(progress.tasks[&3].finished.is_some(), "finished work stays");
        assert_eq!(progress.replans, ["still locked"]);
        assert_eq!(
            progress.note.as_deref(),
            Some(
                "Replanned after task 1 failed: Task 1 copies instead. Read the plan, then carry on."
            )
        );
        progress.apply(7, RunEvent::Resumed);
        assert_eq!(progress.note, None);
    }

    #[test]
    fn a_line_cut_short_is_left_out_but_a_broken_one_is_an_error() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let path = dir.path().join("plan.log.jsonl");
        let log = RunLog::new(path.clone());
        log.add(RunEvent::Resumed).expect("the event is written");
        let mut text = std::fs::read_to_string(&path).expect("the log reads");
        text.push_str("{\"at_ms\":1,\"event\":\"pau");
        std::fs::write(&path, &text).expect("the log is written");
        assert_eq!(log.read().expect("the log reads").len(), 1);

        std::fs::write(&path, format!("not json\n{text}\n")).expect("the log is written");
        let error = log.read().expect_err("a broken line is an error");
        assert!(format!("{error:#}").contains("Line 1"), "{error:#}");
    }
}
