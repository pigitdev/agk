use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agenkitty_core::plan::{
    PLANS_DIR, Plan, PlanState, is_valid_slug, parse, plan_markdown_rel_path, plan_script_rel_path,
    print, slugify,
};
use agenkitty_core::{FrameworkEventKind, ToolProfile, body_looks_like_secret};
use agk::prelude::ModelRef;
use agk_core::{Role, ThinkingLevel};
use anyhow::{Context, Result, bail, ensure};

use crate::settings::ConfigChange;
use crate::supervisor::{AgentRunOptions, FrameworkRunner};
use crate::tools::default_fs_read_only_tool_ids;

pub(super) const DEFAULT_PLAN_SKILL: &str = "\
You are the coordinator. Turn one request into a plan that other agents carry out.
A plan is two files under .agenkitty/plans/:
- <slug>.md: the plan document;
- <slug>.js: the script.

Read the repository with your read-only tools before planning so every file path,
test target, and check command is real.

Plan document rules:
- Start on line 1 with YAML front matter delimited by `---` lines containing:
  plan, state (must be `planning`), coordinator (model, effort),
  workers (models list, effort), at_once, answers (all | not-critical | none),
  and optional budget and machines.
- Follow with `# <Title>`, `## Goal`, `## Tasks`, and optionally
  `## Open questions`, `## Decisions`, `## Progress`.
- Under `## Tasks`, each group is `### <Letter> · <when it starts>` with
  single uppercase letters A, B, C, ...
- Each task line is `- [ ] <n> <title>` with unique sequential positive numbers
  and no model or agent names on the task line. Put the task brief on 2-space
  indented lines beneath it, ending with a sentence that starts with
  `Done when`: the worker keeps going until it holds.
- After that sentence, a task that changes something a command can judge gets
  its eval: one `Eval: <command>` line for each command, in order. Snout runs
  them on the task's own commit, in a checkout of its own in the command
  sandbox: the other tasks' work and files git ignores, such as installed
  packages, aren't there. A failure goes back to the task's worker. Use the
  narrowest command that covers the task, such as one test's name, and one
  that fails when the work isn't done. A task that only reads has none.
- Never write a fixed cap into a brief, such as a count, size, entry or time
  limit the work picks for itself. Where a bound is needed, make it a setting
  with no limit by default.
- Tasks in the same group run at once and must not edit the same files.
- A task that uses another task's work, such as a function it adds, goes in
  a later group than that task.
- Put only questions the repository cannot answer under `## Open questions`,
  numbered `1. <question>` with indented `1. <choice>`, `2. <choice>` options.

Script rules:
- Use only `await group(\"A\", [...])`, `task(n, model, effort, { on })`, and
  `await check(command, { on })`.
- Every task in the plan appears once, in its own group, with a short comment
  saying why that model and effort were chosen.
- Nothing runs until the user starts the plan.
- Never write credentials, tokens, or key material into a plan or script.";

/// The agent id of a plan draft's thread.
pub(crate) const COORDINATOR: &str = "plan-coordinator";

/// What the coordinator is told when a draft carries on after it was cut off,
/// such as by Snout closing. Its thread holds what it read before.
const CARRY_ON: &str = "Drafting was interrupted. Carry on from where you stopped, \
then reply with the plan document inside a ```markdown fence and the script \
inside a ```js fence.";

/// Parameters for drafting a plan through the session's existing agent loop.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DraftRequest {
    pub workspace: PathBuf,
    pub session_id: Option<String>,
    pub model: String,
    pub effort: ThinkingLevel,
    pub available_models: Vec<String>,
    pub prompt: String,
}

/// Output of a completed plan draft, saved under `.agenkitty/plans/`.
#[derive(Clone, Debug)]
pub struct DraftedPlan {
    pub slug: String,
    pub title: String,
    pub markdown_path: PathBuf,
    pub script_path: PathBuf,
    pub markdown_rel_path: String,
    pub script_rel_path: String,
    pub plan: Plan,
    pub script: String,
}

