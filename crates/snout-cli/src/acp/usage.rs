//! Usage across stored sessions, for the TUI's Analytics tab.
//!
//! Each workspace keeps its sessions in a store of its own; the summary reads
//! the workspace's store and every other store on the user's list, so a
//! session counts wherever it ran, `snout run` included.
//!
//! Sessions store cumulative usage snapshots. Each snapshot's difference from
//! the one before it is what that stretch of the session used, so the summary
//! adds those differences into UTC days. A session's model is its current
//! model: snapshots do not record which model produced them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};
use snout_agent::SessionEventKind;
use snout_agent::sessions::{SessionEvent, SessionIdentity};
use snout_core::{SessionUsage, Usage};

use crate::sessions::{SessionHost, SessionListFilter};
use crate::tools::session::{SessionEventFilter, redact_text};

pub(super) const USAGE_SUMMARY_REQUEST: &str = "_io.github.pigitdev.snout/usage/summary";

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
) -> snout_core::SnoutResult<Value> {
    let mut identities = Vec::new();
    for host in hosts {
        // Every workspace's: a thread that worked for a session may have
        // done so in a folder of its own, such as a plan's worktree.
        for identity in host
            .list_identities(SessionListFilter::local(None).with_attached())
            .await?
        {
            if identity.last_active_at_ms >= since_ms {
                identities.push((host, identity));
            }
        }
    }
    let in_scope = |identity: &SessionIdentity| {
        project.is_none() || identity.project_id.as_deref() == project.as_deref()
    };
    identities.sort_by_key(|(_, identity)| std::cmp::Reverse(identity.last_active_at_ms));
    // Such a thread counts in its session's row rather than one of its own,
    // and in that session's workspace.
    let mut rows: Vec<(SessionIdentity, SessionDays)> = Vec::new();
    let mut attached = Vec::new();
    for (host, identity) in identities {
        match identity.parent_thread_id.clone() {
            Some(parent) => attached.push((host, parent, identity.thread_id)),
            None if in_scope(&identity) => {
                let days = usage_days(host, &identity.thread_id, since_ms).await?;
                rows.push((identity, days));
            }
            None => {}
        }
    }
    for (host, parent, thread) in attached {
        let index = match rows
            .iter()
            .position(|(identity, _)| identity.thread_id == parent)
        {
            Some(index) => index,
            None => {
                // The session was quiet in the range, or is another
                // workspace's.
                let Some(identity) = host.store().identity(&parent).await? else {
                    continue;
                };
                if identity.deleted_at_ms.is_some() || !in_scope(&identity) {
                    continue;
                }
                rows.push((identity, SessionDays::default()));
                rows.len() - 1
            }
        };
        rows[index]
            .1
            .add(usage_days(host, &thread, since_ms).await?);
    }
    let sessions: Vec<_> = rows
        .into_iter()
        .filter(|(_, days)| !days.days.is_empty())
        .map(|(identity, days)| session_json(&identity, days))
        .collect();
    Ok(json!({"sessions": sessions, "today": now_ms / DAY_MS}))
}

async fn usage_days(
    host: &SessionHost,
    thread: &str,
    since_ms: u64,
) -> snout_core::SnoutResult<SessionDays> {
    let events = host
        .store()
        .list_events(
            thread,
            SessionEventFilter {
                limit: 0,
                kinds: vec![SessionEventKind::SessionUsage],
                ..SessionEventFilter::default()
            },
        )
        .await?;
    Ok(session_days(&events, since_ms))
}

impl SessionDays {
    /// Count `other`'s usage in these days too.
    fn add(&mut self, other: SessionDays) {
        for (day, (usage, cost)) in other.days {
            let entry = self.days.entry(day).or_insert((Usage::default(), None));
            entry.0 = entry.0.merge(usage);
            if let Some(cost) = cost {
                entry.1 = Some(entry.1.unwrap_or(0.0) + cost);
            }
        }
        if self.currency.is_none() {
            self.currency = other.currency;
        }
    }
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
    let title = identity.display_title().map(redact_text);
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

    use snout_agent::sessions::SessionStoreKind;
    use snout_core::CostEstimate;

    use super::*;
    use crate::sessions::LOCAL_PRINCIPAL;
    use crate::tools::SessionMetadataStore;
    use crate::tools::session::InMemorySessionMetadataStore;

    fn identity(thread_id: &str, project_id: &str) -> SessionIdentity {
        SessionIdentity {
            parent_thread_id: None,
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
        for (thread, project) in [("one", "/work/snout"), ("two", "/work/site")] {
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
        let here = summary(&host, Some("/work/snout".to_owned()), 0, now)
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
        assert_eq!(ids(&here), ["/work/snout"]);
        let mut all = ids(&summary(&host, None, 0, now).await.unwrap());
        all.sort();
        assert_eq!(all, ["/work/site", "/work/snout"]);

        let params: SummaryParams =
            serde_json::from_value(json!({"cwd": "/work/snout", "allWorkspaces": true})).unwrap();
        assert!(params.all_workspaces);
    }

    #[tokio::test]
    async fn sessions_in_other_stores_count_too() {
        let mut hosts = Vec::new();
        for (thread, project) in [("here", "/work/snout"), ("copy", "/work/snout-copy")] {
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
            ids(summary(&hosts, Some("/work/snout-copy".to_owned()), 0, now)
                .await
                .unwrap()),
            ["copy"]
        );
    }

    #[tokio::test]
    async fn a_plan_draft_counts_in_the_session_that_asked_for_it() {
        let store = Arc::new(InMemorySessionMetadataStore::new());
        let mut asked = identity("asked", "/work/snout");
        // The session was quiet in the range; only its draft worked.
        asked.last_active_at_ms = 1;
        store.upsert_identity(asked).await.unwrap();
        store
            .append_event("asked", event(1, 50, 5, Some(0.05)))
            .await
            .unwrap();
        // A plan's agents work in a folder of their own.
        let mut draft = identity("draft", "/data/worktrees/snout/plan/t1");
        draft.parent_thread_id = Some("asked".to_owned());
        store.upsert_identity(draft).await.unwrap();
        store
            .append_event("draft", event(20_000 * DAY_MS, 100, 10, Some(0.1)))
            .await
            .unwrap();
        let host = [SessionHost::new(store)];
        let since = 20_000 * DAY_MS;
        let summary = summary(&host, Some("/work/snout".to_owned()), since, since + 1)
            .await
            .unwrap();
        let sessions = summary["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1, "{summary}");
        assert_eq!(sessions[0]["sessionId"], "asked");
        let day = &sessions[0]["days"][0];
        assert_eq!(day["usage"]["input_tokens"], 100);
        assert_eq!(day["cost"], 0.1);
        // Another workspace's summary has none of it.
        let other = super::summary(&host, Some("/work/site".to_owned()), since, since + 1)
            .await
            .unwrap();
        assert_eq!(other["sessions"].as_array().map(Vec::len), Some(0));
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
