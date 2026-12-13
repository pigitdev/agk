//! Usage across stored sessions, for the TUI's Analytics tab.
//!
//! Each workspace keeps its sessions in a store of its own; the summary reads
//! the workspace's store and every other store on the user's list, so a
//! session counts wherever it ran, `agk run` included.
//!
//! Sessions store cumulative usage snapshots. Each snapshot's difference from
//! the one before it is what that stretch of the session used, so the summary
//! adds those differences into UTC days. A session's model is its current
//! model: snapshots do not record which model produced them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use agenkitty_core::SessionEventKind;
use agenkitty_core::sessions::{SessionEvent, SessionIdentity};
use agk_core::{SessionUsage, Usage};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::sessions::{SessionHost, SessionListFilter};
use crate::tools::session::{SessionEventFilter, redact_text_to_limit};

pub(super) const USAGE_SUMMARY_REQUEST: &str = "_io.github.pigitdev.agk/usage/summary";

const DAY_MS: u64 = 86_400_000;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SummaryParams {
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub since_ms: u64,
    /// Every workspace on the user's list of session stores, instead of only
    /// the one in `cwd`.
    #[serde(default)]
    pub all_workspaces: bool,
}

/// What one session used on each UTC day of the range.
#[derive(Debug, Default, PartialEq)]
struct SessionDays {
    days: BTreeMap<u64, (Usage, Option<f64>)>,
    currency: Option<String>,
}

/// Usage for one workspace, or with `project` unset for every workspace,
/// from every store in `hosts`. Each session records the workspace it ran in,
/// so the wider scope is the same lists without that filter.
pub(super) async fn summary(
    hosts: &[SessionHost],
    project: Option<String>,
    since_ms: u64,
    now_ms: u64,
) -> agk_core::AgenkitResult<Value> {
    let mut identities = Vec::new();
    for host in hosts {
        for identity in host
            .list_identities(SessionListFilter::local(project.clone()))
            .await?
        {
            if identity.last_active_at_ms >= since_ms {
                identities.push((host, identity));
            }
        }
    }
    identities.sort_by_key(|(_, identity)| std::cmp::Reverse(identity.last_active_at_ms));
    let mut sessions = Vec::new();
    for (host, identity) in identities {
        let events = host
            .store()
            .list_events(
                &identity.thread_id,
                SessionEventFilter {
                    limit: 0,
                    kinds: vec![SessionEventKind::SessionUsage],
                    ..SessionEventFilter::default()
                },
            )
            .await?;
        let days = session_days(&events, since_ms);
        if !days.days.is_empty() {
            sessions.push(session_json(&identity, days));
        }
    }
    Ok(json!({"sessions": sessions, "today": now_ms / DAY_MS}))
}

fn snapshot(event: &SessionEvent) -> Option<SessionUsage> {
    if event.kind != SessionEventKind::SessionUsage {
        return None;
    }
    serde_json::from_value(event.payload.as_ref()?.get("usage")?.clone()).ok()
}

fn difference(now: Usage, before: Usage) -> Usage {
    Usage {
        input_tokens: now.input_tokens.saturating_sub(before.input_tokens),
        output_tokens: now.output_tokens.saturating_sub(before.output_tokens),
        cache_read_tokens: now
            .cache_read_tokens
            .saturating_sub(before.cache_read_tokens),
        cache_creation_tokens: now
            .cache_creation_tokens
            .saturating_sub(before.cache_creation_tokens),
        cache_write_1h_tokens: now
            .cache_write_1h_tokens
            .saturating_sub(before.cache_write_1h_tokens),
        web_search_requests: now
            .web_search_requests
            .saturating_sub(before.web_search_requests),
    }
}

fn session_days(events: &[SessionEvent], since_ms: u64) -> SessionDays {
    let mut summary = SessionDays::default();
    let mut before = Usage::default();
    let mut cost_before = 0.0;
    for event in events {
        let Some(usage) = snapshot(event) else {
            continue;
        };
        let total = usage.turns.merge(usage.compaction);
        let cost = usage.cost.as_ref().map(|cost| cost.amount);
        // A total that went down starts a new count rather than going negative.
        let restarted = total.total() < before.total();
        let used = if restarted {
            total
        } else {
            difference(total, before)
        };
        let spent = cost.map(|cost| {
            if restarted || cost < cost_before {
                cost
            } else {
                cost - cost_before
            }
        });
        before = total;
        cost_before = cost.unwrap_or(cost_before);
        if let Some(cost) = &usage.cost {
            summary.currency = Some(cost.currency.clone());
        }
        if event.timestamp_ms < since_ms || used.total() == 0 && used.web_search_requests == 0 {
            continue;
        }
        let day = summary
            .days
            .entry(event.timestamp_ms / DAY_MS)
            .or_insert((Usage::default(), None));
        day.0 = day.0.merge(used);
        if let Some(spent) = spent.filter(|spent| spent.is_finite()) {
            day.1 = Some(day.1.unwrap_or(0.0) + spent.max(0.0));
        }
    }
    summary
}

