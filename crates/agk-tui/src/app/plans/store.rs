use std::path::{Path, PathBuf};
use std::time::SystemTime;

use agenkitty_core::plan::{
    PLANS_DIR, Plan, PlanParseError, PlanState, ProgressKind, answer_question_in_text, parse,
    plan_markdown_rel_path,
};
use anyhow::{Context, Result};

/// Status shown beside each plan in `/plan` (Step D1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanListStatus {
    NeedsYou,
    Failed,
    Running,
    Paused,
    NotStarted,
    Stopped,
    Done,
}

impl PlanListStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs you",
            Self::Failed => "failed",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::NotStarted => "not started",
            Self::Stopped => "stopped",
            Self::Done => "done",
        }
    }

    pub(crate) fn needs_attention(self) -> bool {
        matches!(self, Self::NeedsYou | Self::Failed)
    }

    fn attention_rank(self) -> u8 {
        match self {
            Self::NeedsYou => 0,
            Self::Failed => 1,
            _ => 2,
        }
    }
}

/// Summary counts for the conversation status line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlanCounts {
    pub total: usize,
    pub needs_you: usize,
    /// Plans with agents at work.
    pub working: usize,
}

/// One plan file discovered under `.agenkitty/plans/`.
#[derive(Clone, Debug)]
pub(crate) struct PlanEntry {
    pub slug: String,
    pub title: String,
    pub path: PathBuf,
    pub status: PlanListStatus,
    pub modified: Option<SystemTime>,
    pub content: std::result::Result<Plan, PlanParseError>,
    /// The plan's script beside it, if it has one.
    pub script: Option<String>,
}

/// Scan `<workspace>/.agenkitty/plans/*.md` and sort with plans that need the
/// user first, then the rest newest first.
pub(crate) fn scan_plans(workspace: &Path) -> Vec<PlanEntry> {
    if workspace.as_os_str().is_empty() {
        return Vec::new();
    }
    let dir = workspace.join(PLANS_DIR);
    let Ok(read_dir) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let path = item.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let Some(slug) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if let Some(entry) = load_entry_from_path(workspace, &slug, path) {
            entries.push(entry);
        }
    }
    sort_entries(&mut entries);
    entries
}

/// Plans that need the user first, then the rest newest first.
pub(crate) fn sort_entries(entries: &mut [PlanEntry]) {
    entries.sort_by(|left, right| {
        left.status
            .attention_rank()
            .cmp(&right.status.attention_rank())
            .then_with(|| right.modified.cmp(&left.modified))
            .then_with(|| left.slug.cmp(&right.slug))
    });
}

/// Load a single plan by slug from `<workspace>/.agenkitty/plans/<slug>.md`.
pub(crate) fn load_plan(workspace: &Path, slug: &str) -> Option<PlanEntry> {
    let path = workspace.join(plan_markdown_rel_path(slug));
    load_entry_from_path(workspace, slug, path)
}

/// Answer open question `question_index` in the plan file at `path`. The
/// file is read now, not from an earlier copy, and only the question's lines
/// and one decision line change. The decision carries this computer's local
/// time, as the plan skill asks.
pub(crate) fn answer_question(
    path: &Path,
    question_index: usize,
    choice_number: u32,
    author: &str,
) -> Result<()> {
    let source = std::fs::read_to_string(path)
        .with_context(|| format!("Could not read {}", path.display()))?;
    let time = chrono::Local::now().format("%H:%M").to_string();
    let edited = answer_question_in_text(&source, question_index, choice_number, &time, author)
        .map_err(anyhow::Error::msg)?;
    let dir = path.parent().context("The plan file has no folder")?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, edited.as_bytes())?;
    file.persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("Could not save {}", path.display()))?;
    Ok(())
}

fn load_entry_from_path(workspace: &Path, slug: &str, path: PathBuf) -> Option<PlanEntry> {
    let _ = workspace;
    let raw = std::fs::read_to_string(&path).ok()?;
    let modified = std::fs::metadata(&path)
        .ok()
        .and_then(|meta| meta.modified().ok());
    let content = parse(&raw);
    let script = std::fs::read_to_string(path.with_extension("js")).ok();
    let (title, status) = match &content {
        Ok(plan) => (plan.title.clone(), derive_status(plan)),
        Err(_) => (slug.to_owned(), PlanListStatus::Failed),
    };
    Some(PlanEntry {
        slug: slug.to_owned(),
        title,
        path,
        status,
        modified,
        content,
        script,
    })
}

fn derive_status(plan: &Plan) -> PlanListStatus {
    let state = plan.front_matter.state;
    if !plan.open_questions.is_empty() && !matches!(state, PlanState::Done | PlanState::Stopped) {
        return PlanListStatus::NeedsYou;
    }
    if state != PlanState::Done
        && plan
            .progress
            .last()
            .is_some_and(|note| note.kind == ProgressKind::Failed)
    {
        return PlanListStatus::Failed;
    }
    match state {
        PlanState::Planning => PlanListStatus::NotStarted,
        PlanState::Running => PlanListStatus::Running,
        PlanState::Paused => PlanListStatus::Paused,
        PlanState::Done => PlanListStatus::Done,
        PlanState::Stopped => PlanListStatus::Stopped,
    }
}
