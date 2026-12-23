//! A running plan's state as clients see it. Snout sends the whole of it on
//! every change, so a client never has to piece a run together.

use serde::{Deserialize, Serialize};

/// Where a run as a whole stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Work is under way, or waiting on a card.
    Running,
    /// Asked to pause: running agents finish, nothing new starts.
    Pausing,
    Paused,
    Done,
    Stopped,
    /// The run couldn't go on, such as a script that no longer validates.
    Failed,
}

impl TaskRunState {
    /// Whether an agent is on it: working, or waiting on a card.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Working | Self::NeedsYou | Self::Failed)
    }
}

/// When a task came to a state, for its agent's timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskMark {
    pub at_ms: u64,
    pub state: TaskRunState,
}

impl RunState {
    /// Whether nothing more will happen without the person.
    pub fn is_over(self) -> bool {
        matches!(self, Self::Done | Self::Stopped | Self::Failed)
    }
}

/// Where one task stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRunState {
    /// Its group hasn't started, or no agent is free for it yet.
    Waiting,
    Working,
    /// Its agent finished, and its eval runs or waits for a slot.
    Checking,
    /// Its agent waits on a card.
    NeedsYou,
    /// It failed and waits on a card.
    Failed,
    /// Its agent finished; its group isn't taken yet.
    Finished,
    /// Its group was taken with its work in it.
    Taken,
    Dropped,
}

/// Where one check stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunState {
    Waiting,
    Running,
    /// It failed, and an agent works on a fix before it runs again.
    Fixing,
    Passed,
    Failed,
    Skipped,
}

/// One task of the run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunTask {
    pub number: u32,
    pub group: String,
    pub title: String,
    pub model: String,
    pub effort: String,
    pub state: TaskRunState,
    /// Tries so far: a retry after a failure makes it 2, carrying on after
    /// Snout stopped doesn't.
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    /// The agent's thread, for its transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// The last thing worth saying about it, such as why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Each change of state, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeline: Vec<TaskMark>,
    /// The machine its builds and tests run on, when not this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Why it isn't on the machine its script names, when it isn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<Moved>,
    /// The machine it waits for, when the person has it wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits_for: Option<String>,
    /// Its eval, when its brief has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eval: Option<RunEval>,
}

/// The commands that judge a task's own commit, and how they went.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEval {
    pub commands: Vec<String>,
    /// Each time they ran, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tries: Vec<EvalTry>,
    /// The try under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<EvalNow>,
    /// The task was taken without a pass.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchecked: bool,
}

/// One time a task's eval ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalTry {
    /// The commit it ran on.
    pub commit: String,
    pub result: EvalResult,
    /// The command that ended it, unless they all passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// How that command ended, such as `exit 101`, or why it couldn't run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending: Option<String>,
    /// Each command's whole output, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
    #[serde(default)]
    pub took_ms: u64,
    #[serde(default)]
    pub at_ms: u64,
}

/// How one try of an eval ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalResult {
    Passed,
    Failed,
    TimedOut,
    CouldntRun,
}

/// Where the try under way is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalNow {
    pub commit: String,
    /// When it began to wait, or to run.
    pub since_ms: u64,
    /// The output of the command under way; none while it waits for a slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

/// One of the person's machines, as the run last found it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunMachine {
    pub name: String,
    /// Why it couldn't take work, in a word or two, such as `offline`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Work that runs elsewhere than its script says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    /// The machine the script names.
    pub from: String,
    pub why: String,
}

/// One step of the script, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunStep {
    Group {
        name: String,
        /// The commit that took it, once taken.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    Check {
        command: String,
        state: CheckRunState,
        /// Where its whole output is kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        log: Option<String>,
        /// The thread of the agent that fixed it, for its transcript.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fixer: Option<String>,
        /// The machine it runs on, when not this computer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        /// Why it isn't on the machine its script names, when it isn't.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moved: Option<Moved>,
    },
}

