use std::{
    collections::HashSet,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::Value;

pub(crate) const RECENT: &str = "io.github.pigitdev.agk/recentSessions";

#[derive(Default)]
pub(super) struct Sessions {
    pub query: String,
    pub selected: usize,
    pub next: Option<String>,
    entries: Vec<Session>,
}

pub(super) struct Session {
    pub id: String,
    pub title: Option<String>,
    pub model: String,
    last_active: u64,
}

impl Session {
    pub fn age(&self) -> Option<String> {
        if self.last_active == 0 {
            return None;
        }
        let now = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis(),
        )
        .ok()?;
        let minutes = now.saturating_sub(self.last_active) / 60_000;
        Some(match minutes {
            0 => "Now".to_owned(),
            1..60 => format!("{minutes}m ago"),
            60..1440 => format!("{}h ago", minutes / 60),
            _ => format!("{}d ago", minutes / 1440),
        })
    }
}

impl Sessions {
    pub fn update(&mut self, result: &Value) {
        if let Some(entries) = result["sessions"].as_array() {
            self.entries.extend(entries.iter().filter_map(|entry| {
                let meta = &entry["_meta"][RECENT];
                Some(Session {
                    id: entry["sessionId"].as_str()?.to_owned(),
                    title: entry["title"]
                        .as_str()
                        .filter(|title| !title.is_empty())
                        .map(str::to_owned),
                    model: meta["model"].as_str().unwrap_or_default().to_owned(),
                    last_active: meta["lastActiveAtMs"].as_u64().unwrap_or_default(),
                })
            }));
        }
        self.entries.sort_by(|left, right| {
            right
                .last_active
                .cmp(&left.last_active)
                .then_with(|| left.id.cmp(&right.id))
        });
        let mut seen = HashSet::new();
        self.entries.retain(|item| seen.insert(item.id.clone()));
        self.next = result["nextCursor"].as_str().map(str::to_owned);
    }

    pub fn matching(&self) -> Vec<&Session> {
        let query = self.query.trim().to_ascii_lowercase();
        self.entries
            .iter()
            .filter(|item| {
                item.id.to_ascii_lowercase().contains(&query)
                    || item.model.to_ascii_lowercase().contains(&query)
                    || item
                        .title
                        .as_ref()
                        .is_some_and(|title| title.to_ascii_lowercase().contains(&query))
            })
            .collect()
    }
}
