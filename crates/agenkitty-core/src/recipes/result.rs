use serde::{Deserialize, Serialize};

/// What one call of `test` did, as the model and the client get it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestReport {
    /// What was asked for: `changed files`, a scope's name, or a path.
    pub asked: String,
    /// The scopes that ran.
    pub scopes: Vec<String>,
    pub passed: bool,
    pub runs: Vec<TestRun>,
    pub duration_ms: u64,
}

/// One command of a scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestRun {
    pub scope: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    pub outcome: TestOutcome,
    /// How it ended, such as `exit 101`.
    pub ending: String,
    /// The counts its output gives, such as `176 passed`, when it gives any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<String>,
    /// What it printed. The middle of a long output is left out.
    pub output: String,
    pub duration_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestOutcome {
    Passed,
    Failed,
    /// An earlier command of its scope failed, so it didn't run.
    Skipped,
}
