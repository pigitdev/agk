//! Planning in the session (RFC-123): the agent reads and changes nothing,
//! and drafts one goal and its tasks with `plan.write`. Every message
//! revises the draft, until the person starts it or leaves planning.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use agenkitty_core::plan::{
    PLAN_WRITE_TOOL, PLANS_DIR, Plan, PlanState, is_valid_slug, parse, print, set_field_in_text,
    slugify,
};
use agenkitty_core::policy::ToolMode;
use agenkitty_core::{PolicyEvaluator, ToolProfile, body_looks_like_secret};
use agk::prelude::ModelRef;
use anyhow::{Context, Result, anyhow, ensure};

use super::draft::{
    DEFAULT_PLAN_SKILL, list_existing_slugs, plans_dir_inside, unique_slug, write_new,
};
use crate::supervisor::FrameworkRunner;

/// What `plan.write` wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Written {
    pub slug: String,
    pub title: String,
    pub tasks: usize,
    pub groups: usize,
    pub questions: usize,
    /// It replaced the session's draft rather than starting one.
    pub revised: bool,
}

/// Check that a draft reads and its script runs as written, before
/// anything is written.
pub(crate) async fn check_draft(markdown: &str, script: &str) -> Result<Plan> {
    let plan = parse(markdown).map_err(|error| anyhow!("The plan doesn't read: {error}"))?;
    ensure!(!script.trim().is_empty(), "The script is empty");
    ensure!(
        !body_looks_like_secret(markdown.as_bytes()) && !body_looks_like_secret(script.as_bytes()),
        "A plan never holds credentials or key material"
    );
    // The account's models are checked when the plan starts.
    super::run::check_runnable(&plan, script, &[], Arc::new(AtomicBool::new(false))).await?;
    Ok(plan)
}

/// Write `plan` and `script` as the draft of the session `session`. A plan
/// whose name is a draft of this session's replaces it; any other name that
/// is taken gets a new one, so nothing else is ever written over.
pub(crate) fn write_draft(
    workspace: &Path,
    session: &str,
    mut plan: Plan,
    script: &str,
) -> Result<Written> {
    let base = if is_valid_slug(&plan.front_matter.plan) {
        plan.front_matter.plan.clone()
    } else {
        slugify(&plan.title)
    };
    let revised = draft_of(workspace, &base, session).is_some();
    let slug = if revised {
        base
    } else {
        unique_slug(&base, &list_existing_slugs(workspace))
    };
    // Nothing runs while planning, and the draft is this session's.
    plan.front_matter.plan.clone_from(&slug);
    plan.front_matter.state = PlanState::Planning;
    plan.front_matter.session = Some(session.to_owned());
    let printed = print(&plan);
    let plan = parse(&printed).context("The printed plan doesn't read")?;
    let script = if script.ends_with('\n') {
        script.to_owned()
    } else {
        format!("{script}\n")
    };

    let dir = plans_dir_inside(workspace)?;
    let markdown_path = dir.join(format!("{slug}.md"));
    let script_path = dir.join(format!("{slug}.js"));
    if revised {
        replace(&markdown_path, &printed)?;
        replace(&script_path, &script)?;
    } else {
        write_new(&markdown_path, &printed)?;
        if let Err(error) = write_new(&script_path, &script) {
            let _ = std::fs::remove_file(&markdown_path);
            return Err(error);
        }
    }
    Ok(Written {
        slug,
        title: plan.title.clone(),
        tasks: plan.groups.iter().map(|group| group.tasks.len()).sum(),
        groups: plan.groups.len(),
        questions: plan.open_questions.len(),
        revised,
    })
}

/// Write over a draft through a file beside it, so a reader never sees half
/// of it. A symlink in its place is replaced, not followed.
pub(super) fn replace(path: &Path, contents: &str) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("A plan file needs a name")?;
    let beside = path.with_file_name(format!(".{name}.writing"));
    let _ = std::fs::remove_file(&beside);
    write_new(&beside, contents)?;
    std::fs::rename(&beside, path).with_context(|| format!("Could not write {}", path.display()))
}

/// The plan `slug` when it is a draft of the session `session`.
fn draft_of(workspace: &Path, slug: &str, session: &str) -> Option<Plan> {
    let path = workspace.join(PLANS_DIR).join(format!("{slug}.md"));
    if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return None;
    }
    let plan = parse(&std::fs::read_to_string(path).ok()?).ok()?;
    (plan.front_matter.state == PlanState::Planning
        && plan.front_matter.session.as_deref() == Some(session))
    .then_some(plan)
}

/// Make the draft `slug` the one the session `session` plans on, whichever
/// session drafted it. A trusted draft stays trusted, and one that isn't
/// doesn't become so.
pub(crate) fn adopt_draft(
    workspace: &Path,
    slug: &str,
    session: &str,
    trust: Option<&super::PlanTrust>,
) -> Result<()> {
    ensure!(is_valid_slug(slug), "A plan name is required");
    let path = plans_dir_inside(workspace)?.join(format!("{slug}.md"));
    ensure!(
        !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()),
        "{} is a symbolic link",
        path.display()
    );
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("Could not read {}", path.display()))?;
    let plan = parse(&text).map_err(|error| anyhow!("The plan doesn't read: {error}"))?;
    ensure!(
        plan.front_matter.state == PlanState::Planning,
        "Only a plan that hasn't started can go back to planning"
    );
    let trusted = trust.filter(|trust| trust.is_trusted(workspace, slug).unwrap_or(false));
    let edited = set_field_in_text(&text, "session", session).map_err(anyhow::Error::msg)?;
    // Written even when nothing changes: the session's draft is its newest.
    replace(&path, &edited)?;
    match trusted {
        Some(trust) => trust.trust(workspace, slug),
        None => Ok(()),
    }
}

