//! Plan file types, strict parser, and canonical printer (RFC-122).

mod answer;
mod edit;
mod model;
mod parse;
mod print;
mod run_status;
#[cfg(test)]
mod tests;

pub use answer::answer_question_in_text;
pub use edit::{
    add_decision_in_text, add_progress_in_text, add_task_in_text, clear_field_in_text,
    set_field_in_text, set_front_matter_in_text, set_task_mark_in_text,
};
pub use model::{
    AnswersPolicy, CoordinatorSpec, Decision, GOAL_PLAN_TOOL, NOTE_META, OpenQuestion,
    PLAN_DELETE_REQUEST, PLAN_DRAFT_DISMISS_REQUEST, PLAN_DRAFT_REQUEST, PLAN_DRAFT_RETRY_REQUEST,
    PLAN_DRAFT_STATUS_EVENT, PLAN_PLANNING_META, PLAN_PLANNING_REQUEST, PLAN_RUN_ADD_TASK_REQUEST,
    PLAN_RUN_ANSWER_REQUEST, PLAN_RUN_PAUSE_REQUEST, PLAN_RUN_REQUEST, PLAN_RUN_SEND_BACK_REQUEST,
    PLAN_RUN_STATUS_EVENT, PLAN_RUN_STOP_REQUEST, PLAN_RUN_TRANSCRIPT_REQUEST, PLAN_START_REQUEST,
    PLAN_STARTED_EVENT, PLAN_TRUST_REQUEST, PLAN_UNTRUSTED_ERROR, PLAN_WRITE_TOOL, PLANS_DIR, Plan,
    PlanEffort, PlanFrontMatter, PlanGroup, PlanParseError, PlanState, PlanTask, ProgressKind,
    ProgressNote, QuestionChoice, TaskStatus, WorkersSpec, eval_in, is_valid_slug,
    plan_markdown_rel_path, plan_script_rel_path, slugify,
};
pub use parse::parse;
pub use print::{print, print_front_matter};
pub use run_status::{
    AddingTask, CheckRunState, EvalNow, EvalResult, EvalTry, Moved, PlanRunStatus, RunCard,
    RunCost, RunEval, RunMachine, RunState, RunStep, RunTask, TaskDraft, TaskMark, TaskRunState,
    dollars,
};
