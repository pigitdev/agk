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
use super::machines::{self, NotReady, PlanMachines, Wanted};
use super::questions::TaskQuestion;
use crate::machines::work::{MachineLost, RemoteCopy};
use agenkitty_run::{
    AgentHarness, AgentTurn, Attempt, Completed, GoalOutcome, Line, MachineFolder, Question,
    ThreadCost, TurnEvents, Workspace, Workspaces,
};

/// What worker threads are saved as.
pub const WORKER: &str = "plan-worker";

const RULES: &str = "\
You are a worker on a plan. You work in a git worktree of your own. Other \
workers do the plan's other tasks at the same time in theirs, and Snout merges \
and commits the work when your group is done.

- Do your task and only your task. Leave files it doesn't need alone.
- Don't commit or change git's state: Snout commits your work when you finish.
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

/// What a worker hears when its builds and tests run on another machine.
fn machine_rules(machine: &str) -> String {
    format!(
        "\n- Your task runs on {machine}: run builds, tests and anything heavy with \
         machine.run, which runs a command there. Your worktree is still here: read and edit \
         it with your other tools. Each machine.run sends your files as they stand and brings \
         back what the command changed. Files git ignores, such as .env, don't go along, and \
         what a build leaves in an ignored folder stays there for the next command. \
         $PLAN_CACHE there is a folder every task of the plan shares, for a build cache."
    )
}

/// The person sent the task back to its machine while it ran elsewhere.
#[derive(Debug)]
pub(super) struct SentBack;

impl std::fmt::Display for SentBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("It was sent back to its machine")
    }
}

impl std::error::Error for SentBack {}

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
    /// The person's machines, when Snout knows where they are listed.
    pub machines: Option<PlanMachines>,
    /// The machines the plan may use.
    pub allowed: Vec<String>,
    /// The plan's folder on each machine.
    pub plan_folder: String,
}

/// Why a worker runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Why {
    Fresh,
    /// Its last run failed with this.
    Retry(String),
    /// The machine it was on stopped answering.
    Lost(String),
    /// The person sent it back to its machine.
    SentBack,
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
    /// Where the script and the run so far want it.
    pub wanted: Wanted,
    /// Ends the turn so the task can go back to its machine.
    pub back: oneshot::Receiver<()>,
}

/// A task its worker finished.
pub(super) struct Finished {
    /// Its work's commit, or `None` when it changed nothing.
    pub commit: Option<String>,
    /// What its agent said it did or found.
    pub report: String,
}

/// Do `job` and keep its work, on the machine that can take it now.
pub(super) async fn work(crew: Arc<Crew>, mut job: Job) -> Result<Finished> {
    let mut back = std::mem::replace(&mut job.back, oneshot::channel().1);
    let seen = seen_by(&crew);
    let placing = async {
        machines::place(
            crew.machines.as_ref(),
            &crew.allowed,
            &crew.plan_folder,
            &job.wanted,
            &seen,
        )
        .await
        .map_err(|why| match job.wanted.wait {
            // Its machine was free a moment ago: it waits again.
            true => anyhow::Error::from(SentBack),
            false => Blocked(why).into(),
        })
    };
    let placed = tokio::select! {
        biased;
        Ok(()) = &mut back => return Err(SentBack.into()),
        placed = placing => placed?,
    };
    if job.wanted.on.is_some() {
        let _ = crew.control.send(Control::TaskPlaced {
            task: job.number,
            placed: placed.clone(),
        });
    }
    let place = crew.workspaces.open(&crew.line, job.attempt).await?;
    let copy = match (&placed.spec, &crew.machines) {
        (Some(spec), Some(machines)) => Some(machines.copy(
            spec,
            &crew.plan_folder,
            &format!("task-{}", job.number),
            &place.folder,
            &place.root,
            true,
        )?),
        _ => None,
    };
    let lost = async {
        match &copy {
            Some(copy) => copy.lost().await,
            None => std::future::pending::<MachineLost>().await,
        }
    };
    tokio::select! {
        biased;
        Ok(()) = &mut back => Err(SentBack.into()),
        lost = lost => Err(lost.into()),
        done = work_in(&crew, &job, place, copy.clone()) => done,
    }
}

/// Tells the run what each look at a machine found.
pub(super) fn seen_by(crew: &Crew) -> impl Fn(&str, Option<&NotReady>) + Send + Sync + use<> {
    let control = crew.control.clone();
    move |machine: &str, not_ready: Option<&NotReady>| {
        let _ = control.send(Control::MachineSeen {
            machine: machine.to_owned(),
            problem: not_ready.map(|not| not.status.clone()),
        });
    }
}

/// Wait until the machine that task `number` waits for can take it, or
/// until the person has it wait no longer.
pub(super) async fn wait_for(
    crew: Arc<Crew>,
    number: u32,
    wanted: Wanted,
    why: Why,
    back: oneshot::Receiver<()>,
) -> (u32, Why) {
    let seen = seen_by(&crew);
    let ready = async {
        match &crew.machines {
            Some(machines) => machines.wait_for(&wanted, &crew.plan_folder, &seen).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        Ok(()) = back => {}
        () = ready => {}
    }
    (number, why)
}

/// Do `job` in `place`, with its builds and tests on `copy`'s machine when
/// it has one.
async fn work_in(
    crew: &Crew,
    job: &Job,
    place: Workspace,
    copy: Option<RemoteCopy>,
) -> Result<Finished> {
    // What the answer has to say goes at the head of the prompt.
    let prompt = match crew
        .workspaces
        .turn_context(&crew.line, job.attempt)
        .await?
    {
        Some(context) => format!("{}\n\n{}", context.trim_end(), prompt(crew, job)),
        None => prompt(crew, job),
    };
    let turn = AgentTurn {
        machine: copy
            .clone()
            .map(|copy| Arc::new(copy) as Arc<dyn MachineFolder>),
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
        instructions: match &copy {
            Some(copy) => format!("{RULES}{}", machine_rules(copy.machine())),
            None => RULES.to_owned(),
        },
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
        (Why::Fresh, _)
        | (Why::Retry(_) | Why::Lost(_) | Why::SentBack | Why::Answered { .. }, None) => {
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
        (Why::Lost(machine), Some(_)) => format!(
            "{machine} stopped answering while you worked on task {}, so the task runs \
             elsewhere now. Your worktree still has the changes you made. Carry on with the \
             task and finish it: {}",
            job.number, job.title
        ),
        (Why::SentBack, Some(_)) => format!(
            "The person sent task {} back to its machine, so its builds and tests run there \
             from now on. Your worktree still has the changes you made. Carry on with the \
             task and finish it: {}",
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
