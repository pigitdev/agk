//! A run's log, in a file its host names: one JSON line for each thing that
//! happened, which a restart reads to carry on where the run was.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use super::records::{AgentChange, AgentId, NewAgent, NewTask, TaskChange, TaskId};

use super::{SteerId, Steerer};

/// One thing that happened in a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum RunEvent {
    /// The run's first start: what it works for.
    Started {
        /// The person's own checkout.
        workspace: PathBuf,
        /// The line it lands on.
        line: String,
        /// What names the run among the workspace's runs.
        key: String,
        /// The session its agents' work belongs to, when it has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// The line was adopted: where it stood, and where the run's folders are.
    Adopted {
        base: String,
        folder: PathBuf,
    },
    /// The run started again after it stopped.
    Resumed,
    Paused,
    Stopped,
    /// Its people put it on hold, which a restart keeps.
    Held(super::Held),
    /// They let it go on.
    WentOn {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        by: String,
    },
    Direct {
        agent: AgentId,
        change: super::direct::Change,
    },
    AgentAdded {
        agent: AgentId,
        #[serde(flatten)]
        new: NewAgent,
    },
    AgentChanged {
        agent: AgentId,
        #[serde(flatten)]
        change: AgentChange,
    },
    /// The agent ended: the tasks it held that weren't over went back to
    /// the queue without an agent.
    AgentEnded {
        agent: AgentId,
        /// Where the work of the task it was on is kept, when it had worked
        /// on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved: Option<String>,
    },
    TaskAdded {
        task: TaskId,
        #[serde(flatten)]
        new: NewTask,
    },
    TaskChanged {
        task: TaskId,
        #[serde(flatten)]
        change: TaskChange,
    },
    TaskDropped {
        task: TaskId,
    },
    /// The agent heard of the task's change within the turn that was under
    /// way, as the run went on after a hold.
    ChangeHeard {
        task: TaskId,
    },
    Assigned {
        task: TaskId,
        agent: AgentId,
    },
    /// An agent's turn on a task has its thread.
    TurnStarted {
        #[serde(default)]
        through: usize,
        task: TaskId,
        attempt: u32,
        agent: AgentId,
        thread: String,
    },
    TurnEnded {
        task: TaskId,
        /// How its goal stood.
        goal: Goal,
        /// How long the turn took. Older logs have none.
        #[serde(default, skip_serializing_if = "is_zero")]
        spent_ms: u64,
    },
    /// The workspaces answer handed the agent something to do before its
    /// work is kept.
    Back {
        task: TaskId,
        message: String,
    },
    /// The try's work is kept, in this commit, or it changed nothing.
    Completed {
        task: TaskId,
        commit: Option<String>,
    },
    WorkspaceConflict {
        task: TaskId,
        paths: Vec<PathBuf>,
    },
    ApprovalRequired {
        task: TaskId,
    },
    BatchStarted {
        tasks: Vec<TaskId>,
        number: u64,
    },
    /// These candidates can be checked without holding their agents' folders.
    BatchChecking {
        tasks: Vec<TaskId>,
    },
    BatchProposed {
        proposal: Box<super::Proposal>,
    },
    RoundStarted {
        round: Box<super::Round>,
    },
    RoundChecked {
        key: String,
        receipt: Box<crate::Receipt>,
    },
    RoundSettled {
        key: String,
        task: TaskId,
    },
    RoundFinished {
        key: String,
        result: super::RoundResult,
    },
    BatchApproved {
        commit: String,
    },
    BatchFinished {
        window: usize,
        results: Vec<RunEvent>,
    },
    EvalRecorded {
        task: TaskId,
        receipt: Box<crate::Receipt>,
    },
    EvalTimedOut {
        task: TaskId,
        command: String,
        log: PathBuf,
    },
    /// The task lands without its eval passing, for this reason, and owes
    /// its eval to the next round.
    EvalUnchecked {
        task: TaskId,
        why: super::Unchecked,
    },
    EvalPassed {
        task: TaskId,
        /// Its commands had passed on the try's base too, so they guard
        /// what was there rather than show the goal holds.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        guarded: bool,
    },
    /// What each of the eval's commands did on the commit the try started
    /// from, in order.
    BaseChecked {
        task: TaskId,
        /// Which try, counted from 1.
        attempt: u32,
        commands: Vec<String>,
        results: Vec<super::base::BaseResult>,
    },
    EvalFailed {
        task: TaskId,
        command: String,
        /// How it ended, such as "exit 1".
        ending: String,
        /// All of its output.
        log: PathBuf,
        /// What tells this failure from another. Older logs have none, and
        /// their failures count only toward the try's total.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mark: Option<super::stops::Mark>,
    },
    /// The task's try stopped for this reason.
    TryStopped {
        task: TaskId,
        why: super::stops::Stop,
    },
    /// The stopped try starts its agent afresh: a new conversation in the
    /// same folder, with the work kept and what was tried.
    Restarted {
        task: TaskId,
        why: super::stops::Stop,
    },
    Landed {
        #[serde(default)]
        files: Vec<PathBuf>,
        task: TaskId,
        commit: Option<String>,
    },
    /// The try's work conflicted with what landed meanwhile: it is kept under
    /// `saved`, and a new try starts from the line's tip.
    SetAside {
        task: TaskId,
        saved: String,
        files: Vec<String>,
    },
    TaskFailed {
        task: TaskId,
        reason: String,
    },
    /// The person asked for another go at a task that waited on them.
    Retried {
        task: TaskId,
    },
    Asked {
        card: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<TaskId>,
        kind: CardKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lean: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentId>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        choices: Vec<String>,
    },
    Answered {
        card: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<super::AnsweredBy>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        basis: Option<super::Basis>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adds: Option<String>,
    },
    AnswerRefused {
        card: u64,
        why: String,
    },
    Absorbed {
        steer: SteerId,
        how: super::Absorbed,
    },
    OwnSteps {
        task: TaskId,
        steps: Vec<(String, super::TodoState)>,
    },
    TodoAdded {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        announce: bool,
        task: TaskId,
        todo: super::TodoId,
        text: String,
        from: super::TodoFrom,
    },
    TodoMoved {
        task: TaskId,
        todo: super::TodoId,
        state: super::TodoState,
    },
    Steered {
        steer: SteerId,
        agent: AgentId,
        task: TaskId,
        by: Steerer,
        text: String,
    },
    SteerRead {
        steer: SteerId,
    },
    SteerRefused {
        steer: SteerId,
        why: String,
    },
    SteerCarried {
        steer: SteerId,
        task: TaskId,
    },
    SteerLate {
        steer: SteerId,
    },
    /// A record the run's workspaces answer wrote, which it reads back when
    /// the run starts again. The run never reads its body.
    Host {
        kind: String,
        body: serde_json::Value,
    },
}

