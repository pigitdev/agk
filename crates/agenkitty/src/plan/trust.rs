//! Plans from elsewhere. A plan agk drafted here, or one the person chose
//! to start after reading it, is trusted as it stands. One that came some
//! other way, such as with a fetched branch, doesn't run until the person
//! says so.
//!
//! Trust is kept outside every repository, so a plan can't bring its own.
//! It covers what the plan runs: its limits, goal, tasks and briefs, and its
//! script. What agk writes into a plan as it runs (its state and branch,
//! task marks, answers, decisions and progress notes) leaves it trusted.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use agenkitty_core::plan::parse;
use anyhow::{Context as _, Result, anyhow};
use serde_json::{Value, json};

use super::draft::plans_dir_inside;

/// The plans this user trusts, in one file of their own.
#[derive(Clone, Debug)]
pub struct PlanTrust {
    path: PathBuf,
}

impl PlanTrust {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Whether the plan `slug` of `workspace` is trusted as it stands now.
    pub fn is_trusted(&self, workspace: &Path, slug: &str) -> Result<bool> {
        let fingerprint = fingerprint(workspace, slug)?;
        Ok(self.read()?.get(&key(workspace, slug)) == Some(&fingerprint))
    }

    /// Trust the plan `slug` of `workspace` as it stands now.
    pub fn trust(&self, workspace: &Path, slug: &str) -> Result<()> {
        let fingerprint = fingerprint(workspace, slug)?;
        self.change(|trusted| {
            trusted.insert(key(workspace, slug), fingerprint);
        })
    }

    /// Stop trusting the plan `slug` of `workspace`, once it is deleted: a
    /// new plan by its name asks again.
    pub fn forget(&self, workspace: &Path, slug: &str) -> Result<()> {
        self.change(|trusted| {
            trusted.remove(&key(workspace, slug));
        })
    }

    fn change(&self, change: impl FnOnce(&mut BTreeMap<String, String>)) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("The plan trust file needs a folder")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not make {}", parent.display()))?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.path.with_extension("lock"))
            .context("Could not open the plan trust lock")?;
        lock.lock().context("Could not lock the plan trust file")?;
        let mut trusted = self.read()?;
        change(&mut trusted);
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&serde_json::to_vec_pretty(&trusted)?)?;
        file.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }

    fn read(&self) -> Result<BTreeMap<String, String>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} doesn't read as JSON", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => {
                Err(error).with_context(|| format!("Could not read {}", self.path.display()))
            }
        }
    }
}

fn key(workspace: &Path, slug: &str) -> String {
    let workspace = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    format!("{}\n{slug}", workspace.display())
}

/// What the plan runs, hashed.
fn fingerprint(workspace: &Path, slug: &str) -> Result<String> {
    let dir = plans_dir_inside(workspace)?;
    let markdown = dir.join(format!("{slug}.md"));
    let text = std::fs::read_to_string(&markdown)
        .with_context(|| format!("Could not read {}", markdown.display()))?;
    let script_path = dir.join(format!("{slug}.js"));
    let script = std::fs::read_to_string(&script_path)
        .with_context(|| format!("Could not read {}", script_path.display()))?;
    let plan = parse(&text).map_err(|error| anyhow!("The plan doesn't parse: {error}"))?;
    let mut front = serde_json::to_value(&plan.front_matter)?;
    if let Value::Object(fields) = &mut front {
        for written_by_runs in ["state", "branch", "base"] {
            fields.remove(written_by_runs);
        }
    }
    let groups: Vec<Value> = plan
        .groups
        .iter()
        .map(|group| {
            let tasks: Vec<Value> = group
                .tasks
                .iter()
                .map(|task| json!([task.number, task.title, task.brief]))
                .collect();
            json!({"group": group.letter.to_string(), "tasks": tasks})
        })
        .collect();
    let runs = json!({
        "front": front,
        "goal": plan.goal,
        "groups": groups,
        "script": script,
    });
    Ok(agk_primitives::sha256_hex(runs.to_string().as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenkitty_core::plan::PLANS_DIR;

    const PLAN: &str = "---\nplan: one\nstate: planning\ncoordinator:\n  model: local/default\n  effort: low\nworkers:\n  models: [local/*]\n  effort: low\nat_once: 1\nanswers: all\n---\n\n# One\n\n## Goal\nWrite one file.\n\n## Tasks\n\n### A · first\n- [ ] 1 Write one\n  Put one.txt at the root. Done when one.txt exists.\n";
    const SCRIPT: &str = "await group(\"A\", [task(1, \"local/default\", \"low\")])\n";

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a folder");
        let plans = dir.path().join(PLANS_DIR);
        std::fs::create_dir_all(&plans).expect("the plans folder");
        std::fs::write(plans.join("one.md"), PLAN).expect("the plan");
        std::fs::write(plans.join("one.js"), SCRIPT).expect("the script");
        dir
    }

    #[test]
    fn a_plan_is_trusted_as_it_stands_until_what_it_runs_changes() {
        let dir = workspace();
        let state = tempfile::tempdir().expect("a state folder");
        let trust = PlanTrust::new(state.path().join("plan-trust.json"));
        assert!(!trust.is_trusted(dir.path(), "one").expect("it reads"));
        trust.trust(dir.path(), "one").expect("it is trusted");
        assert!(trust.is_trusted(dir.path(), "one").expect("it reads"));

        // agk's own edits as it runs keep it trusted.
        let plan = dir.path().join(PLANS_DIR).join("one.md");
        let ran = PLAN
            .replace("state: planning", "state: running\nbranch: plan/one")
            .replace("- [ ] 1", "- [x] 1")
            + "\n## Progress\n- 10:00 Started on plan/one from abc1234.\n";
        std::fs::write(&plan, ran).expect("the plan runs");
        assert!(trust.is_trusted(dir.path(), "one").expect("it reads"));

        // A changed brief or script doesn't.
        std::fs::write(&plan, PLAN.replace("Put one.txt", "Put two.txt")).expect("a new brief");
        assert!(!trust.is_trusted(dir.path(), "one").expect("it reads"));
        std::fs::write(&plan, PLAN).expect("the plan as it was");
        assert!(trust.is_trusted(dir.path(), "one").expect("it reads"));
        let script = dir.path().join(PLANS_DIR).join("one.js");
        std::fs::write(&script, SCRIPT.replace("low", "high")).expect("a new script");
        assert!(!trust.is_trusted(dir.path(), "one").expect("it reads"));
    }

    #[test]
    fn a_deleted_plan_is_trusted_no_more() {
        let dir = workspace();
        let state = tempfile::tempdir().expect("a state folder");
        let trust = PlanTrust::new(state.path().join("plan-trust.json"));
        trust.trust(dir.path(), "one").expect("it is trusted");
        trust.forget(dir.path(), "one").expect("it is forgotten");
        assert!(!trust.is_trusted(dir.path(), "one").expect("it reads"));
        trust
            .forget(dir.path(), "two")
            .expect("forgetting a stranger is fine");
    }
}
