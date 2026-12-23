//! Snout's [`Checker`]: one command of the script, run in the plan's worktree
//! inside the sandbox the session's own commands get, for as long as it
//! takes. Its whole output goes to a log file beside the run's worktrees.

use std::path::Path;

use anyhow::Result;
use futures::future::BoxFuture;

use agenkitty_run::{CheckJob, CheckRun, Checker};

pub(crate) struct SandboxChecker;

impl Checker for SandboxChecker {
    /// The sandbox its commands get, and where they find programs.
    #[cfg(unix)]
    fn identity(&self, workspace: &Path) -> Result<String> {
        let config = crate::project::load_project_config(workspace)?;
        let settings = crate::tools::command_sandbox(workspace, &config)?;
        Ok(serde_json::to_string(&(
            "sandbox",
            &config.workspace.writable_roots,
            settings.allow_network,
            crate::tools::process::default_path(),
        ))?)
    }

    fn check<'a>(&'a self, job: CheckJob<'a>) -> BoxFuture<'a, Result<CheckRun>> {
        Box::pin(run(job))
    }
}

/// Run the job's command with `/bin/sh` in its folder of the worktree, with
/// the sandbox and network settings of its workspace's project.
#[cfg(unix)]
async fn run(job: CheckJob<'_>) -> Result<CheckRun> {
    use std::collections::BTreeMap;
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::Stdio;

    use anyhow::Context as _;

    use crate::tools::process::{default_path, prepare_command};
    use crate::tools::{ResourceLimits, SandboxPolicy, command_sandbox};

    let CheckJob {
        command,
        workspace,
        worktree,
        cwd,
        log,
    } = job;

    let config = crate::project::load_project_config(workspace)?;
    let settings = command_sandbox(cwd, &config)?;
    let mut sandbox = SandboxPolicy::workspace(worktree);
    sandbox.writable_roots.extend(settings.extra_writable_roots);
    sandbox.allow_network = settings.allow_network;
    let relative = cwd
        .strip_prefix(worktree)
        .ok()
        .and_then(Path::to_str)
        .filter(|relative| !relative.is_empty());
    let (std_command, _) = prepare_command(
        worktree,
        &[command.to_owned()],
        true,
        true,
        relative,
        None,
        &BTreeMap::new(),
        &default_path(),
        &ResourceLimits::default(),
        &sandbox,
        None,
        None,
    )?;
    let output = std::fs::File::create(log)
        .with_context(|| format!("Could not create {}", log.display()))?;
    let mut child = tokio::process::Command::from(std_command)
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.try_clone()?))
        .stderr(Stdio::from(output))
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Could not start the check \"{command}\""))?;
    let group = GroupGuard(child.id());
    let status = child.wait().await?;
    drop(group);
    let ending = match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit {code}"),
        (None, Some(signal)) => format!("signal {signal}"),
        (None, None) => "an unknown ending".to_owned(),
    };
    Ok(CheckRun {
        passed: status.success(),
        ending,
    })
}

#[cfg(not(unix))]
async fn run(_job: CheckJob<'_>) -> Result<CheckRun> {
    anyhow::bail!("Checks run in Snout's command sandbox, which this system doesn't have")
}

/// Ends the check's whole process group when the check is dropped, such as
/// when the plan stops, or once it ends, so nothing it started stays.
#[cfg(unix)]
struct GroupGuard(Option<u32>);

#[cfg(unix)]
impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = crate::tools::process::signal_group(group, nix::sys::signal::Signal::SIGKILL);
        }
    }
}
