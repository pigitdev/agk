//! What a plan's coordinator does when a task keeps failing. First it reads
//! the failures and the task's work, and runs the task again with a new
//! brief, model or effort within the plan's limits. When that fails too, it
//! rewrites the tasks the plan has left. Both are read-only turns of the
//! coordinator's model on the run's harness, so any harness can do them;
//! what they answer is checked here before anything changes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use agenkitty_core::plan::{Plan, PlanEffort, TaskStatus, parse, print};
use agenkitty_core::{ToolProfile, body_looks_like_secret};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures::future::BoxFuture;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::plan::COORDINATOR;
use crate::plan::extract_plan_and_script;

use super::engine::Control;
use super::log::Progress;
use super::script::{Step, glob_matches, plan_steps};
use super::task::thinking;
use agenkitty_run::{AgentHarness, AgentReply, AgentTurn, Question, ThreadCost, TurnEvents};

const RULES: &str = "\
You are the coordinator of a plan that is running. Workers do its tasks, \
and you step in when one keeps failing. You can read files but not change \
them, and you don't run commands. Read what you need to understand why the \
task failed before you answer.";

/// What the coordinator decided for a task that kept failing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Recovery {
    /// Run it again from a fresh thread with this brief, model and effort.
    Retry {
        brief: Vec<String>,
        model: String,
        effort: PlanEffort,
        why: String,
    },
    /// The plan's tasks need to change.
    Replan(String),
    /// Only the person can fix it.
    Ask(String),
}

/// The plan's coordinator, as a run calls on it.
pub(super) struct Coordinator {
    pub harness: Arc<dyn AgentHarness>,
    /// The person's own checkout.
    pub workspace: PathBuf,
    /// The session the plan belongs to. The coordinator's threads are part
    /// of it.
    pub session: String,
    pub model: String,
    pub effort: PlanEffort,
    /// Where it says what its turns cost.
    pub control: mpsc::UnboundedSender<Control>,
}

impl Coordinator {
    async fn turn(
        &self,
        root: &Path,
        thread: Option<String>,
        prompt: String,
        rules: &str,
    ) -> Result<AgentReply> {
        let turn = AgentTurn {
            machine: None,
            tools: Vec::new(),
            workspace: self.workspace.clone(),
            root: root.to_path_buf(),
            session: Some(self.session.clone()),
            thread,
            role: COORDINATOR.to_owned(),
            name: String::new(),
            model: self.model.clone(),
            effort: thinking(self.effort),
            profile: ToolProfile::ReadOnly,
            instructions: rules.to_owned(),
            prompt,
            goal: None,
        };
        let events = Arc::new(Quiet(self.control.clone()));
        self.harness.run(turn, events).await
    }
}

/// One question to the coordinator, asked again on the same thread until
/// an answer reads, for as long as each answer fails in a new way: the same
/// failure twice means it isn't getting closer.
pub(super) struct Asking<'a> {
    coordinator: &'a Coordinator,
    root: &'a Path,
    /// What the coordinator is told it is, and may do.
    rules: &'static str,
    /// What to send next: the question, then what was wrong with the answer.
    prompt: Option<String>,
    /// How an answer is to look, for asking again.
    format: &'static str,
    thread: Option<String>,
    seen: Vec<String>,
}

impl<'a> Asking<'a> {
    pub(super) fn new(
        coordinator: &'a Coordinator,
        root: &'a Path,
        prompt: String,
        format: &'static str,
    ) -> Self {
        Self {
            coordinator,
            root,
            rules: RULES,
            prompt: Some(prompt),
            format,
            thread: None,
            seen: Vec::new(),
        }
    }

    /// The coordinator, told it is something else than what steps in for a
    /// failing task.
    pub(super) fn with_rules(mut self, rules: &'static str) -> Self {
        self.rules = rules;
        self
    }

    /// The coordinator's next answer.
    pub(super) async fn answer(&mut self) -> Result<String> {
        let prompt = self.prompt.take().unwrap_or_default();
        let reply = self
            .coordinator
            .turn(self.root, self.thread.clone(), prompt, self.rules)
            .await?;
        self.thread = Some(reply.thread);
        Ok(reply.text)
    }