/// The session's newest draft, by its name.
pub(crate) fn session_draft(workspace: &Path, session: &str) -> Option<(String, Plan)> {
    let entries = std::fs::read_dir(workspace.join(PLANS_DIR)).ok()?;
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let slug = name.to_str()?.strip_suffix(".md")?.to_owned();
            let changed = entry.metadata().ok()?.modified().ok()?;
            Some((slug, changed))
        })
        .filter(|(slug, _)| is_valid_slug(slug))
        .filter_map(|(slug, changed)| {
            let plan = draft_of(workspace, &slug, session)?;
            Some((changed, slug, plan))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, slug, plan)| (slug, plan))
}

/// The tools of a planning turn: the session's tools that only read, the
/// workspace's read tools, and `plan.write`.
pub(crate) fn planning_tools(session_tools: &[String], policy: &PolicyEvaluator) -> Vec<String> {
    let mut ids: Vec<String> = session_tools.to_vec();
    for id in crate::tools::default_fs_read_only_tool_ids() {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut ids = crate::settings::profile_tools(&ids, ToolProfile::ReadOnly, policy);
    if policy
        .spec(PLAN_WRITE_TOOL)
        .is_some_and(|spec| policy.effective_mode(spec) != ToolMode::Deny)
    {
        ids.push(PLAN_WRITE_TOOL.to_owned());
    }
    ids
}

/// The person's machines a plan may use, for whoever writes the plan.
pub(super) fn machine_lines(registry: Option<&Path>) -> String {
    let machines = registry.map(crate::machines::load_registry);
    let machines = match machines {
        Some(Ok(machines)) => machines,
        Some(Err(error)) => {
            tracing::warn!(%error, "could not read the machines for planning");
            return String::new();
        }
        None => return String::new(),
    };
    let mut lines = String::new();
    for machine in machines
        .iter()
        .filter(|machine| machine.use_for.allows(agenkitty_core::WorkKind::Build))
    {
        let _ = writeln!(
            lines,
            "  - `{}`, takes work: {}",
            machine.name,
            machine.when.label()
        );
    }
    if lines.is_empty() {
        return lines;
    }
    format!(
        "- The person's machines. A task or check with `{{ on: \"<name>\" }}` runs its builds \
         and tests there, for heavy ones or ones this computer can't run; the rest stays \
         here. A plan that uses one lists it in `machines`, with `here` beside it so work \
         can come back when the machine is busy or gone:\n{lines}"
    )
}

/// What a planning turn is told, ahead of the session's own instructions.
pub(crate) fn planning_system(
    runner: &FrameworkRunner,
    workspace: &Path,
    session: &str,
    models: &[String],
    machines: Option<&Path>,
    system: &str,
) -> String {
    let skill = runner
        .skill_runtime()
        .catalog()
        .body("plan", None)
        .map(|loaded| loaded.body)
        .unwrap_or_else(|_| DEFAULT_PLAN_SKILL.to_owned());
    let mut out = String::new();
    let _ = writeln!(out, "{skill}");
    let _ = writeln!(out);
    let _ = writeln!(out, "## Planning");
    let _ = writeln!(
        out,
        "The session is planning. You read the repository and change nothing: \
         `plan.write` is the only change you can make, and it writes only the draft.\n\
         - Call `plan.write` with the whole plan document and the whole script. Snout \
           checks both and answers with what is wrong, if anything; fix it and call again.\n\
         - Every message from the person revises the draft. Read it, then call \
           `plan.write` again with the whole revised plan, keeping its name.\n\
         - An answer to an open question moves it to `## Decisions`.\n\
         - After `plan.write`, reply in a sentence or two with what changed. The \
           person sees the plan itself as a card.\n\
         - Nothing runs until the person starts it. A plan of one task is worked \
           in this session; a larger one runs as a plan."
    );
    match session_draft(workspace, session) {
        Some((slug, _)) => {
            let _ = writeln!(
                out,
                "- The draft is `{PLANS_DIR}/{slug}.md`, with its script beside it. Read it \
                 before you revise it."
            );
        }
        None => {
            let mut taken: Vec<_> = list_existing_slugs(workspace).into_iter().collect();
            taken.sort_unstable();
            if !taken.is_empty() {
                let _ = writeln!(
                    out,
                    "- Names already taken, so pick another: {}",
                    taken.join(", ")
                );
            }
        }
    }
    if !models.is_empty() {
        let _ = writeln!(
            out,
            "- Models this account offers. The coordinator and every task use one of \
             these, written exactly as here:"
        );
        let registry = runner.model_registry();
        for model in models {
            let window = registry
                .lookup(&ModelRef::new(model.as_str()))
                .and_then(|info| info.context_window)
                .map(|window| format!(", context {window}"))
                .unwrap_or_default();
            let _ = writeln!(out, "  - `{model}`{window}");
        }
    }
    out.push_str(&machine_lines(machines));
    if !system.trim().is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "{system}");
    }
    out
}
