//! Each command leads its own process group. Stop it before the slot goes
//! back to the queue, including when a shell is waiting on another process.

use std::fs::File;
use std::path::Path;
use std::process::{ExitStatus, Stdio};

use anyhow::{Context as _, Result, ensure};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep_until};

use super::LocalSettings;

pub(super) enum End {
    Exit(ExitStatus),
    TimedOut,
    Cancelled,
}

struct Group(Child);

impl Group {
    fn stop(&self) -> Result<()> {
        // An unreaped leader holds its number. Never signal a number
        // saved from a child we've already waited for.
        if let Some(pid) = self.0.id() {
            let status = std::process::Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .env_clear()
                .status()?;
            ensure!(status.success(), "Could not stop the eval process group");
        }
        Ok(())
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // The runtime can also drop a task while the child is running.
        let _ = self.stop();
    }
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

pub(super) async fn run(
    slot: &Path,
    settings: &LocalSettings,
    command: &str,
    log: &Path,
    deadline: Option<Instant>,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<End> {
    if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Ok(End::Cancelled);
    }
    let output = File::create_new(log)?;
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Ok(End::TimedOut);
    }
    let mut group = Group(
        Command::new("/bin/sh")
            .args(["-c", command])
            .current_dir(slot)
            .env_clear()
            .envs(&settings.environment)
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .context("Could not start an eval command")?,
    );
    let end = tokio::select! {
        biased;
        status = group.0.wait() => return Ok(End::Exit(status?)),
        _ = cancel => End::Cancelled,
        () = until(deadline) => End::TimedOut,
    };
    group.stop()?;
    group.0.wait().await?;
    Ok(end)
}
