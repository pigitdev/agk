//! One task: its worker's turn, in the task's own folder, and keeping its
//! work when the turn ends.

use std::sync::Arc;

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::PlanEffort;
use agk::server::{ToolCall, ToolDecision, ToolEnded};
use agk_core::ThinkingLevel;
use anyhow::{Result, bail};
use futures::future::BoxFuture;
use tokio::sync::{mpsc, oneshot};

use super::engine::Control;
use super::questions::TaskQuestion;
use agenkitty_run::{
    AgentHarness, AgentTurn, Attempt, Completed, GoalOutcome, Line, Question, ThreadCost,
    TurnEvents, Workspaces,
};

/// What worker threads are saved as.
pub const WORKER: &str = "plan-worker";

const RULES: &str = "\
You are a worker on a plan. You work in a git worktree of your own. Other \
workers do the plan's other tasks at the same time in theirs, and agk merges \
and commits the work when your group is done.

- Do your task and only your task. Leave files it doesn't need alone.
- Don't commit or change git's state: agk commits your work when you finish.
- When you're done, reply with a short summary of what you changed.
- If something outside your task stops you, such as a tool that doesn't \
work, a file or command the task needs that isn't there, or access you \
don't have, don't work around it: reply with a first line that starts with \
\"BLOCKED:\" and says what, so the person can fix it.
- If the task needs a decision that neither it nor the plan makes, don't \
guess: reply with a first line that starts with \"QUESTION:\" and asks it, \
then at least two choices as a numbered list, one to a line. When a choice \
deletes data, changes a public API or adds a dependency, start with \
\"CRITICAL QUESTION:\" instead. You carry on once it's answered.
- If you can't do the task for another reason, reply with a first line that \
starts with \"FAILED:\" and says why.";

/// A task its worker can't finish without the person: it goes to a card
/// with no retry.
#[derive(Debug)]
pub(super) struct Blocked(pub String);

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Blocked {}

/// What every task of a run shares.
pub(super) struct Crew {
    pub harness: Arc<dyn AgentHarness>,
    /// The session the plan belongs to. Its workers are part of it.
    pub session: String,
    pub profile: ToolProfile,
    /// Where tasks work and how their work lands.
    pub workspaces: Arc<dyn Workspaces>,
    /// The plan's line, which each task's folder stands on.
    pub line: Line,
    /// The person's own checkout.
    pub workspace: std::path::PathBuf,
    pub control: mpsc::UnboundedSender<Control>,
    pub plan_title: String,
    pub goal: String,
    pub decisions: Vec<String>,
}

/// Why a worker runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Why {
    Fresh,
    /// Its last run failed with this.
    Retry(String),
    /// The run stopped while it worked.
    CarryOn,
    /// Its question was answered.
    Answered {
        question: String,
        answer: String,
    },
}

/// One task, as its worker gets it.
pub(super) struct Job {
    pub number: u32,
    pub title: String,
    pub brief: Vec<String>,
    pub model: String,
    pub effort: PlanEffort,
    /// The try it is, which names its folder.
    pub attempt: Attempt,
    pub thread: Option<String>,
    pub why: Why,
    /// How to tell it's done, which its worker's turn works toward.
    pub goal: Option<String>,
    /// Why the coordinator changed the task after it kept failing.
    pub recovered: Option<String>,
    /// What the tasks before it reported, one line each, such as what a
    /// task that only read found.
    pub earlier: Vec<String>,
    /// What was decided since the run last read the plan.
    pub decided: Vec<String>,
    /// Its first attempt conflicted with the rest of its group, which is on
    /// the branch now: the branch that keeps that attempt, and the files.
    pub set_aside: Option<(Option<String>, Vec<String>)>,
}

/// A task its worker finished.
pub(super) struct Finished {
    /// Its work's commit, or `None` when it changed nothing.
    pub commit: Option<String>,
    /// What its agent said it did or found.
    pub report: String,
}