/// Draft a plan using the session's own model and provider through the existing
/// [`FrameworkRunner`] agent loop, with read-only repository tools only.
pub async fn draft_plan(runner: FrameworkRunner, request: DraftRequest) -> Result<DraftedPlan> {
    let thread = draft_thread(&runner, &request).await?;
    run_draft(runner, &request, &thread).await
}

/// The coordinator's runner: the session's model and effort, with read-only
/// repository tools.
fn coordinator(runner: &FrameworkRunner, request: &DraftRequest) -> FrameworkRunner {
    runner.clone().with_configuration_overrides(ConfigChange {
        model: Some(request.model.clone()),
        effort: Some(request.effort),
        profile: Some(ToolProfile::ReadOnly),
        goal: None,
        planning: None,
    })
}

fn coordinator_options(request: &DraftRequest, system: String, prompt: String) -> AgentRunOptions {
    AgentRunOptions {
        agent_id: COORDINATOR.to_owned(),
        model: request.model.clone(),
        system,
        prompt,
        thread_id: None,
        max_steps_per_turn: 0,
        tool_ids: default_fs_read_only_tool_ids(),
    }
}

/// Make the thread a draft runs on. It belongs to the session that asked
/// for the plan, so it is not a session of its own.
pub(crate) async fn draft_thread(
    runner: &FrameworkRunner,
    request: &DraftRequest,
) -> Result<String> {
    ensure!(
        !request.prompt.trim().is_empty(),
        "Plan prompt cannot be empty"
    );
    let options = coordinator_options(request, String::new(), String::new());
    coordinator(runner, request)
        .create_session_under(&options, request.session_id.as_deref())
        .await
        .context("Could not start the plan draft")
}

