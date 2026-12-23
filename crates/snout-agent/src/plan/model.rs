use std::fmt;

use serde::{Deserialize, Serialize};

/// Repository-relative directory holding plan documents and scripts.
pub const PLANS_DIR: &str = ".agenkitty/plans";

/// ACP extension method for drafting a plan through the session's agent loop.
pub const PLAN_DRAFT_REQUEST: &str = "_snout/plan/draft";

/// ACP extension notification for a plan draft's state: drafting, drafted or
/// failed. A draft runs apart from the session that asked for it, so its
/// outcome arrives here rather than as the answer to its request.
pub const PLAN_DRAFT_STATUS_EVENT: &str = "_snout/plan/draft_status";

/// ACP extension method to run a failed plan draft again.
pub const PLAN_DRAFT_RETRY_REQUEST: &str = "_snout/plan/draft_retry";

/// ACP extension method to let go of a failed plan draft.
pub const PLAN_DRAFT_DISMISS_REQUEST: &str = "_snout/plan/draft_dismiss";

/// ACP extension method to start a plan, or carry on a paused or stopped one.
pub const PLAN_RUN_REQUEST: &str = "_snout/plan/run";

/// ACP extension method to put a session into planning or take it out:
/// `sessionId` and `on`. The answer gives `planning` and `draft`, the name of
/// the session's draft when it has one (RFC-123).
pub const PLAN_PLANNING_REQUEST: &str = "_snout/plan/planning";

/// A planning session, in its open result's `_meta`: `{"draft": <slug or
/// null>}`, absent when the session isn't planning.
pub const PLAN_PLANNING_META: &str = "snout/planning";

/// ACP extension method to kick off the goal of a session's draft:
/// `sessionId`, and `slug` for a draft other than its newest. A draft of one
/// task becomes the session's goal (`mode: "here"`, with the task's `brief`);
/// a larger one starts as a plan that carries the goal (`mode: "plan"`).
pub const PLAN_START_REQUEST: &str = "_snout/plan/start";

/// The tool a planning session writes its draft with.
pub const PLAN_WRITE_TOOL: &str = "plan.write";

/// The tool that hands the session's goal to a plan when it needs more than
/// one agent (RFC-123 flow 2).
pub const GOAL_PLAN_TOOL: &str = "goal.plan";

/// A plan started without a request: a goal handed to a plan whose draft
/// fits the `[plan]` defaults. Its params are what `_snout/plan/start`
/// answers, with `sessionId`.
pub const PLAN_STARTED_EVENT: &str = "_snout/plan/started";

/// ACP extension method to answer a running plan's card with a choice.
pub const PLAN_RUN_ANSWER_REQUEST: &str = "_snout/plan/run_answer";

/// ACP extension method to pause a running plan, or resume a paused one.
pub const PLAN_RUN_PAUSE_REQUEST: &str = "_snout/plan/run_pause";

/// ACP extension method to read the transcript of one of a running plan's
/// agents, as the frames loading its thread would replay.
pub const PLAN_RUN_TRANSCRIPT_REQUEST: &str = "_snout/plan/run_transcript";

/// ACP extension method asking whether a plan is trusted to run as it
/// stands: Snout drafted it here, or the person started it after reading it.
pub const PLAN_TRUST_REQUEST: &str = "_snout/plan/trust";

/// ACP extension method to stop a running plan now: its agents stop where
/// they are, and the plan can carry on later.
pub const PLAN_RUN_STOP_REQUEST: &str = "_snout/plan/run_stop";

/// ACP extension method to have a moved task wait for the machine its
/// script names, or a waiting one run where it can: `sessionId`, `slug` and `task`.
pub const PLAN_RUN_SEND_BACK_REQUEST: &str = "_snout/plan/run_send_back";
/// Has the coordinator draft one more task for a plan, in the person's words.
pub const PLAN_RUN_ADD_TASK_REQUEST: &str = "_snout/plan/run_add_task";

/// ACP extension method to delete a plan that isn't running: its files and
/// worktrees go, and its branches stay where they hold work.
pub const PLAN_DELETE_REQUEST: &str = "_snout/plan/delete";

/// The JSON-RPC error code of a start refused because the plan came from
/// elsewhere. Starting it again with `"trust": true` trusts it.
pub const PLAN_UNTRUSTED_ERROR: i32 = -32011;

/// ACP extension notification carrying a plan run's whole state.
pub const PLAN_RUN_STATUS_EVENT: &str = "_snout/plan/run_status";

/// Return the repository-relative path of a plan's Markdown document.
pub fn plan_markdown_rel_path(slug: &str) -> String {
    format!("{PLANS_DIR}/{slug}.md")
}

/// Return the repository-relative path of a plan's script.
pub fn plan_script_rel_path(slug: &str) -> String {
    format!("{PLANS_DIR}/{slug}.js")
}

/// Derive a URL/filename-safe slug from a human title.
pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "plan".to_owned()
    } else {
        slug
    }
}

