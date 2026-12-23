//! The ACP side of plan drafts: starting one, telling clients how drafts go,
//! carrying on unfinished ones when a session opens, and retrying or letting
//! go of failed ones.

use agenkitty_core::plan::PLAN_DRAFT_STATUS_EVENT;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::args::SessionOptions;
use crate::plan::{DraftRecord, DraftRequest, DraftStore, draft_thread, now_ms, valid_id};
use crate::supervisor::FrameworkRunner;
use crate::tools::session::redact_text;

use super::rpc::{error, success};

/// A saved draft to run once its request is answered, so the client knows
/// the draft before it hears how it goes.
pub(super) struct DraftStart {
    runner: FrameworkRunner,
    store: DraftStore,
    id: String,
}

/// Make the draft's thread, save the draft and mark its start in the log of
/// the session that asked. The answer names the draft; the draft itself
/// runs once [`launch`] is called.
pub(super) fn start(
    options: &SessionOptions,
    runner: FrameworkRunner,
    request: DraftRequest,
    id: Value,
) -> BoxFuture<'static, (Value, Option<DraftStart>)> {
    let store = options.plan_draft_store(&request.workspace);
    Box::pin(async move {
        let thread = match draft_thread(&runner, &request).await {
            Ok(thread) => thread,
            Err(err) => return (error(id, -32010, &redact_text(&format!("{err:#}"))), None),
        };
        let record = DraftRecord {
            id: thread,
            request,
            started_at_ms: now_ms(),
            error: None,
        };
        if let Err(err) = store.save(&record) {
            return (error(id, -32010, &redact_text(&format!("{err:#}"))), None);
        }
        if let Some(parent) = record.request.session_id.as_deref() {
            // The draft runs without this mark; the session just won't show it.
            let _ = runner
                .append_session_event(parent, record.started_event())
                .await;
        }
        let response = success(id, record.status());
        let start = DraftStart {
            runner,
            store,
            id: record.id,
        };
        (response, Some(start))
    })
}

/// Run a draft that [`start`] saved.
pub(super) fn launch(options: &SessionOptions, start: DraftStart) {
    options
        .plan_drafts()
        .run(start.runner, start.store, &start.id, false);
}

/// The notification that tells a client a draft's state.
pub(super) fn status_frame(status: Value) -> Value {
    json!({"jsonrpc":"2.0","method":PLAN_DRAFT_STATUS_EVENT,"params":status})
}

/// Carry on the workspace's unfinished drafts that nothing runs, now that
/// a session in it is open. Returns the state of `session`'s drafts that
/// didn't start here, such as failed ones, for its client: one that starts
/// is heard from like any running draft.
pub(super) fn resume(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    session: &str,
) -> Vec<Value> {
    let Some(workspace) = runner.session_workspace() else {
        return Vec::new();
    };
    let store = options.plan_draft_store(workspace);
    let drafts = options.plan_drafts();
    let mut frames = Vec::new();
    for record in store.list() {
        if record.error.is_none()
            && drafts
                .run(runner.clone(), store.clone(), &record.id, false)
                .is_some()
        {
            continue;
        }
        if record.request.session_id.as_deref() == Some(session) {
            frames.push(status_frame(record.status()));
        }
    }
    frames
}

/// Run a failed draft again, on the thread that holds its earlier work.
pub(super) fn retry(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    id: Value,
    params: &Value,
) -> Value {
    let Some(draft) = params["draftId"].as_str().filter(|draft| valid_id(draft)) else {
        return error(id, -32602, "A plan draft ID is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Plan drafting requires an open workspace");
    };
    let drafts = options.plan_drafts();
    if drafts.is_running(draft) {
        return error(id, -32010, "The plan is still being drafted");
    }
    let store = options.plan_draft_store(workspace);
    match drafts.run(runner.clone(), store, draft, true) {
        Some(record) => success(id, record.status()),
        None => error(id, -32010, "That plan draft can't run now"),
    }
}

/// Let go of a draft that isn't running.
pub(super) fn dismiss(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    id: Value,
    params: &Value,
) -> Value {
    let Some(draft) = params["draftId"].as_str().filter(|draft| valid_id(draft)) else {
        return error(id, -32602, "A plan draft ID is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Plan drafting requires an open workspace");
    };
    if options.plan_drafts().is_running(draft) {
        return error(id, -32010, "The plan is still being drafted");
    }
    match options
        .plan_drafts()
        .dismiss(&options.plan_draft_store(workspace), draft)
    {
        Ok(true) => success(id, json!({"draftId":draft})),
        Ok(false) => error(id, -32010, "The plan is being drafted in another Snout"),
        Err(_) => error(id, -32010, "Could not remove the plan draft"),
    }
}