/// Do `job` and keep its work.
pub(super) async fn work(crew: Arc<Crew>, job: Job) -> Result<Finished> {
    let place = crew.workspaces.open(&crew.line, job.attempt).await?;
    // What the answer has to say goes at the head of the prompt.
    let prompt = match crew
        .workspaces
        .turn_context(&crew.line, job.attempt)
        .await?
    {
        Some(context) => format!("{}\n\n{}", context.trim_end(), prompt(&crew, &job)),
        None => prompt(&crew, &job),
    };
    let turn = AgentTurn {
        tools: Vec::new(),
        workspace: crew.workspace.clone(),
        root: place.root,
        session: Some(crew.session.clone()),
        thread: job.thread.clone(),
        role: WORKER.to_owned(),
        name: String::new(),
        model: job.model.clone(),
        effort: thinking(job.effort),
        profile: crew.profile,
        instructions: RULES.to_owned(),
        prompt,
        goal: job.goal.clone(),
    };
    let events = Arc::new(TaskEvents {
        task: job.number,
        control: crew.control.clone(),
        workspaces: crew.workspaces.clone(),
        line: crew.line.clone(),
        attempt: job.attempt,
    });
    let reply = crew.harness.run(turn, events).await?;
    reply_outcome(&reply)?;
    let message = format!("Task {}: {}", job.number, job.title);
    let commit = match crew
        .workspaces
        .complete(&crew.line, job.attempt, &message)
        .await?
    {
        Completed::Ready(commit) => commit,
        // Until the run gives the agent another turn for it, what stands in
        // the way fails the try, and its next try is told.
        Completed::Back(what) => bail!("{what}"),
    };
    // An agent that ends saying nothing and changing nothing didn't do
    // the task, unless its goal was checked and held.
    anyhow::ensure!(
        commit.is_some()
            || !reply.text.trim().is_empty()
            || matches!(reply.goal, Some(GoalOutcome::Met)),
        "Its agent ended with no reply and no changes"
    );
    Ok(Finished {
        commit,
        report: reply.text.trim().to_owned(),
    })
}

/// What an agent's reply says about how its turn went: an error when it
/// failed or is blocked.
fn reply_outcome(reply: &agenkitty_run::AgentReply) -> Result<()> {
    let text = reply.text.trim_start();
    match TaskQuestion::read(text) {
        Some(Ok(question)) => return Err(question.into()),
        Some(Err(error)) => return Err(Blocked(format!("{error:#}")).into()),
        None => {}
    }
    if let Some(reason) = text.strip_prefix("BLOCKED:") {
        return Err(Blocked(reason.trim().to_owned()).into());
    }
    if let Some(reason) = text.strip_prefix("FAILED:") {
        bail!("{}", reason.trim());
    }
    match &reply.goal {
        Some(GoalOutcome::Stuck(reason)) => Err(Blocked(reason.clone()).into()),
        Some(GoalOutcome::Unchecked(reason)) => {
            Err(Blocked(format!("Its goal couldn't be checked: {reason}")).into())
        }
        Some(GoalOutcome::Met) | None => Ok(()),
    }
}