/// Check whether `slug` is a valid plan slug: lowercase ASCII letters, digits,
/// `-`, and `_`, starting with an alphanumeric character and containing no path
/// separators.
pub fn is_valid_slug(slug: &str) -> bool {
    let mut chars = slug.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '_'))
}

/// Lifecycle state stored in a plan's front matter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlanState {
    Planning,
    Running,
    Paused,
    Done,
    Stopped,
}

impl PlanState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planning => "planning",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Stopped => "stopped",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "planning" => Some(Self::Planning),
            "running" => Some(Self::Running),
            "paused" => Some(Self::Paused),
            "done" => Some(Self::Done),
            "stopped" => Some(Self::Stopped),
            _ => None,
        }
    }
}

impl fmt::Display for PlanState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Reasoning effort level for coordinator or worker tasks, ordered from lowest
/// to highest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlanEffort {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    #[serde(rename = "xhigh")]
    ExtraHigh,
    Max,
}

impl PlanEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::ExtraHigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// One level up, but never past `ceiling`: a task that failed runs
    /// again with more thought, within the plan's limit.
    pub fn raised(self, ceiling: Self) -> Self {
        let next = match self {
            Self::Off => Self::Minimal,
            Self::Minimal => Self::Low,
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::ExtraHigh,
            Self::ExtraHigh | Self::Max => Self::Max,
        };
        next.min(ceiling).max(self)
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::ExtraHigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }
}

impl fmt::Display for PlanEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which questions the coordinator may answer on its own during a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AnswersPolicy {
    All,
    NotCritical,
    None,
}

impl AnswersPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::NotCritical => "not-critical",
            Self::None => "none",
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::NotCritical => "not critical",
            Self::None => "none",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "all" => Some(Self::All),
            "not-critical" => Some(Self::NotCritical),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

impl fmt::Display for AnswersPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Coordinator model and effort stored in the plan front matter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordinatorSpec {
    pub model: String,
    pub effort: PlanEffort,
}

/// Allowed worker models and maximum effort stored in the plan front matter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkersSpec {
    pub models: Vec<String>,
    pub effort: PlanEffort,
}

/// Front-matter metadata and limits for a plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanFrontMatter {
    pub plan: String,
    pub state: PlanState,
    pub coordinator: CoordinatorSpec,
    pub workers: WorkersSpec,
    pub at_once: usize,
    pub answers: AnswersPolicy,
    pub budget: Option<f64>,
    pub machines: Vec<String>,
    pub branch: Option<String>,
    pub base: Option<String>,
    /// The session the plan belongs to. A plan without one, such as one
    /// written by hand, belongs to whichever session starts it.
    pub session: Option<String>,
}

/// Completion mark of a single task line (`[ ]`, `[x]`, `[-]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskStatus {
    Pending,
    Taken,
    Dropped,
}

impl TaskStatus {
    pub fn mark(self) -> char {
        match self {
            Self::Pending => ' ',
            Self::Taken => 'x',
            Self::Dropped => '-',
        }
    }

    pub fn from_mark(ch: char) -> Option<Self> {
        match ch {
            ' ' => Some(Self::Pending),
            'x' => Some(Self::Taken),
            '-' => Some(Self::Dropped),
            _ => None,
        }
    }
}

/// One task inside a plan group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanTask {
    pub number: u32,
    pub status: TaskStatus,
    pub title: String,
    pub brief: Vec<String>,
}

/// The command of a brief's `Eval:` line, when `line` is one. Backquotes
/// around the whole command aren't part of it.
#[must_use]
pub fn eval_in(line: &str) -> Option<&str> {
    let command = line.trim().strip_prefix("Eval:")?.trim();
    Some(
        command
            .strip_prefix('`')
            .and_then(|command| command.strip_suffix('`'))
            .filter(|command| !command.contains('`'))
            .map_or(command, str::trim),
    )
}

impl PlanTask {
    /// The commands that must pass on the task's own commit before it
    /// counts as finished: its brief's `Eval:` lines, in order.
    #[must_use]
    pub fn evals(&self) -> Vec<String> {
        self.brief
            .iter()
            .filter_map(|line| eval_in(line))
            .map(str::to_owned)
            .collect()
    }

    /// How to tell the task is done: its brief from "Done when" on, which
    /// its worker's turn works toward until it holds.
    pub fn done_when(&self) -> Option<String> {
        let brief: Vec<_> = self
            .brief
            .iter()
            .map(String::as_str)
            .filter(|line| eval_in(line).is_none())
            .collect();
        let brief = brief.join(" ");
        let at = brief.rfind("Done when")?;
        let goal = brief[at..].trim();
        (goal.len() > "Done when".len()).then(|| goal.to_owned())
    }
}

/// A group of tasks that run concurrently and finish before the next group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanGroup {
    pub letter: char,
    pub starts_when: String,
    pub tasks: Vec<PlanTask>,
}