/// Draft a plan on `thread`. A thread that already holds part of the work,
/// because an earlier run was cut off, carries on from there.
pub(crate) async fn run_draft(
    runner: FrameworkRunner,
    request: &DraftRequest,
    thread: &str,
) -> Result<DraftedPlan> {
    let prompt = request.prompt.trim();
    ensure!(!prompt.is_empty(), "Plan prompt cannot be empty");

    let coordinator_runner = coordinator(&runner, request);
    let started = coordinator_runner
        .session_replay(thread)
        .await
        .is_ok_and(|(history, _)| !history.is_empty());
    let user_prompt = if started {
        CARRY_ON.to_owned()
    } else {
        let conversation = match request.session_id.as_deref() {
            Some(session_id) => summarize_conversation(&runner, session_id).await,
            None => String::new(),
        };
        build_coordinator_prompt(prompt, &conversation)
    };
    let existing_slugs = list_existing_slugs(&request.workspace);
    let system = build_coordinator_system(&runner, request, &existing_slugs);
    let tool_ids = default_fs_read_only_tool_ids();
    let options = AgentRunOptions {
        thread_id: Some(thread.to_owned()),
        ..coordinator_options(request, system.clone(), user_prompt)
    };

    let report = coordinator_runner
        .run_prompt(options)
        .await
        .context("Plan drafting failed")?;
    if report.failed() {
        let message = report
            .events
            .iter()
            .rev()
            .find_map(|event| {
                (event.kind == FrameworkEventKind::Failed)
                    .then(|| event.message.clone())
                    .flatten()
            })
            .unwrap_or_else(|| "Coordinator turn failed".to_owned());
        bail!("{message}");
    }

    // A draft that doesn't validate goes back to the coordinator with the
    // exact line-numbered error, for as long as each answer fails in a new
    // way. The same error twice means it isn't getting closer, so drafting
    // stops there rather than after a set number of tries.
    let mut text = final_assistant_text(&report);
    let thread_id = report.thread_id;
    let mut seen_errors: Vec<String> = Vec::new();
    // A script that never ends stops being read once drafting does.
    let stop = StopOnDrop(Arc::new(AtomicBool::new(false)));
    let parsed_output = loop {
        let error = match validate_draft_response(&text) {
            // The plan runs as it is written, so its script must read and
            // its models be ones the account offers.
            Ok((plan, script)) => match crate::plan::run::check_runnable(
                &plan,
                &script,
                &request.available_models,
                stop.0.clone(),
            )
            .await
            {
                Ok(()) => break (plan, script),
                Err(error) => error,
            },
            Err(error) => error,
        };
        let message = format!("{error:#}");
        if seen_errors.contains(&message) {
            return Err(error.context("The drafted plan kept failing the same way"));
        }
        seen_errors.push(message);
        let repair_prompt = format!(
            "Your drafted plan did not validate:\n{error:#}\n\n\
             Please reply with the corrected plan document inside a ```markdown fence \
             and the script inside a ```js fence."
        );
        let repair_report = coordinator_runner
            .run_prompt(AgentRunOptions {
                agent_id: COORDINATOR.to_owned(),
                model: request.model.clone(),
                system: system.clone(),
                prompt: repair_prompt,
                thread_id: Some(thread_id.clone()),
                max_steps_per_turn: 0,
                tool_ids: tool_ids.clone(),
            })
            .await
            .context("Plan drafting repair turn failed")?;
        if repair_report.failed() {
            return Err(error);
        }
        text = final_assistant_text(&repair_report);
    };

    let (mut plan, script) = parsed_output;
    // Nothing runs during drafting.
    plan.front_matter.state = PlanState::Planning;

    let base_slug = if is_valid_slug(&plan.front_matter.plan) {
        plan.front_matter.plan.clone()
    } else {
        slugify(&plan.title)
    };
    let slug = unique_slug(&base_slug, &existing_slugs);
    plan.front_matter.plan = slug.clone();
    // The plan belongs to the session that asked for it (RFC-123).
    plan.front_matter.session.clone_from(&request.session_id);

    let printed = print(&plan);
    let normalized_script = if script.ends_with('\n') {
        script
    } else {
        format!("{script}\n")
    };

    ensure!(
        !body_looks_like_secret(printed.as_bytes())
            && !body_looks_like_secret(normalized_script.as_bytes()),
        "Refused to write a plan containing credential-like material"
    );

    // Re-parse our own canonical output so we never write an invalid plan file.
    let plan = parse(&printed).context("Printed plan failed validation")?;

    let plans_dir = plans_dir_inside(&request.workspace)?;
    let markdown_rel_path = plan_markdown_rel_path(&slug);
    let script_rel_path = plan_script_rel_path(&slug);
    let markdown_path = plans_dir.join(format!("{slug}.md"));
    let script_path = plans_dir.join(format!("{slug}.js"));

    // Never over a file that is already there, even one made while drafting.
    write_new(&markdown_path, &printed)?;
    if let Err(error) = write_new(&script_path, &normalized_script) {
        let _ = std::fs::remove_file(&markdown_path);
        return Err(error);
    }

    Ok(DraftedPlan {
        slug,
        title: plan.title.clone(),
        markdown_path,
        script_path,
        markdown_rel_path,
        script_rel_path,
        plan,
        script: normalized_script,
    })
}

/// Stops a script being read once the drafting that reads it is dropped.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn validate_draft_response(response: &str) -> Result<(Plan, String)> {
    let (plan_md, script_js) = extract_plan_and_script(response)?;
    let plan = parse(&plan_md).map_err(|err| anyhow::anyhow!("Invalid plan file: {err}"))?;
    ensure!(!script_js.trim().is_empty(), "Plan script cannot be empty");
    Ok((plan, script_js))
}