    /// The last answer didn't read: ask again, unless it failed the same
    /// way before.
    pub(super) fn wrong(&mut self, error: anyhow::Error) -> Result<()> {
        let message = format!("{error:#}");
        if self.seen.contains(&message) {
            return Err(error.context("The coordinator's answer kept failing the same way"));
        }
        self.seen.push(message);
        self.prompt = Some(format!(
            "That answer doesn't work: {error:#}\n\n{}",
            self.format
        ));
        Ok(())
    }
}

/// The coordinator reads; it never asks the person anything.
struct Quiet(mpsc::UnboundedSender<Control>);

impl TurnEvents for Quiet {
    fn started(&self, _thread: &str) {}

    fn spent(&self, thread: &str, cost: ThreadCost) {
        let _ = self.0.send(Control::Spent {
            thread: thread.to_owned(),
            cost,
        });
    }

    fn ask(&self, _question: Question) -> BoxFuture<'static, Option<usize>> {
        Box::pin(async { None })
    }
}

/// The models and effort a task may use.
#[derive(Clone, Debug)]
pub(super) struct Limits {
    /// The plan's worker models among those the harness offers, when it
    /// says which it offers.
    offered: Option<Vec<String>>,
    /// The plan's worker models, as the plan writes them.
    patterns: Vec<String>,
    /// Models a task's agent couldn't start on in this run.
    unavailable: BTreeSet<String>,
    effort: PlanEffort,
}

impl Limits {
    pub(super) fn new(plan: &Plan, offered: &[String], unavailable: &BTreeSet<String>) -> Self {
        let patterns = plan.front_matter.workers.models.clone();
        let offered = (!offered.is_empty()).then(|| {
            offered
                .iter()
                .filter(|model| patterns.iter().any(|pattern| glob_matches(pattern, model)))
                .filter(|model| !unavailable.contains(*model))
                .cloned()
                .collect()
        });
        Self {
            offered,
            patterns,
            unavailable: unavailable.clone(),
            effort: plan.front_matter.workers.effort,
        }
    }

    /// A model a task can move to when the one it names can't run: the
    /// first the plan allows that the account offers, or, when the
    /// account doesn't say, the first the plan names outright.
    pub(super) fn substitute(&self) -> Option<String> {
        match &self.offered {
            Some(offered) => offered.first().cloned(),
            None => self
                .patterns
                .iter()
                .find(|pattern| !pattern.contains('*') && !self.unavailable.contains(*pattern))
                .cloned(),
        }
    }

    /// The most effort a task may use.
    pub(super) fn effort(&self) -> PlanEffort {
        self.effort
    }

    pub(super) fn allows(&self, model: &str) -> bool {
        if self.unavailable.contains(model) {
            return false;
        }
        match &self.offered {
            Some(offered) => offered.iter().any(|known| known == model),
            None => self
                .patterns
                .iter()
                .any(|pattern| glob_matches(pattern, model)),
        }
    }