/// How a turn's goal stood when it ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum Goal {
    Met,
    /// It can't hold without the person.
    Stuck {
        reason: String,
    },
    /// It couldn't be checked; the eval judges the work.
    Unchecked {
        reason: String,
    },
    /// The harness didn't check it.
    None,
}

/// What a card is for, which decides what its answer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CardKind {
    /// An exact candidate the person may land or return.
    Approval,
    /// A task that can't go on without the person: try again, or drop it.
    Stuck,
    /// A task that failed: try again, or drop it.
    Failed,
    /// A question an agent's turn asked, answered back into the turn. It
    /// goes when the run starts again, since the turn starts again.
    Turn,
}

/// The choices on a card about a task.
pub(crate) const TRY_AGAIN: usize = 0;
pub(crate) const DROP_IT: usize = 1;

pub(crate) fn task_choices() -> Vec<String> {
    vec!["Try again".to_owned(), "Drop it".to_owned()]
}

#[derive(Serialize, Deserialize)]
struct Line {
    at_ms: u64,
    #[serde(flatten)]
    event: RunEvent,
}

/// The log's file. Its clones write one line at a time between them.
#[derive(Clone)]
pub(crate) struct RunLog {
    path: PathBuf,
    writing: Arc<Mutex<bool>>,
}

impl RunLog {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            writing: Arc::new(Mutex::new(true)),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Append `event` and sync it, so a restart reads it.
    pub(crate) fn add(&self, event: &RunEvent) -> Result<()> {
        let mut writable = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        anyhow::ensure!(*writable, "Reopen the run log after a failed write");
        let mut line = serde_json::to_string(&LineRef {
            at_ms: now_ms(),
            event,
        })?;
        line.push('\n');
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Could not create {}", parent.display()))?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("Could not open {}", self.path.display()))?;
        *writable = false;
        file.write_all(line.as_bytes())
            .and_then(|()| file.sync_data())
            .with_context(|| format!("Could not write {}", self.path.display()))?;
        *writable = true;
        Ok(())
    }

    /// Every event so far. A last line cut short, as a crash can leave it, is
    /// left out; a line that doesn't read anywhere else is an error.
    pub(crate) fn read(&self) -> Result<Vec<RunEvent>> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Could not read {}", self.path.display()));
            }
        };
        let mut events = Vec::new();
        let mut offset = 0;
        for (index, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
            let cut = !line.ends_with(b"\n");
            if !line.iter().all(u8::is_ascii_whitespace) {
                match serde_json::from_slice::<Line>(line) {
                    Ok(line) => events.push(line.event),
                    Err(_) if cut => {
                        // A crash can cut a character, too. Remove just the
                        // incomplete bytes before appending anything else.
                        let file = std::fs::OpenOptions::new().write(true).open(&self.path)?;
                        file.set_len(offset)?;
                        file.sync_data()?;
                        break;
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("Line {} of {} doesn't read", index + 1, self.path.display())
                        });
                    }
                }
            }
            if cut {
                let mut file = std::fs::OpenOptions::new().append(true).open(&self.path)?;
                file.write_all(b"\n")?;
                file.sync_data()?;
            }
            offset += line.len() as u64;
        }
        Ok(events)
    }
}

#[derive(Serialize)]
struct LineRef<'a> {
    at_ms: u64,
    #[serde(flatten)]
    event: &'a RunEvent,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}
