//! A plan's script, read into the steps it takes and checked against its
//! plan before anything runs.
//!
//! The script is read once, in a QuickJS context where `task`, `group` and
//! `check` only write down what the script asks for. The run then takes
//! those steps in order, so the script never runs alongside the work.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agenkitty_core::plan::{Plan, PlanEffort};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use rquickjs::{CatchResultExt, Context, Function, Promise, Runtime};
use serde::Deserialize;
use serde_json::Value;

/// The machine a task or check runs on when the script names none.
pub(crate) const HERE: &str = "here";

// The context has the language and nothing else: no clock, no randomness,
// no files, network or environment. The script is the body of an async
// function whose only names of Snout's are `task`, `group` and `check`.
const READER: &str = r#"
    (source) => {
        delete globalThis.Date;
        Math.random = undefined;
        const steps = [];
        const on = (options) => (options == null ? null : options.on ?? null);
        const task = (n, model, effort, options) => ({ n, model, effort, on: on(options) });
        const group = async (name, tasks) => {
            steps.push({ kind: "group", name, tasks });
        };
        const check = async (command, options) => {
            steps.push({ kind: "check", command, on: on(options) });
        };
        const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
        const script = new AsyncFunction("task", "group", "check", '"use strict";\n' + source);
        return script(task, group, check).then(() => JSON.stringify(steps));
    }
"#;

/// One task as the script places it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScriptTask {
    pub number: u32,
    pub model: String,
    pub effort: PlanEffort,
    /// The machine its builds and tests run on, when not this computer.
    pub on: Option<String>,
}

