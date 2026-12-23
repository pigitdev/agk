use std::time::Duration;

use serde_json::Value;
use snout::server::MockProvider;
use snout_agent::SessionEventKind;
use snout_core::Role;
use tokio::sync::mpsc::UnboundedReceiver;

use super::{DraftRecord, DraftStore, PlanDrafts, draft_dir, now_ms};
use crate::plan::draft::draft_thread;
use crate::plan::tests::{VALID_RESPONSE, request_in, runner_with};
use crate::supervisor::{AgentRunOptions, FrameworkRunner};

/// A session that asks for plans, in the runner's workspace.
async fn parent(runner: &FrameworkRunner) -> String {
    runner
        .create_session(&AgentRunOptions {
            agent_id: "agenkitty".to_owned(),
            model: "local/default".to_owned(),
            system: String::new(),
            prompt: String::new(),
            thread_id: None,
            max_steps_per_turn: 0,
            tool_ids: Vec::new(),
        })
        .await
        .expect("the parent session is created")
}

/// Save a draft for `parent`, as `/plan` does before it runs.
async fn saved(
    dir: &std::path::Path,
    runner: &FrameworkRunner,
    parent: &str,
) -> (DraftStore, DraftRecord) {
    let mut request = request_in(dir);
    request.session_id = Some(parent.to_owned());
    let thread = draft_thread(runner, &request)
        .await
        .expect("the draft's thread is created");
    let record = DraftRecord {
        id: thread,
        request,
        started_at_ms: now_ms(),
        error: None,
    };
    let store = DraftStore::new(draft_dir(&dir.join("sessions")));
    store.save(&record).expect("the draft is saved");
    (store, record)
}

async fn until(statuses: &mut UnboundedReceiver<Value>, state: &str) -> Vec<Value> {
    let mut heard = Vec::new();
    while let Some(status) = statuses.recv().await {
        let done = status["state"] == state;
        heard.push(status);
        if done {
            return heard;
        }
    }
    panic!("no draft reached {state}: {heard:?}");
}

#[tokio::test]
async fn a_saved_draft_writes_its_plan_and_tells_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text(VALID_RESPONSE),
    );
    let parent = parent(&runner).await;
    let (store, record) = saved(dir.path(), &runner, &parent).await;
    let thread = runner.owned_session_identity(&record.id).await.unwrap();
    assert_eq!(thread.parent_thread_id.as_deref(), Some(parent.as_str()));

    let drafts = PlanDrafts::default();
    let mut statuses = drafts.listen();
    let started = drafts.run(runner.clone(), store.clone(), &record.id, false);
    assert_eq!(started.map(|started| started.id), Some(record.id.clone()));
    let heard = until(&mut statuses, "drafted").await;
    assert_eq!(heard[0]["state"], "drafting");
    assert_eq!(heard[1]["result"]["slug"], "stacked-reviews");
    assert_eq!(heard[1]["sessionId"], parent.as_str());

    // The plan is written, so nothing is left to carry on.
    assert!(
        dir.path()
            .join(".agenkitty/plans/stacked-reviews.md")
            .exists()
    );
    assert!(store.load(&record.id).unwrap().is_none());
    assert!(store.list().is_empty());
    let (_, events) = runner.session_replay(&parent).await.unwrap();
    let finished = events
        .iter()
        .find(|event| event.kind == SessionEventKind::SubagentFinished)
        .expect("the session's log has the draft's end");
    let status = &finished.payload.as_ref().unwrap()[super::EVENT_KEY];
    assert_eq!(status["state"], "drafted");
    assert_eq!(status["result"]["title"], "Stacked reviews");
}

#[tokio::test]
async fn a_failed_draft_waits_until_it_is_retried() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text("A plan, but without any fences."),
    );
    let parent = parent(&runner).await;
    let (store, record) = saved(dir.path(), &runner, &parent).await;
    let drafts = PlanDrafts::default();
    let mut statuses = drafts.listen();
    drafts.run(runner.clone(), store.clone(), &record.id, false);
    let heard = until(&mut statuses, "failed").await;
    let reason = heard[1]["error"].as_str().unwrap();
    assert!(reason.contains("kept failing the same way"), "{reason}");
    let kept = store
        .load(&record.id)
        .unwrap()
        .expect("a failed draft is kept");
    assert_eq!(kept.error.as_deref(), Some(reason));

    // Opening a session carries on drafts that were cut off, not failed ones.
    assert!(
        drafts
            .run(runner.clone(), store.clone(), &record.id, false)
            .is_none()
    );
    let retried = drafts
        .run(runner.clone(), store.clone(), &record.id, true)
        .expect("a retry runs a failed draft");
    assert_eq!(retried.error, None);
    let heard = until(&mut statuses, "failed").await;
    assert_eq!(heard[0]["state"], "drafting");
}

#[tokio::test]
async fn a_draft_runs_once_however_many_ask() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text(VALID_RESPONSE),
    );
    let parent = parent(&runner).await;
    let (store, record) = saved(dir.path(), &runner, &parent).await;

    // Another Snout holds it.
    let held = store
        .lock(&record.id)
        .unwrap()
        .expect("nothing holds it yet");
    let drafts = PlanDrafts::default();
    assert!(
        drafts
            .run(runner.clone(), store.clone(), &record.id, false)
            .is_none()
    );
    drop(held);

    // Here, a second ask while it runs is turned away.
    let mut statuses = drafts.listen();
    // A child process another test forks holds the dropped lock until it
    // starts its program, so the first ask may have to wait for it.
    tokio::time::timeout(Duration::from_secs(60), async {
        while drafts
            .run(runner.clone(), store.clone(), &record.id, false)
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the draft runs once nothing holds it");
    assert!(
        drafts
            .run(runner.clone(), store.clone(), &record.id, false)
            .is_none()
    );
    until(&mut statuses, "drafted").await;
}

#[tokio::test]
async fn an_interrupted_draft_carries_on_its_own_thread() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text(VALID_RESPONSE),
    );
    let parent = parent(&runner).await;
    let (_, record) = saved(dir.path(), &runner, &parent).await;
    super::run_draft(runner.clone(), &record.request, &record.id)
        .await
        .unwrap();

    // The same draft runs again on its thread, as after a restart.
    let again = super::run_draft(runner.clone(), &record.request, &record.id)
        .await
        .unwrap();
    assert_eq!(again.slug, "stacked-reviews-2");
    let (history, _) = runner.session_replay(&record.id).await.unwrap();
    let asked: Vec<_> = history
        .iter()
        .filter(|message| message.role == Role::User)
        .map(|message| message.text())
        .collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[1].contains("Drafting was interrupted"), "{asked:?}");
}

#[tokio::test]
async fn a_draft_goes_and_comes_back_with_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text(VALID_RESPONSE),
    );
    let parent = parent(&runner).await;
    let (_, record) = saved(dir.path(), &runner, &parent).await;
    runner.set_session_deleted(&parent, true).await.unwrap();
    assert!(runner.owned_session_identity(&record.id).await.is_err());
    runner.set_session_deleted(&parent, false).await.unwrap();
    assert!(runner.owned_session_identity(&record.id).await.is_ok());
}
