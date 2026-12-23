//! What the resume list shows for each saved session: how many prompts it
//! has, and the first and latest of them. Sessions saved before the counts
//! were kept are read back from their transcript.

use std::path::Path;

use snout::server::session::{JsonlSessionStore, RecordKind, SessionStore, ThreadId};
use snout_agent::SessionIdentity;

/// The prompts behind one row of the resume list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Prompts {
    pub count: u32,
    pub first: Option<String>,
    pub latest: Option<String>,
}

/// The prompts of `identity`, from its saved counts or, for an older session
/// that has none, from the transcript under `threads`.
pub(super) async fn prompts(threads: &Path, identity: &SessionIdentity) -> Prompts {
    if identity.prompt_count > 0 {
        return Prompts {
            count: identity.prompt_count,
            first: identity.preview.clone(),
            latest: identity
                .latest_prompt
                .clone()
                .or_else(|| identity.preview.clone()),
        };
    }
    let mut prompts = from_transcript(threads, &identity.thread_id).await;
    prompts.first = identity.preview.clone().or(prompts.first);
    prompts
}

async fn from_transcript(threads: &Path, thread: &str) -> Prompts {
    let store = JsonlSessionStore::new(threads.to_path_buf());
    let Ok(records) = store.records(&ThreadId::new(thread)).await else {
        return Prompts::default();
    };
    let mut prompts = Prompts::default();
    for record in records
        .iter()
        .filter(|record| record.kind == RecordKind::Message && record.data["role"] == "user")
    {
        prompts.count = prompts.count.saturating_add(1);
        let text: Vec<&str> = record.data["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect();
        let preview = crate::supervisor::prompt_preview(&text.join(" "));
        if prompts.first.is_none() {
            prompts.first.clone_from(&preview);
        }
        if preview.is_some() {
            prompts.latest = preview;
        }
    }
    prompts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(thread: &str) -> SessionIdentity {
        serde_json::from_value(serde_json::json!({
            "thread_id": thread, "agent_id": "agent", "model": "qwen/glm-5.4",
            "max_steps_per_turn": 0, "capture_policy": "full",
            "transcript_store": "local_jsonl", "metadata_store": "local_jsonl",
            "created_at_ms": 1, "last_active_at_ms": 2
        }))
        .unwrap()
    }

    fn message(role: &str, text: &str) -> serde_json::Value {
        serde_json::json!({"role": role, "content": [{"type": "text", "text": text}]})
    }

    #[tokio::test]
    async fn an_older_session_is_read_back_from_its_transcript() {
        let threads = tempfile::tempdir().unwrap();
        let store = JsonlSessionStore::new(threads.path().to_path_buf());
        let thread = store
            .create_thread(None, serde_json::json!({}))
            .await
            .unwrap()
            .id;
        for (role, text) in [
            ("user", "hello"),
            ("assistant", "Hi! How can I help?"),
            (
                "user",
                "research on adding background executing for the snout",
            ),
            ("assistant", "Here is what I found."),
        ] {
            store
                .append(&thread, RecordKind::Message, message(role, text))
                .await
                .unwrap();
        }

        let prompts = prompts(threads.path(), &identity(thread.as_str())).await;

        assert_eq!(prompts.count, 2);
        assert_eq!(prompts.first.as_deref(), Some("hello"));
        assert_eq!(
            prompts.latest.as_deref(),
            Some("research on adding background executing for the snout")
        );
    }

    #[tokio::test]
    async fn a_session_where_nothing_was_asked_has_no_prompts() {
        let threads = tempfile::tempdir().unwrap();
        assert_eq!(
            prompts(threads.path(), &identity("t-empty")).await,
            Prompts::default()
        );
    }

    #[tokio::test]
    async fn saved_counts_are_used_without_reading_the_transcript() {
        let mut saved = identity("t-new");
        saved.prompt_count = 3;
        saved.preview = Some("first".to_owned());
        saved.latest_prompt = Some("third".to_owned());
        let prompts = prompts(Path::new("/nonexistent"), &saved).await;
        assert_eq!(
            prompts,
            Prompts {
                count: 3,
                first: Some("first".to_owned()),
                latest: Some("third".to_owned()),
            }
        );
    }
}