/// Something the run waits on the person for, answered with a choice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCard {
    pub id: u64,
    /// The task it is about, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<u32>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Answered with 1 for the first, and so on.
    pub choices: Vec<String>,
}

/// A task the person asked for while the plan runs, until it is settled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddingTask {
    /// What the person asked for.
    pub words: String,
    /// The coordinator's draft, once there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<TaskDraft>,
    /// The card that settles it, once the coordinator has answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
}

/// One task as the coordinator drafted it, before it is in the plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDraft {
    pub number: u32,
    pub title: String,
    pub brief: Vec<String>,
    /// One sentence that starts "Done when".
    pub done_when: String,
    /// The commands that judge its commit; none for a task that only reads.
    #[serde(default)]
    pub evals: Vec<String>,
    pub model: String,
    pub effort: String,
    /// The group it joins, or empty for one of its own.
    #[serde(default)]
    pub group: String,
    /// When it runs, in words.
    #[serde(default)]
    pub runs: String,
    /// Why it needs a task of its own.
    pub why: String,
}

/// What a run has cost so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCost {
    /// In millionths of a US dollar.
    pub micros: u64,
    /// Some of what it used has no known price, so it cost more than this.
    #[serde(default)]
    pub unpriced: bool,
}

/// Millionths of a US dollar as people write them, in as many decimals as a
/// small amount needs.
pub fn dollars(micros: u64) -> String {
    let amount = micros as f64 / 1_000_000.0;
    if micros > 0 && micros < 10_000 {
        format!("${amount:.4}")
    } else {
        format!("${amount:.2}")
    }
}

/// A plan run, whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRunStatus {
    pub slug: String,
    pub title: String,
    /// The workspace the plan belongs to.
    pub workspace: String,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The step under way, an index into `steps`.
    pub step: usize,
    pub steps: Vec<RunStep>,
    pub tasks: Vec<RunTask>,
    pub cards: Vec<RunCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Why the run waits on the person, such as a new plan to read before
    /// it carries on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default)]
    pub cost: RunCost,
    /// What the plan may spend, in millionths of a US dollar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_micros: Option<u64>,
    /// The machines the run has looked at.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machines: Vec<RunMachine>,
    /// The task being added, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adding: Option<AddingTask>,
}

impl PlanRunStatus {
    /// How far the run is and what it cost: `2 of 9 · $3.10 of $5.00`. A cost
    /// that leaves something out ends in `+`, and one Snout can't tell at all
    /// isn't shown.
    pub fn tally(&self) -> String {
        let counted = self
            .tasks
            .iter()
            .filter(|task| task.state != TaskRunState::Dropped);
        let taken = counted
            .clone()
            .filter(|task| task.state == TaskRunState::Taken)
            .count();
        let mut tally = format!("{taken} of {}", counted.count());
        if self.cost.micros > 0 {
            tally.push_str(" · ");
            tally.push_str(&dollars(self.cost.micros));
            if self.cost.unpriced {
                tally.push('+');
            }
            if let Some(budget) = self.budget_micros {
                tally.push_str(" of ");
                tally.push_str(&dollars(budget));
            }
        }
        tally
    }

    /// The task `w` is about while the plan runs: the last that moved off
    /// its machine, or waits for it, and isn't over.
    pub fn moved_task(&self) -> Option<&RunTask> {
        if self.state != RunState::Running {
            return None;
        }
        self.tasks.iter().rev().find(|task| {
            (task.moved.is_some() || task.waits_for.is_some())
                && !matches!(
                    task.state,
                    TaskRunState::Checking
                        | TaskRunState::Finished
                        | TaskRunState::Taken
                        | TaskRunState::Dropped
                )
        })
    }

    /// How many agents are at work.
    pub fn working(&self) -> usize {
        self.tasks
            .iter()
            .filter(|task| task.state == TaskRunState::Working)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_amounts_keep_their_digits() {
        assert_eq!(dollars(0), "$0.00");
        assert_eq!(dollars(1_200), "$0.0012");
        assert_eq!(dollars(3_100_000), "$3.10");
    }
}