/// One step of the script, in the order the script takes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Group {
        name: String,
        tasks: Vec<ScriptTask>,
    },
    Check {
        command: String,
        /// The machine it runs on, when not this computer.
        on: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RawStep {
    Group { name: String, tasks: Vec<RawTask> },
    Check { command: String, on: Option<String> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTask {
    n: u32,
    model: String,
    effort: String,
    on: Option<String>,
}

/// Read `source` into the steps it writes down. A set `stop` ends a script
/// that never finishes, such as one stuck in a loop.
fn read_script(source: &str, stop: Arc<AtomicBool>) -> Result<Vec<Value>> {
    let runtime = Runtime::new().context("Could not start the script reader")?;
    runtime.set_interrupt_handler(Some(Box::new(move || stop.load(Ordering::Acquire))));
    let context = Context::full(&runtime).context("Could not start the script reader")?;
    let steps = context.with(|ctx| {
        let run = || -> rquickjs::Result<String> {
            let reader: Function = ctx.eval(READER)?;
            let promise: Promise = reader.call((source.to_owned(),))?;
            promise.finish::<String>()
        };
        match run().catch(&ctx) {
            Ok(steps) => Ok(steps),
            Err(rquickjs::CaughtError::Error(rquickjs::Error::WouldBlock)) => {
                Err("it waits on something that never finishes".to_owned())
            }
            Err(error) => Err(error.to_string()),
        }
    });
    let steps = steps.map_err(|error| anyhow!("The plan's script failed: {error}"))?;
    serde_json::from_str(&steps).context("The plan's script gave steps Snout can't read")
}

/// Read `source` and check its steps against `plan`: every task of the plan
/// once, in the group of its heading, on a model and at an effort the plan
/// allows, here.
pub(crate) fn plan_steps(plan: &Plan, source: &str, stop: Arc<AtomicBool>) -> Result<Vec<Step>> {
    let raw = read_script(source, stop)?;
    let mut steps = Vec::with_capacity(raw.len());
    for (index, value) in raw.into_iter().enumerate() {
        let step: RawStep = serde_json::from_value(value).with_context(|| {
            format!("Step {} of the script isn't a group or a check", index + 1)
        })?;
        steps.push(step);
    }
    validate(plan, steps)
}

fn validate(plan: &Plan, raw: Vec<RawStep>) -> Result<Vec<Step>> {
    let homes: HashMap<u32, char> = plan
        .groups
        .iter()
        .flat_map(|group| group.tasks.iter().map(|task| (task.number, group.letter)))
        .collect();
    let workers = &plan.front_matter.workers;
    let mut placed = HashSet::new();
    let mut groups = HashSet::new();
    let mut steps = Vec::with_capacity(raw.len());
    for step in raw {
        match step {
            RawStep::Group { name, tasks } => {
                let letter = single_letter(&name)
                    .with_context(|| format!("Group \"{name}\" should be named by one letter"))?;
                ensure!(
                    plan.groups.iter().any(|group| group.letter == letter),
                    "The script runs group {name}, but the plan has no group {name}"
                );
                ensure!(
                    groups.insert(letter),
                    "The script runs group {name} more than once"
                );
                ensure!(!tasks.is_empty(), "Group {name} in the script has no tasks");
                let mut checked = Vec::with_capacity(tasks.len());
                for task in tasks {
                    let number = task.n;
                    let home = homes.get(&number).with_context(|| {
                        format!("The script runs task {number}, which the plan doesn't have")
                    })?;
                    ensure!(
                        *home == letter,
                        "Task {number} is under group {home} in the plan, but the script runs it in group {name}"
                    );
                    ensure!(
                        placed.insert(number),
                        "The script runs task {number} more than once"
                    );
                    let on = machine(task.on.as_deref(), plan).with_context(|| {
                        format!("Task {number} can't run where the script says")
                    })?;
                    ensure!(
                        workers
                            .models
                            .iter()
                            .any(|pattern| glob_matches(pattern, &task.model)),
                        "Task {number} uses {}, which isn't one of the plan's worker models ({})",
                        task.model,
                        workers.models.join(", ")
                    );
                    let effort = PlanEffort::parse(&task.effort).with_context(|| {
                        format!(
                            "Task {number} has effort \"{}\", which isn't an effort",
                            task.effort
                        )
                    })?;
                    ensure!(
                        effort <= workers.effort,
                        "Task {number} runs at {} effort, higher than the plan allows ({})",
                        effort.as_str(),
                        workers.effort.as_str()
                    );
                    checked.push(ScriptTask {
                        number,
                        model: task.model,
                        effort,
                        on,
                    });
                }
                steps.push(Step::Group {
                    name: letter.to_string(),
                    tasks: checked,
                });
            }
            RawStep::Check { command, on } => {
                ensure!(
                    !command.trim().is_empty(),
                    "A check in the script has no command"
                );
                let on = machine(on.as_deref(), plan).with_context(|| {
                    format!("The check \"{command}\" can't run where the script says")
                })?;
                steps.push(Step::Check { command, on });
            }
        }
    }
    let mut missing: Vec<u32> = homes
        .keys()
        .copied()
        .filter(|number| !placed.contains(number))
        .collect();
    missing.sort_unstable();
    if !missing.is_empty() {
        let list = missing
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        bail!("The script never runs task {list}");
    }
    Ok(steps)
}

fn single_letter(name: &str) -> Option<char> {
    let mut chars = name.chars();
    let letter = chars.next()?;
    (chars.next().is_none() && letter.is_ascii_uppercase()).then_some(letter)
}

/// The machine `on` sends work to, `None` for this computer, or why work
/// may not go there. Whether the machine can take it is asked when it runs.
fn machine(on: Option<&str>, plan: &Plan) -> Result<Option<String>> {
    match on {
        None | Some(HERE) => Ok(None),
        Some(name) => plan
            .front_matter
            .machines
            .iter()
            .find(|listed| listed.eq_ignore_ascii_case(name))
            .map(|listed| Some(listed.clone()))
            .with_context(|| format!("{name} isn't one of the plan's machines")),
    }
}

/// Whether `text` matches `pattern`, where `*` stands for any run of
/// characters and `?` for one.
pub(crate) fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == '?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((star_p, star_t)) => {
                    p = star_p + 1;
                    t = star_t + 1;
                    star = Some((star_p, star_t + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

pub(crate) mod place;

#[cfg(test)]
mod tests;