fn session_json(identity: &SessionIdentity, days: SessionDays) -> Value {
    let title = identity
        .display_title()
        .map(|title| redact_text_to_limit(title, 256));
    json!({
        "sessionId": identity.thread_id,
        "title": title,
        "model": identity.model,
        "cwd": identity.project_id,
        "lastActiveAtMs": identity.last_active_at_ms,
        "currency": days.currency,
        "days": days.days.into_iter().map(|(day, (usage, cost))| {
            json!({"day": day, "usage": usage, "cost": cost})
        }).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agenkitty_core::sessions::SessionStoreKind;
    use agk_core::CostEstimate;

    use super::*;
    use crate::sessions::LOCAL_PRINCIPAL;
    use crate::tools::SessionMetadataStore;
    use crate::tools::session::InMemorySessionMetadataStore;

    fn identity(thread_id: &str, project_id: &str) -> SessionIdentity {
        SessionIdentity {
            deleted_at_ms: None,
            thread_id: thread_id.to_owned(),
            title: None,
            preview: None,
            latest_prompt: None,
            prompt_count: 0,
            agent_id: "agent".to_owned(),
            model: "local/default".to_owned(),
            run_id: None,
            turn_id: None,
            principal_key: Some(LOCAL_PRINCIPAL.to_owned()),
            tool_ids: Vec::new(),
            max_steps_per_turn: 8,
            capture_policy: "full".to_owned(),
            transcript_store: SessionStoreKind::InMemory,
            metadata_store: SessionStoreKind::InMemory,
            created_at_ms: 1,
            last_active_at_ms: 20_000 * DAY_MS,
            project_id: Some(project_id.to_owned()),
        }
    }

    #[tokio::test]
    async fn the_wider_scope_reads_every_workspace_in_the_store() {
        let store = Arc::new(InMemorySessionMetadataStore::new());
        for (thread, project) in [("one", "/work/agk"), ("two", "/work/site")] {
            store
                .upsert_identity(identity(thread, project))
                .await
                .unwrap();
            store
                .append_event(thread, event(20_000 * DAY_MS, 100, 10, Some(0.1)))
                .await
                .unwrap();
        }
        let host = [SessionHost::new(store)];
        let now = 20_000 * DAY_MS + 1;
        let here = summary(&host, Some("/work/agk".to_owned()), 0, now)
            .await
            .unwrap();
        let ids = |value: &Value| {
            value["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|session| session["cwd"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&here), ["/work/agk"]);
        let mut all = ids(&summary(&host, None, 0, now).await.unwrap());
        all.sort();
        assert_eq!(all, ["/work/agk", "/work/site"]);

        let params: SummaryParams =
            serde_json::from_value(json!({"cwd": "/work/agk", "allWorkspaces": true})).unwrap();
        assert!(params.all_workspaces);
    }

    #[tokio::test]
    async fn sessions_in_other_stores_count_too() {
        let mut hosts = Vec::new();
        for (thread, project) in [("here", "/work/agk"), ("copy", "/work/agk-copy")] {
            let store = Arc::new(InMemorySessionMetadataStore::new());
            store
                .upsert_identity(identity(thread, project))
                .await
                .unwrap();
            store
                .append_event(thread, event(20_000 * DAY_MS, 100, 10, Some(0.1)))
                .await
                .unwrap();
            hosts.push(SessionHost::new(store));
        }
        let now = 20_000 * DAY_MS + 1;
        let ids = |value: Value| {
            let mut ids = value["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|session| session["sessionId"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            ids.sort();
            ids
        };
        assert_eq!(
            ids(summary(&hosts, None, 0, now).await.unwrap()),
            ["copy", "here"]
        );
        assert_eq!(
            ids(summary(&hosts, Some("/work/agk-copy".to_owned()), 0, now)
                .await
                .unwrap()),
            ["copy"]
        );
    }

    fn event(timestamp_ms: u64, input: u64, output: u64, cost: Option<f64>) -> SessionEvent {
        let usage = SessionUsage {
            turns: Usage::new(input, output),
            cost: cost.map(|amount| CostEstimate::new("USD", amount)),
            ..SessionUsage::default()
        };
        SessionEvent {
            seq: timestamp_ms,
            timestamp_ms,
            kind: SessionEventKind::SessionUsage,
            message: None,
            tool: None,
            source_refs: Vec::new(),
            payload: Some(json!({"usage": usage})),
            policy: None,
        }
    }

    #[test]
    fn snapshots_become_daily_differences() {
        let day = 20_000 * DAY_MS;
        let events = [
            event(day + 10, 100, 10, Some(0.10)),
            event(day + 20, 300, 30, Some(0.25)),
            event(day + DAY_MS + 5, 450, 40, Some(0.40)),
        ];
        let summary = session_days(&events, 0);
        assert_eq!(summary.currency.as_deref(), Some("USD"));
        let first = summary.days[&20_000];
        assert_eq!(first.0, Usage::new(300, 30));
        assert!((first.1.unwrap() - 0.25).abs() < 1e-9);
        let second = summary.days[&20_001];
        assert_eq!(second.0, Usage::new(150, 10));
        assert!((second.1.unwrap() - 0.15).abs() < 1e-9);
    }

    #[test]
    fn the_range_skips_earlier_days_but_counts_from_the_last_snapshot_before_it() {
        let day = 20_000 * DAY_MS;
        let events = [
            event(day, 1_000, 100, None),
            event(day + 2 * DAY_MS, 1_500, 150, None),
        ];
        let summary = session_days(&events, day + DAY_MS);
        assert_eq!(summary.days.len(), 1);
        assert_eq!(summary.days[&20_002].0, Usage::new(500, 50));
        assert_eq!(summary.days[&20_002].1, None);
    }

    #[test]
    fn a_restarted_count_is_taken_as_new_usage() {
        let events = [
            event(10, 1_000, 100, Some(1.0)),
            event(20, 50, 5, Some(0.05)),
        ];
        let summary = session_days(&events, 0);
        assert_eq!(summary.days[&0].0, Usage::new(1_050, 105));
        assert!((summary.days[&0].1.unwrap() - 1.05).abs() < 1e-9);
    }

    #[test]
    fn events_without_usage_are_ignored() {
        let mut broken = event(10, 1, 1, None);
        broken.payload = Some(json!({"usage": "nope"}));
        let mut other = event(20, 5, 5, None);
        other.kind = SessionEventKind::Started;
        assert!(session_days(&[broken, other], 0).days.is_empty());
    }
}