/// One numbered choice for an open question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionChoice {
    pub number: u32,
    pub text: String,
}

/// An open question to resolve before starting the plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenQuestion {
    pub number: u32,
    pub question: String,
    pub choices: Vec<QuestionChoice>,
}

/// A recorded decision in `## Decisions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub time: Option<String>,
    pub author: Option<String>,
    pub text: String,
}

/// Leading verb of a progress note in `## Progress`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProgressKind {
    Started,
    Taken,
    Learned,
    /// The person had a task added.
    Added,
    Asked,
    Moved,
    Failed,
    /// The plan's goal was checked against its branch.
    Checked,
    Done,
}

impl ProgressKind {
    pub const ALL: [Self; 9] = [
        Self::Started,
        Self::Taken,
        Self::Learned,
        Self::Added,
        Self::Asked,
        Self::Moved,
        Self::Failed,
        Self::Checked,
        Self::Done,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "Started",
            Self::Taken => "Taken",
            Self::Learned => "Learned",
            Self::Added => "Added",
            Self::Asked => "Asked",
            Self::Moved => "Moved",
            Self::Failed => "Failed",
            Self::Checked => "Checked",
            Self::Done => "Done",
        }
    }
}

/// Between a note's headline and what stands to its right, such as the
/// model and effort a task runs on.
pub const NOTE_META: &str = " — ";

/// A single bullet in `## Progress`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressNote {
    pub time: Option<String>,
    pub kind: ProgressKind,
    /// Raw text after the verb (preserving leading `:` or space for round-trip).
    pub rest: String,
    /// The reasons under the note: its indented lines, without the indent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body: Vec<String>,
}

impl ProgressNote {
    /// The note's line after its verb, without the `:` and what stands
    /// to its right.
    fn line(&self) -> &str {
        self.rest.trim_start_matches(':').trim()
    }

    /// What happened, in a few words, such as "task 2 runs again". A note
    /// written as one long line, with no reasons under it, keeps what comes
    /// before its first `: ` as the headline.
    pub fn headline(&self) -> &str {
        let line = self.line();
        let line = line.split_once(NOTE_META).map_or(line, |(head, _)| head);
        if self.body.is_empty()
            && let Some((head, _)) = line.split_once(": ")
        {
            return head.trim();
        }
        line.trim().trim_end_matches('.')
    }

    /// What stands to the right of the headline, such as the model and
    /// effort, or a commit.
    pub fn meta(&self) -> Option<&str> {
        self.line()
            .split_once(NOTE_META)
            .map(|(_, meta)| meta.trim())
            .filter(|meta| !meta.is_empty())
    }

    /// Why, as the coordinator or Snout wrote it: the lines under the note, or
    /// for a note written as one long line, what comes after its first `: `.
    pub fn reasons(&self) -> String {
        if !self.body.is_empty() {
            return self.body.join("\n");
        }
        let line = self.line();
        let line = line.split_once(NOTE_META).map_or(line, |(head, _)| head);
        line.split_once(": ")
            .map(|(_, reasons)| reasons.trim().to_owned())
            .unwrap_or_default()
    }
}

/// A parsed plan Markdown document (`.agenkitty/plans/<slug>.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub front_matter: PlanFrontMatter,
    pub title: String,
    pub goal: String,
    pub groups: Vec<PlanGroup>,
    pub open_questions: Vec<OpenQuestion>,
    pub decisions: Vec<Decision>,
    pub progress: Vec<ProgressNote>,
}

impl Plan {
    pub fn task_count(&self) -> usize {
        self.groups.iter().map(|group| group.tasks.len()).sum()
    }

    pub fn group_count(&self) -> usize {
        self.groups.len()
    }

    /// Answer an open question by selecting `choice_number` (1-based).
    /// Removes the question from `open_questions`, renumbers any remaining
    /// questions sequentially, and appends a decision line.
    pub fn answer_open_question(
        &mut self,
        question_index: usize,
        choice_number: u32,
        time: Option<&str>,
        author: &str,
    ) -> Result<String, &'static str> {
        let Some(question) = self.open_questions.get(question_index) else {
            return Err("No open question at that index");
        };
        let Some(choice) = question
            .choices
            .iter()
            .find(|choice| choice.number == choice_number)
        else {
            return Err("No choice with that number");
        };
        let choice_text = choice.text.clone();
        let question_text = question.question.clone();
        self.open_questions.remove(question_index);
        for (idx, remaining) in self.open_questions.iter_mut().enumerate() {
            remaining.number = (idx + 1) as u32;
        }
        let decision_text = format!("{question_text} -> {choice_text}");
        self.decisions.push(Decision {
            time: time.map(str::to_owned),
            author: Some(author.to_owned()),
            text: decision_text.clone(),
        });
        Ok(decision_text)
    }
}

/// Strict parse error pointing to a 1-based line number in the plan file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanParseError {
    pub line: usize,
    pub message: String,
}

impl PlanParseError {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for PlanParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for PlanParseError {}