/// Extract the Markdown plan document and JavaScript script from a coordinator
/// response. Accepts fenced `markdown`/`md` + `js`/`javascript` code blocks, or
/// a raw `---` front-matter document followed by a fenced `js` block.
pub fn extract_plan_and_script(response: &str) -> Result<(String, String)> {
    let blocks = parse_fenced_blocks(response);
    let mut plan_md: Option<String> = None;
    let mut script_js: Option<String> = None;

    for block in &blocks {
        let lang = block.lang.to_ascii_lowercase();
        if matches!(lang.as_str(), "markdown" | "md" | "plan")
            || (lang.is_empty() && block.body.trim_start().starts_with("---"))
        {
            if plan_md.is_none() && block.body.trim_start().starts_with("---") {
                plan_md = Some(block.body.trim().to_owned());
            }
        } else if matches!(lang.as_str(), "js" | "javascript" | "mjs") && script_js.is_none() {
            script_js = Some(block.body.trim().to_owned());
        }
    }

    if plan_md.is_none() {
        let trimmed = response.trim_start();
        if trimmed.starts_with("---") {
            let cut = trimmed
                .find("\n```js")
                .or_else(|| trimmed.find("\n```javascript"))
                .unwrap_or(trimmed.len());
            plan_md = Some(trimmed[..cut].trim().to_owned());
        }
    }

    let plan_md = plan_md.ok_or_else(|| {
        anyhow::anyhow!("Coordinator reply did not include a plan document starting with `---`")
    })?;
    let script_js = script_js.ok_or_else(|| {
        anyhow::anyhow!("Coordinator reply did not include a ```js plan script block")
    })?;
    Ok((plan_md, script_js))
}

struct FencedBlock {
    lang: String,
    body: String,
}

fn parse_fenced_blocks(text: &str) -> Vec<FencedBlock> {
    let mut blocks = Vec::new();
    let mut current: Option<(String, String, usize)> = None;

    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some((ref lang, ref mut body, fence_len)) = current {
            let ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
            if ticks >= fence_len && trimmed[ticks..].trim().is_empty() {
                let finished_lang = lang.clone();
                let finished_body = std::mem::take(body);
                blocks.push(FencedBlock {
                    lang: finished_lang,
                    body: finished_body,
                });
                current = None;
            } else {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(line);
            }
        } else {
            let ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
            if ticks >= 3 {
                let lang = trimmed[ticks..]
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                current = Some((lang, String::new(), ticks));
            }
        }
    }
    blocks
}

pub(super) fn final_assistant_text(report: &crate::supervisor::AgentRunReport) -> String {
    report
        .events
        .iter()
        .rev()
        .find_map(|event| {
            (event.kind == FrameworkEventKind::AssistantText)
                .then(|| event.message.clone())
                .flatten()
        })
        .unwrap_or_default()
}

async fn summarize_conversation(runner: &FrameworkRunner, session_id: &str) -> String {
    let Ok((history, _)) = runner.session_replay(session_id).await else {
        return String::new();
    };
    let mut out = String::new();
    for message in history {
        let role = match message.role {
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::System | Role::Tool => continue,
        };
        let text = message.content.as_text();
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let _ = writeln!(out, "{role}: {text}");
    }
    out
}

/// Names taken in the plans folder, by either file of a plan. Only valid
/// names count: they are shown to the coordinator, and a file name from a
/// pulled branch must not carry text into its instructions.
pub(super) fn list_existing_slugs(workspace: &Path) -> HashSet<String> {
    let dir = workspace.join(PLANS_DIR);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashSet::new();
    };
    entries
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("md" | "js")
            )
            .then(|| path.file_stem()?.to_str().map(str::to_owned))
            .flatten()
        })
        .filter(|slug| is_valid_slug(slug))
        .collect()
}

/// The plans folder, made if needed, and only where it stays inside the
/// workspace: a committed symlink at `.agenkitty` or its `plans` folder is
/// refused rather than followed.
pub(super) fn plans_dir_inside(workspace: &Path) -> Result<PathBuf> {
    let dir = workspace.join(PLANS_DIR);
    let mut step = workspace.to_path_buf();
    for part in Path::new(PLANS_DIR).components() {
        step.push(part);
        if std::fs::symlink_metadata(&step).is_ok_and(|meta| meta.file_type().is_symlink()) {
            bail!(
                "{} is a symbolic link; plans are only written inside the workspace",
                step.display()
            );
        }
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("Could not create {}", dir.display()))?;
    let root = std::fs::canonicalize(workspace)
        .with_context(|| format!("Could not resolve {}", workspace.display()))?;
    let resolved = std::fs::canonicalize(&dir)
        .with_context(|| format!("Could not resolve {}", dir.display()))?;
    ensure!(
        resolved.starts_with(&root),
        "{} resolves outside the workspace",
        dir.display()
    );
    Ok(resolved)
}