    pub(super) fn models(&self) -> String {
        match &self.offered {
            Some(offered) if offered.is_empty() => format!(
                "none: the account offers none of the plan's worker models ({})",
                self.patterns.join(", ")
            ),
            Some(offered) => offered.join(", "),
            None if self.unavailable.is_empty() => self.patterns.join(", "),
            None => format!(
                "{}, but not {}, which couldn't start",
                self.patterns.join(", "),
                self.unavailable
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

/// A task that kept failing, as the coordinator gets it.
pub(super) struct Failing {
    pub number: u32,
    pub title: String,
    pub brief: Vec<String>,
    pub model: String,
    pub effort: PlanEffort,
    /// Each failure, oldest first.
    pub errors: Vec<String>,
    pub blocked: bool,
    pub unstarted: bool,
    /// Where its work is, for the coordinator to read.
    pub root: PathBuf,
}

const RECOVERY_FORMAT: &str = "Reply with only a JSON object in a ```json fence, one of:\n\
{\"action\": \"retry\", \"why\": \"…\", \"model\": \"…\", \"effort\": \"…\", \"brief\": [\"…\", \"Done when …\"]}\n\
{\"action\": \"replan\", \"why\": \"…\"}\n\
{\"action\": \"ask\", \"why\": \"…\"}";

/// Ask the coordinator what to do about `failing`.
pub(super) async fn recover(
    coordinator: &Coordinator,
    plan: &Plan,
    failing: &Failing,
    limits: &Limits,
) -> Result<Recovery> {
    let prompt = recovery_prompt(plan, failing, limits);
    let mut asking = Asking::new(coordinator, &failing.root, prompt, RECOVERY_FORMAT);
    loop {
        let text = asking.answer().await?;
        match read_recovery(&text, limits) {
            Ok(recovery) => return Ok(recovery),
            Err(error) => asking.wrong(error)?,
        }
    }
}

fn recovery_prompt(plan: &Plan, failing: &Failing, limits: &Limits) -> String {
    let mut prompt = format!(
        "Plan: {}\n\nGoal:\n{}\n\nTask {}, \"{}\", keeps failing. Its brief:\n",
        plan.title,
        plan.goal.trim(),
        failing.number,
        failing.title
    );
    for line in &failing.brief {
        prompt.push_str(line);
        prompt.push('\n');
    }
    prompt.push_str(&format!(
        "\nIt ran on {} at {} effort. What went wrong, oldest first:\n",
        failing.model,
        failing.effort.as_str()
    ));
    for (index, error) in failing.errors.iter().enumerate() {
        prompt.push_str(&format!("{}. {error}\n", index + 1));
    }
    if failing.unstarted {
        prompt.push_str(
            "\nIts agent never started, so the same task on the same model fails the same way.\n",
        );
    }
    if failing.blocked {
        prompt.push_str(
            "\nIts worker said something outside the task stops it, or its goal can't hold \
             without the person.\n",
        );
    }
    prompt.push_str(&format!(
        "\nThe folder you're in holds the task's work so far. The task can use these \
         models: {}. Its effort can be at most {}.\n\n\
         Decide one of these:\n\
         - retry: run it again from a fresh thread, with a brief that fixes what went wrong, \
         on one of those models, at an effort within the limit. End the brief with a \
         sentence that starts \"Done when\". Its \"Eval:\" lines, the commands Snout runs on \
         its commit, stay as they are: leave them out.\n\
         - replan: the task can't work as the plan has it, and the plan's other tasks need \
         to change too.\n\
         - ask: only the person can fix it, such as access, a tool, or a decision the plan \
         doesn't make.\n\n{RECOVERY_FORMAT}",
        limits.models(),
        limits.effort.as_str()
    ));
    prompt
}

fn read_recovery(text: &str, limits: &Limits) -> Result<Recovery> {
    let value = json_in(text).context("There's no JSON object in your answer")?;
    let why = value["why"]
        .as_str()
        .map(str::trim)
        .filter(|why| !why.is_empty())
        .context("\"why\" is missing")?
        .to_owned();
    match value["action"].as_str() {
        Some("retry") => {
            let model = value["model"]
                .as_str()
                .context("\"model\" is missing")?
                .trim()
                .to_owned();
            ensure!(
                limits.allows(&model),
                "{model} isn't one of the models the task can use: {}",
                limits.models()
            );
            let named = value["effort"].as_str().context("\"effort\" is missing")?;
            let effort = PlanEffort::parse(named.trim())
                .with_context(|| format!("\"{named}\" isn't an effort"))?;
            ensure!(
                effort <= limits.effort,
                "{} effort is higher than the plan allows ({})",
                effort.as_str(),
                limits.effort.as_str()
            );
            let brief: Vec<String> = value["brief"]
                .as_array()
                .context("\"brief\" is missing")?
                .iter()
                .filter_map(Value::as_str)
                .map(|line| line.trim().to_owned())
                .filter(|line| !line.is_empty())
                .collect();
            ensure!(
                brief.join(" ").contains("Done when"),
                "The brief should end with a sentence that starts \"Done when\""
            );
            ensure!(
                !body_looks_like_secret(brief.join("\n").as_bytes()),
                "The brief looks like it holds a credential"
            );
            Ok(Recovery::Retry {
                brief,
                model,
                effort,
                why,
            })
        }
        Some("replan") => Ok(Recovery::Replan(why)),
        Some("ask") => Ok(Recovery::Ask(why)),
        Some(other) => bail!("\"action\" is \"{other}\", not retry, replan or ask"),
        None => bail!("\"action\" is missing"),
    }
}

/// The JSON object in `text`: the first ```json fence that holds one, or
/// else everything from the first `{` to the last `}`.
pub(super) fn json_in(text: &str) -> Option<Value> {
    let fenced = text
        .split("```")
        .skip(1)
        .step_by(2)
        .map(|block| block.strip_prefix("json").unwrap_or(block))
        .find_map(|block| {
            serde_json::from_str::<Value>(block.trim())
                .ok()
                .filter(Value::is_object)
        });
    fenced.or_else(|| {
        let start = text.find('{')?;
        let end = text.rfind('}')?;
        (start < end)
            .then(|| serde_json::from_str::<Value>(&text[start..=end]).ok())
            .flatten()
            .filter(Value::is_object)
    })
}

/// A plan whose tasks are to change.
pub(super) struct Replan {
    pub plan: Plan,
    /// The plan's document and script as they stand.
    pub markdown: String,
    pub script: String,
    /// The task whose failure or drop led here, when one did, and its
    /// failures.
    pub number: Option<u32>,
    pub errors: Vec<String>,
    /// Why the coordinator changed it before, when it did.
    pub recovered: Option<String>,
    /// What led here.
    pub cause: ReplanCause,
    /// The plan's worktree, with the work taken so far.
    pub root: PathBuf,
}

/// What a replan answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ReplanCause {
    /// A task kept failing after the coordinator changed it.
    Failed,
    /// The person asked for it after a task failed.
    Asked,
    /// These tasks were dropped, and groups after them may need their work.
    Dropped(Vec<u32>),
    /// The plan's goal check found its goal not met: what is missing.
    GoalNotMet(String),
}

/// The plan as the coordinator rewrote it, checked.
#[derive(Debug)]
pub(super) struct Replanned {
    pub markdown: String,
    pub script: String,
    pub why: String,
}

const REPLAN_FORMAT: &str = "Reply with a first line \"Why: <what changed and why, in a sentence>\", \
then the whole plan document in a ```markdown fence and the script in a ```js fence.";

/// Have the coordinator rewrite the tasks `replan` has left.
pub(super) async fn replan(
    coordinator: &Coordinator,
    replan: &Replan,
    progress: &Progress,
    limits: &Limits,
    stop: Arc<AtomicBool>,
) -> Result<Replanned> {
    let prompt = replan_prompt(replan, progress, limits);
    let mut asking = Asking::new(coordinator, &replan.root, prompt, REPLAN_FORMAT);
    loop {
        let text = asking.answer().await?;
        match read_replan(&text, replan, progress, limits, stop.clone()).await {
            Ok(replanned) => return Ok(replanned),
            Err(error) => asking.wrong(error)?,
        }
    }
}

fn replan_prompt(replan: &Replan, progress: &Progress, limits: &Limits) -> String {
    let task = replan
        .number
        .map_or_else(|| "a task".to_owned(), |number| format!("task {number}"));
    let mut prompt = match &replan.cause {
        ReplanCause::Asked => format!(
            "The person asked for a new plan after {task} failed. What went wrong, oldest first:\n"
        ),
        ReplanCause::Failed => format!(
            "{} kept failing, and running it again with a new brief didn't help. What went \
             wrong, oldest first:\n",
            capitalized(&task)
        ),
        ReplanCause::Dropped(numbers) => format!(
            "Task {} was dropped, so its work isn't on the plan's branch. Tasks after it may \
             have counted on that work: give them what they need another way, such as a new \
             task that does it again, or change them. A dropped task's work stays on its own \
             branch, named like the plan's branch with .t<number> on the end.\n",
            numbers
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", task ")
        ),
        ReplanCause::GoalNotMet(missing) => format!(
            "Every group is taken, but the plan's goal isn't met yet. What the goal check \
             found missing:\n{missing}\n\nAdd the tasks that get it there.\n"
        ),
    };
    for (index, error) in replan.errors.iter().enumerate() {
        prompt.push_str(&format!("{}. {error}\n", index + 1));
    }
    if let Some(why) = &replan.recovered {
        prompt.push_str(&format!("\nWhy its brief changed before: {why}\n"));
    }
    prompt.push_str(&format!(
        "\nThe plan as it stands:\n```markdown\n{}\n```\n\nIts script:\n```js\n{}\n```\n",
        replan.markdown.trim(),
        replan.script.trim()
    ));
    let mut done = Vec::new();
    let mut taken: Vec<_> = progress.taken_tasks.iter().collect();
    taken.sort();
    for (group, tasks) in taken {
        let list = tasks
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        done.push(format!(
            "- Group {group} is taken: the work of task {list} is on the plan's branch."
        ));
    }
    let mut numbers: Vec<_> = progress.tasks.keys().copied().collect();
    numbers.sort_unstable();
    for number in numbers {
        let task = &progress.tasks[&number];
        if let Some(report) = task.report.as_deref().filter(|report| !report.is_empty()) {
            done.push(format!("- Task {number} reported: {report}"));
        }
        if task.dropped {
            done.push(format!("- Task {number} was dropped."));
        } else if task.finished.is_some()
            && !progress
                .taken_tasks
                .values()
                .any(|tasks| tasks.contains(&number))
        {
            done.push(format!(
                "- Task {number} is finished, and waits for its group."
            ));
        }
    }
    if !done.is_empty() {
        prompt.push_str("\nWhat's done:\n");
        prompt.push_str(&done.join("\n"));
        prompt.push('\n');
    }
    prompt.push_str(&format!(
        "\nThe folder you're in is the plan's worktree, with the work taken so far.\n\n\
         Rewrite the plan's tasks and script so its goal can still be met:\n\
         - Keep each taken group with its letter and tasks, and each finished task, with \
         its number, in its group.\n\
         - Change, split, drop or add the other tasks. A new task gets a number above every \
         number the plan has used.\n\
         - Workers can use these models: {}. Effort can be at most {}.\n\
         - Each task's brief ends with a sentence that starts \"Done when\", then an \
         \"Eval: <command>\" line for each command that must pass on its commit. Keep each \
         task's Eval lines: the person has to read a plan that changes or drops one.\n\
         - Groups run in order and a group's tasks at once, so tasks in a group don't edit \
         the same files.\n\
         - Only the tasks and the script change: the rest of the plan stays as it is.\n\n\
         {REPLAN_FORMAT}",
        limits.models(),
        limits.effort.as_str()
    ));
    prompt
}

async fn read_replan(
    text: &str,
    replan: &Replan,
    progress: &Progress,
    limits: &Limits,
    stop: Arc<AtomicBool>,
) -> Result<Replanned> {
    let why = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Why:"))
        .map(str::trim)
        .filter(|why| !why.is_empty())
        .context("The answer should start with a line \"Why:\" that says what changed")?
        .to_owned();
    let (markdown, script) = extract_plan_and_script(text)?;
    let drafted = parse(&markdown).map_err(|error| anyhow!("The plan doesn't parse: {error}"))?;
    let plan = merge(&replan.plan, drafted);
    keeps_done_work(&replan.plan, &plan, progress)?;
    let used = replan
        .plan
        .groups
        .iter()
        .flat_map(|group| &group.tasks)
        .map(|task| task.number)
        .chain(progress.tasks.keys().copied())
        .max()
        .unwrap_or_default();
    for task in plan.groups.iter().flat_map(|group| &group.tasks) {
        let known = replan
            .plan
            .groups
            .iter()
            .flat_map(|group| &group.tasks)
            .any(|old| old.number == task.number);
        ensure!(
            known || task.number > used,
            "Task {} is new, so it needs a number above {used}",
            task.number
        );
    }
    let printed = print(&plan);
    let plan = parse(&printed).map_err(|error| anyhow!("The plan doesn't parse: {error}"))?;
    let script = if script.ends_with('\n') {
        script
    } else {
        format!("{script}\n")
    };
    ensure!(
        !body_looks_like_secret(printed.as_bytes()) && !body_looks_like_secret(script.as_bytes()),
        "The plan looks like it holds a credential"
    );
    check_steps(&plan, &script, limits, stop).await?;
    Ok(Replanned {
        markdown: printed,
        script,
        why,
    })
}

/// Whether `script` reads into steps for `plan`, and every model it runs is
/// one the account offers: the coordinator's, and each task's among the
/// plan's worker models. An empty `offered` means the harness doesn't say.
pub(crate) async fn check_runnable(
    plan: &Plan,
    script: &str,
    offered: &[String],
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let coordinator = &plan.front_matter.coordinator.model;
    ensure!(
        offered.is_empty() || offered.contains(coordinator),
        "The coordinator uses {coordinator}, which this account doesn't offer. Use one of: {}",
        offered.join(", ")
    );
    check_steps(
        plan,
        script,
        &Limits::new(plan, offered, &BTreeSet::new()),
        stop,
    )
    .await
}

async fn check_steps(
    plan: &Plan,
    script: &str,
    limits: &Limits,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let reading = (plan.clone(), script.to_owned());
    let steps = tokio::task::spawn_blocking(move || plan_steps(&reading.0, &reading.1, stop))
        .await
        .context("The script reader stopped")??;
    for step in &steps {
        if let Step::Group { tasks, .. } = step {
            for task in tasks {
                ensure!(
                    limits.allows(&task.model),
                    "Task {} uses {}, which isn't one the workers can use. Use one of: {}",
                    task.number,
                    task.model,
                    limits.models()
                );
            }
        }
    }
    Ok(())
}

/// `current` with the tasks of `drafted`. Only the tasks change: a task
/// the plan had keeps its mark.
fn merge(current: &Plan, drafted: Plan) -> Plan {
    let mut plan = current.clone();
    plan.groups = drafted.groups;
    for task in plan
        .groups
        .iter_mut()
        .flat_map(|group| group.tasks.iter_mut())
    {
        task.status = current
            .groups
            .iter()
            .flat_map(|group| &group.tasks)
            .find(|old| old.number == task.number)
            .map_or(TaskStatus::Pending, |old| old.status);
    }
    plan
}

/// Taken groups and finished tasks stay as they were.
fn keeps_done_work(current: &Plan, plan: &Plan, progress: &Progress) -> Result<()> {
    let group_of = |plan: &Plan, number: u32| {
        plan.groups
            .iter()
            .find(|group| group.tasks.iter().any(|task| task.number == number))
            .map(|group| group.letter)
    };
    for (group, tasks) in &progress.taken_tasks {
        let kept: BTreeSet<u32> = plan
            .groups
            .iter()
            .find(|planned| planned.letter.to_string() == *group)
            .map(|planned| planned.tasks.iter().map(|task| task.number).collect())
            .unwrap_or_default();
        let taken: BTreeSet<u32> = tasks.iter().copied().collect();
        let dropped = |number: &u32| {
            current
                .groups
                .iter()
                .flat_map(|group| &group.tasks)
                .any(|task| task.number == *number && task.status == TaskStatus::Dropped)
        };
        ensure!(
            taken.is_subset(&kept) && kept.difference(&taken).all(dropped),
            "Group {group} is taken: keep it with tasks {}",
            taken
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for (number, task) in &progress.tasks {
        if task.finished.is_some() && !task.dropped {
            let was = group_of(current, *number);
            ensure!(
                group_of(plan, *number) == was,
                "Task {number} is finished: keep it in group {}",
                was.map_or_else(|| "it was in".to_owned(), |letter| letter.to_string())
            );
        }
    }
    Ok(())
}

/// Put the new plan in place of the old, each file whole or not at all.
pub(super) fn write_plan(markdown: &Path, script: &Path, replanned: &Replanned) -> Result<()> {
    for (path, contents) in [
        (markdown, replanned.markdown.as_str()),
        (script, replanned.script.as_str()),
    ] {
        let dir = path.parent().context("A plan's file has no folder")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)
            .with_context(|| format!("Could not write in {}", dir.display()))?;
        std::io::Write::write_all(&mut file, contents.as_bytes())
            .with_context(|| format!("Could not write {}", path.display()))?;
        file.persist(path)
            .with_context(|| format!("Could not replace {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "recover_tests.rs"]
mod tests;

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}
