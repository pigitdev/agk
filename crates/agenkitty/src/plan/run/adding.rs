//! A task the person asks for while a plan runs (RFC-129): the coordinator
//! reads the plan and its branch, and drafts one task in the person's words,
//! or says why there is none to draft.

use std::path::PathBuf;

use agenkitty_core::body_looks_like_secret;
use agenkitty_core::plan::{Plan, PlanEffort, TaskDraft};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;

use super::recover::{Asking, Coordinator, Limits, json_in};

const RULES: &str = "You coordinate a plan that is running. The person asks for one more task. You \
only read: draft the task, and let the plan's workers do it. Never ask the person anything.";

const FORMAT: &str = "Reply with only a JSON object in a ```json fence, one of:\n\
{\"action\": \"add\", \"title\": \"…\", \"brief\": [\"…\"], \"done_when\": \"Done when …\", \
\"evals\": [\"…\"], \"model\": \"…\", \"effort\": \"…\", \"group\": \"…\", \"why\": \"…\"}\n\
{\"action\": \"covered\", \"task\": 1, \"why\": \"…\"}\n\
{\"action\": \"outside\", \"why\": \"…\"}";

/// A new group of its own, as the coordinator names it.
const NEW: &str = "new";

/// What the person asks for, and the plan it goes into.
pub(super) struct Wish {
    pub words: String,
    pub plan: Plan,
    pub markdown: String,
    /// The groups that haven't started, which the task can join.
    pub open: Vec<String>,
    /// The draft these words change, when they do.
    pub before: Option<TaskDraft>,
    /// The plan's worktree, with the work taken so far.
    pub root: PathBuf,
}

/// What the coordinator made of it. The group and number are the run's to
/// settle: `group` is empty for one of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Drafted {
    Task(TaskDraft),
    /// This task does it already.
    Covered(u32, String),
    /// The plan's goal doesn't cover it.
    Outside(String),
}

pub(super) async fn draft(
    coordinator: &Coordinator,
    wish: &Wish,
    limits: &Limits,
) -> Result<Drafted> {
    let mut asking =
        Asking::new(coordinator, &wish.root, prompt(wish, limits), FORMAT).with_rules(RULES);
    loop {
        let text = asking.answer().await?;
        match read(&text, wish, limits) {
            Ok(drafted) => return Ok(drafted),
            Err(error) => asking.wrong(error)?,
        }
    }
}

fn prompt(wish: &Wish, limits: &Limits) -> String {
    let mut prompt = format!(
        "The plan as it stands:\n\n{}\n\nThe person asks for:\n{}\n",
        wish.markdown.trim_end(),
        wish.words.trim()
    );
    if let Some(before) = &wish.before {
        prompt.push_str(&format!(
            "\nThat changes this draft of yours, which isn't in the plan:\n{}\n{}\n{}\n",
            before.title,
            before.brief.join("\n"),
            before.done_when
        ));
        for command in &before.evals {
            prompt.push_str(&format!("Eval: {command}\n"));
        }
    }
    let groups = match wish.open.is_empty() {
        true => format!("Every group has started, so its group is \"{NEW}\", one of its own."),
        false => format!(
            "It can join a group that hasn't started ({}), when it edits none of the files \
             that group's tasks do and uses none of their work, or \"{NEW}\", a group of its \
             own after the others.",
            wish.open.join(", ")
        ),
    };
    prompt.push_str(&format!(
        "\nThe folder you're in is the plan's worktree, with the work taken so far. Read what \
         the task touches, then draft one task:\n\
         - \"title\" says what it does, on one line. \"brief\" is what its worker needs to \
         know, a sentence or two to a line: the files, and what must stay as it is.\n\
         - \"done_when\" is one sentence that starts \"Done when\", which its worker works \
         toward.\n\
         - \"evals\" are the commands that must pass on the task's own commit, in a checkout \
         without files git ignores: the narrowest that cover it. A task that only reads has \
         none.\n\
         - It can use these models: {}. Its effort can be at most {}.\n\
         - {groups}\n\
         - \"why\" says in a sentence why it needs a task of its own.\n\n\
         If a task of the plan does this already, answer \"covered\" and name the task. If \
         the plan's goal doesn't cover it, answer \"outside\" and say why.\n\n{FORMAT}",
        limits.models(),
        limits.effort().as_str()
    ));
    prompt
}

fn text_of<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    let text = value[key].as_str().map(str::trim).unwrap_or_default();
    ensure!(!text.is_empty(), "\"{key}\" is missing");
    Ok(text)
}

/// The strings listed under `key`, each line of them on its own.
fn lines_of(value: &Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .flat_map(str::lines)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn read(text: &str, wish: &Wish, limits: &Limits) -> Result<Drafted> {
    let value = json_in(text).context("The answer holds no JSON object")?;
    let why = text_of(&value, "why")?.to_owned();
    match value["action"].as_str() {
        Some("covered") => {
            let task = value["task"]
                .as_u64()
                .and_then(|task| u32::try_from(task).ok())
                .filter(|number| {
                    let mut tasks = wish.plan.groups.iter().flat_map(|group| &group.tasks);
                    tasks.any(|task| task.number == *number)
                })
                .context("\"task\" should be the number of a task in the plan")?;
            Ok(Drafted::Covered(task, why))
        }
        Some("outside") => Ok(Drafted::Outside(why)),
        Some("add") => {
            let title = text_of(&value, "title")?;
            ensure!(title.lines().count() == 1, "\"title\" should be one line");
            let done_when = text_of(&value, "done_when")?
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            ensure!(
                done_when.starts_with("Done when "),
                "\"done_when\" should start with \"Done when\""
            );
            let brief: Vec<String> = lines_of(&value, "brief")
                .into_iter()
                .filter(|line| agenkitty_core::plan::eval_in(line).is_none())
                .collect();
            ensure!(
                !brief.iter().any(|line| line.contains("Done when")),
                "\"Done when\" belongs in \"done_when\", not in \"brief\""
            );
            let evals = lines_of(&value, "evals");
            let model = text_of(&value, "model")?;
            ensure!(
                limits.allows(model),
                "{model} isn't one of the models the task can use: {}",
                limits.models()
            );
            let named = text_of(&value, "effort")?;
            let effort =
                PlanEffort::parse(named).with_context(|| format!("\"{named}\" isn't an effort"))?;
            ensure!(
                effort <= limits.effort(),
                "{} effort is higher than the plan allows ({})",
                effort.as_str(),
                limits.effort().as_str()
            );
            let group = text_of(&value, "group")?;
            ensure!(
                group == NEW || wish.open.iter().any(|open| open == group),
                "Group {group} can't take the task: name one of [{}], or \"{NEW}\"",
                wish.open.join(", ")
            );
            let whole = format!("{title}\n{}\n{done_when}", brief.join("\n"));
            ensure!(
                !body_looks_like_secret(whole.as_bytes())
                    && !body_looks_like_secret(evals.join("\n").as_bytes()),
                "The task looks like it holds a credential"
            );
            Ok(Drafted::Task(TaskDraft {
                number: 0,
                title: title.to_owned(),
                brief,
                done_when,
                evals,
                model: model.to_owned(),
                effort: effort.as_str().to_owned(),
                group: if group == NEW { "" } else { group }.to_owned(),
                runs: String::new(),
                why,
            }))
        }
        Some(other) => bail!("\"action\" is \"{other}\", not add, covered or outside"),
        None => bail!("\"action\" is missing"),
    }
}