/// Write a file that must not exist yet. A symlink in its place fails too.
pub(super) fn write_new(path: &Path, contents: &str) -> Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("Could not create {}", path.display()))?;
    file.write_all(contents.as_bytes())
        .with_context(|| format!("Could not write {}", path.display()))
}

pub(super) fn unique_slug(base: &str, existing: &HashSet<String>) -> String {
    if !existing.contains(base) {
        return base.to_owned();
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn build_coordinator_system(
    runner: &FrameworkRunner,
    request: &DraftRequest,
    existing_slugs: &HashSet<String>,
) -> String {
    let skill_body = runner
        .skill_runtime()
        .catalog()
        .body("plan", None)
        .map(|loaded| loaded.body)
        .unwrap_or_else(|_| DEFAULT_PLAN_SKILL.to_owned());

    let effort_name = effort_label(request.effort);
    let mut system = String::new();
    let _ = writeln!(system, "{skill_body}");
    let _ = writeln!(system);
    let _ = writeln!(system, "## Session context for this draft");
    let _ = writeln!(system, "- Coordinator model: `{}`", request.model);
    let _ = writeln!(system, "- Coordinator effort: `{effort_name}`");
    if !request.available_models.is_empty() {
        let _ = writeln!(
            system,
            "- Available models in this session. The coordinator and every task use one of \
             these, written exactly as here; a name not on this list can't run:"
        );
        let registry = runner.model_registry();
        for model in &request.available_models {
            let meta = registry.lookup(&ModelRef::new(model.as_str()));
            let ctx = meta
                .as_ref()
                .and_then(|info| info.context_window)
                .map(|window| format!(", context {window}"))
                .unwrap_or_default();
            // The skill asks for a cost estimate against the plan's budget.
            let price = meta
                .as_ref()
                .and_then(|info| info.pricing.as_ref())
                .and_then(|pricing| pricing.tiers.first())
                .and_then(|tier| tier.input.zip(tier.output))
                .map(|(input, output)| {
                    format!(", ${input} input and ${output} output per million tokens")
                })
                .unwrap_or_default();
            let _ = writeln!(system, "  - `{model}`{ctx}{price}");
        }
    }
    system.push_str(&super::planning::machine_lines(runner.machines_file()));
    if !existing_slugs.is_empty() {
        let mut slugs: Vec<_> = existing_slugs.iter().map(String::as_str).collect();
        slugs.sort_unstable();
        let _ = writeln!(
            system,
            "- Existing plan slugs (pick a distinct slug): {}",
            slugs.join(", ")
        );
    }
    let _ = writeln!(system);
    let _ = writeln!(system, "## Required output format");
    let _ = writeln!(
        system,
        "Reply with two fenced code blocks and no extra files written by tools:\n\
         1. A ```markdown block containing the full valid plan document (front matter starting on line 1 with `---`, `state: planning`, `# Title`, `## Goal`, `## Tasks`, and optional `## Open questions`, `## Decisions`, `## Progress`).\n\
         2. A ```js block containing the plan script using `await group(...)`, `task(...)`, and `await check(...)`."
    );
    system
}

fn build_coordinator_prompt(prompt: &str, conversation: &str) -> String {
    if conversation.trim().is_empty() {
        format!("Draft a plan for this request:\n\n{prompt}")
    } else {
        format!("Conversation context:\n{conversation}\nDraft a plan for this request:\n\n{prompt}")
    }
}

fn effort_label(effort: ThinkingLevel) -> &'static str {
    match effort {
        ThinkingLevel::Off => "off",
        ThinkingLevel::Minimal => "minimal",
        ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High => "high",
        ThinkingLevel::ExtraHigh => "xhigh",
        ThinkingLevel::Max => "max",
    }
}