fn prompt(crew: &Crew, job: &Job) -> String {
    match (&job.why, &job.thread) {
        // An attempt whose agent never started left no thread to go back
        // to, so the task starts afresh, told why.
        (Why::Fresh, _) | (Why::Retry(_) | Why::Answered { .. }, None) => {
            let mut prompt = format!("Plan: {}\n\nGoal:\n{}\n", crew.plan_title, crew.goal.trim());
            if !crew.decisions.is_empty() || !job.decided.is_empty() {
                prompt.push_str("\nDecided already:\n");
                for decision in crew.decisions.iter().chain(&job.decided) {
                    prompt.push_str("- ");
                    prompt.push_str(decision);
                    prompt.push('\n');
                }
            }
            if !job.earlier.is_empty() {
                prompt.push_str("\nWhat the tasks before yours reported:\n");
                for line in &job.earlier {
                    prompt.push_str("- ");
                    prompt.push_str(line);
                    prompt.push('\n');
                }
            }
            prompt.push_str(&format!("\nYour task, {}: {}\n", job.number, job.title));
            for line in &job.brief {
                prompt.push_str(line);
                prompt.push('\n');
            }
            if let Some(why) = &job.recovered {
                prompt.push_str(&format!(
                    "\nEarlier attempts at this task failed, so its brief changed: {why}\n\
                     Your worktree may hold their changes. Keep what helps and undo the rest.\n"
                ));
            }
            if let Some((saved, files)) = &job.set_aside {
                prompt.push_str(
                    "\nAn earlier attempt at this task conflicted with the rest of its group, \
                     whose work is in your worktree now. Do the task on top of that work",
                );
                if let Some(saved) = saved {
                    prompt.push_str(&format!(
                        "; the earlier attempt is on the branch {saved}, if it helps to read it"
                    ));
                }
                prompt.push('.');
                if !files.is_empty() {
                    prompt.push_str(&format!(" It conflicted on: {}.", files.join(", ")));
                }
                prompt.push('\n');
            }
            if let Why::Retry(error) = &job.why {
                prompt.push_str(&format!(
                    "\nAn earlier attempt at this task failed:\n{error}\n"
                ));
            }
            if let Why::Answered { question, answer } = &job.why {
                prompt.push_str(&format!(
                    "\nAn earlier attempt at this task asked: {question}\nThe answer: {answer}\n"
                ));
            }
            prompt
        }
        (Why::Answered { question, answer }, Some(_)) => format!(
            "You asked about task {}: {question}\nThe answer: {answer}\n\nCarry on with the \
             task and finish it: {}",
            job.number, job.title
        ),
        (Why::Retry(error), Some(_)) => format!(
            "Your last attempt at task {} failed:\n{error}\n\nYour worktree still has the \
             changes you made. Do the task again: {}",
            job.number, job.title
        ),
        (Why::CarryOn, _) => format!(
            "The plan stopped while you worked on task {}. Your worktree still has the \
             changes you made so far. Carry on with the task and finish it: {}",
            job.number, job.title
        ),
    }
}

pub(super) fn thinking(effort: PlanEffort) -> ThinkingLevel {
    match effort {
        PlanEffort::Off => ThinkingLevel::Off,
        PlanEffort::Minimal => ThinkingLevel::Minimal,
        PlanEffort::Low => ThinkingLevel::Low,
        PlanEffort::Medium => ThinkingLevel::Medium,
        PlanEffort::High => ThinkingLevel::High,
        PlanEffort::ExtraHigh => ThinkingLevel::ExtraHigh,
        PlanEffort::Max => ThinkingLevel::Max,
    }
}

/// Sends a worker's questions and tool calls to the run.
struct TaskEvents {
    task: u32,
    control: mpsc::UnboundedSender<Control>,
    workspaces: Arc<dyn Workspaces>,
    line: Line,
    attempt: Attempt,
}

impl TurnEvents for TaskEvents {
    fn started(&self, thread: &str) {
        let thread = thread.to_owned();
        let _ = self.control.send(Control::Started {
            task: self.task,
            thread,
        });
    }

    fn spent(&self, thread: &str, cost: ThreadCost) {
        let _ = self.control.send(Control::Spent {
            thread: thread.to_owned(),
            cost,
        });
    }

    fn ask(&self, question: Question) -> BoxFuture<'static, Option<usize>> {
        let (reply, answer) = oneshot::channel();
        let sent = self
            .control
            .send(Control::Ask {
                task: Some(self.task),
                question,
                reply,
            })
            .is_ok();
        Box::pin(async move {
            if !sent {
                return None;
            }
            answer.await.ok()
        })
    }

    fn before_tool<'a>(&'a self, call: &'a ToolCall) -> BoxFuture<'a, ToolDecision> {
        self.workspaces.before_tool(&self.line, self.attempt, call)
    }

    fn tools_ended<'a>(&'a self, ended: &'a [ToolEnded]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Err(error) = self
                .workspaces
                .tools_ended(&self.line, self.attempt, ended)
                .await
            {
                tracing::warn!(%error, "the workspaces answer couldn't take a tool batch");
            }
        })
    }
}
