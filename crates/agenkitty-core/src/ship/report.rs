use serde::{Deserialize, Serialize};

use crate::recipes::TestRun;

/// What a call of `ship` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShipAction {
    /// Run the checks and commit the work on a branch, on this machine.
    Commit,
    /// Push the branch and open its pull request.
    Push,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipCommit {
    pub id: String,
    pub subject: String,
}

impl ShipCommit {
    /// The commit's id as people write it.
    pub fn short(&self) -> &str {
        self.id.get(..7).unwrap_or(&self.id)
    }
}

/// A changed file that stayed out of the commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub path: String,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullLink {
    pub number: u64,
    pub url: String,
    pub draft: bool,
}

/// What one call of `ship` did, as the model and the client get it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShipReport {
    pub action: ShipAction,
    pub branch: String,
    /// The branch the work goes to, when the repository has another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The call made `branch`.
    #[serde(default)]
    pub new_branch: bool,
    /// False when a check failed, and then nothing was committed.
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<TestRun>,
    /// The commit it made, or the last one it pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<ShipCommit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<LeftOut>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<PullLink>,
    /// The pull request was open before this call.
    #[serde(default)]
    pub already_open: bool,
    /// What the person or the agent should know, such as why there is no
    /// pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
}
