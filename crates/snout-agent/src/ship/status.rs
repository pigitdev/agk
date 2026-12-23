use serde::{Deserialize, Serialize};

use super::{PullLink, ShipCommit};
use crate::plan::RunCost;

/// Where a ship is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShipState {
    /// A second reader looks for bugs, and the real ones get fixed.
    Reviewing,
    /// Checks and comments are answered until it is merged or closed.
    Watching,
    Paused,
    /// The person ended the watch.
    Stopped,
    /// It couldn't go on, and says why.
    Failed,
    Merged,
    Closed,
}

impl ShipState {
    /// Whether Snout works on it, now or once a session here opens.
    pub fn is_live(self) -> bool {
        matches!(self, Self::Reviewing | Self::Watching)
    }

    /// Whether nothing more can happen to it.
    pub fn is_over(self) -> bool {
        matches!(self, Self::Stopped | Self::Merged | Self::Closed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingState {
    Open,
    Fixed,
    NotReal,
    /// The agent that looked into it didn't say how it went.
    Unsettled,
}

/// Something the review found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// Where it is, such as `src/retry.rs:48`.
    pub place: String,
    pub problem: String,
    pub state: FindingState,
    /// What was done about it, or why nothing was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Running,
    Passed,
    Failed,
    Skipped,
}

/// One of the pull request's checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipCheck {
    pub name: String,
    pub state: CheckState,
    /// What the ship did about it, such as `fixed in c19e0a4`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemarkState {
    Approved,
    ChangesAsked,
    /// It waits for the ship or for the person.
    Open,
    Answered,
    /// The person answers it themselves.
    Yours,
    /// Its writer can't change the repository, so the ship doesn't act on it.
    Outside,
}

/// What someone said on the pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remark {
    pub id: String,
    pub who: String,
    pub state: RemarkState,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

/// A question for the person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipCard {
    pub id: u64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub choices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipLog {
    /// Seconds since 1970.
    pub at: u64,
    pub text: String,
}

/// A pushed branch as Snout takes it to its merge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShipStatus {
    pub id: String,
    pub workspace: String,
    pub branch: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub state: ShipState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<PullLink>,
    /// What it does now, in a few words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    /// Its checks passed and nobody waits for a change.
    #[serde(default)]
    pub ready: bool,
    /// The model that read the change, once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<ShipCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remarks: Vec<Remark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<ShipCommit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<ShipCard>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<ShipLog>,
    #[serde(default)]
    pub cost: RunCost,
    /// Seconds since 1970.
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Something that doesn't stop it, such as a checkout that is behind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl ShipStatus {
    /// What people call it: `#212`, or its branch without a pull request.
    pub fn name(&self) -> String {
        match &self.pull_request {
            Some(pull) => format!("#{}", pull.number),
            None => self.branch.clone(),
        }
    }

    /// Its state in a word or two.
    pub fn word(&self) -> &'static str {
        if !self.cards.is_empty() {
            return "needs you";
        }
        match self.state {
            ShipState::Reviewing => "reviewing",
            ShipState::Watching if self.ready => "ready to merge",
            ShipState::Watching => "watching",
            ShipState::Paused => "paused",
            ShipState::Stopped => "stopped",
            ShipState::Failed => "couldn't go on",
            ShipState::Merged => "merged",
            ShipState::Closed => "closed",
        }
    }
}
