use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agenkitty_run::MachineFolder;
use agk::server::{AiTool, AiToolContext, BoxFuture};
use agk_core::{AgenkitError, AgenkitResult, ToolDescriptor};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::common::{CapturedStream, truncate_output};
use super::run::{DEFAULT_MAX_LINES, DEFAULT_MAX_STDOUT_BYTES};
use crate::tools::session::redact_text;

pub const MACHINE_RUN_TOOL_ID: &str = "machine.run";

/// Run a command on the machine a plan's task was given. The local sandbox
/// doesn't reach there, so each call asks unless the project's command
/// policy allows commands outright.
#[derive(Clone, Debug)]
pub struct MachineRunTool {
    folder: Arc<dyn MachineFolder>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineRunInput {
    /// The command, run with `sh -c`.
    pub command: String,
    /// The folder to run it in, inside the task's folder, which is the
    /// default.
    #[serde(default)]
    pub cwd: Option<String>,
    /// End it after this long. Without one it takes as long as it takes.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct MachineRunOutput {
    pub machine: String,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// All it printed, its errors among the rest.
    pub stdout: CapturedStream,
    /// It changed files, and the changes are in the task's folder now.
    pub changed_files: bool,
    pub duration_ms: u64,
}

impl MachineRunTool {
    pub fn new(folder: Arc<dyn MachineFolder>) -> Self {
        Self { folder }
    }

    async fn run(&self, input: MachineRunInput) -> AgenkitResult<MachineRunOutput> {
        if input.command.trim().is_empty() {
            return Err(AgenkitError::validation("The command is empty"));
        }
        let log = tempfile::NamedTempFile::new()
            .map_err(|error| AgenkitError::internal(format!("keep the output: {error}")))?;
        let started = Instant::now();
        let running = self.folder.run(
            &input.command,
            input.cwd.as_deref().map(Path::new),
            log.path(),
        );
        let ended = match input.timeout_ms {
            Some(limit) => tokio::time::timeout(Duration::from_millis(limit), running)
                .await
                .ok()
                .transpose(),
            None => running.await.map(Some),
        }
        .map_err(|error| AgenkitError::internal(redact_text(&format!("{error:#}"))))?;
        let output = read_ends(log.path())
            .map_err(|error| AgenkitError::internal(format!("read the output: {error}")))?;
        let text = redact_text(&String::from_utf8_lossy(&output));
        Ok(MachineRunOutput {
            machine: self.folder.machine().to_owned(),
            command: input.command,
            exit_code: ended.as_ref().map(|run| run.exit_code),
            timed_out: ended.is_none(),
            stdout: truncate_output(text.as_bytes(), DEFAULT_MAX_STDOUT_BYTES, DEFAULT_MAX_LINES),
            changed_files: ended.is_some_and(|run| run.changed),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
    }
}

/// What a model is shown of the output kept at `path`.
pub(crate) fn shown_output(path: &Path) -> std::io::Result<String> {
    let output = read_ends(path)?;
    Ok(truncate_output(&output, DEFAULT_MAX_STDOUT_BYTES, DEFAULT_MAX_LINES).text)
}

/// The start and the end of a command's output, which can be far larger
/// than what a model is shown of it.
fn read_ends(path: &Path) -> std::io::Result<Vec<u8>> {
    let each = DEFAULT_MAX_STDOUT_BYTES as u64;
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut bytes = Vec::new();
    if size <= each * 2 {
        file.read_to_end(&mut bytes)?;
        return Ok(bytes);
    }
    // Half of what fits from each end, so the end, where a build says what
    // failed, is always there.
    let half = each / 2 - 64;
    file.by_ref().take(half).read_to_end(&mut bytes)?;
    bytes.extend_from_slice("\n…(truncated)…\n".as_bytes());
    file.seek(SeekFrom::Start(size - half))?;
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl AiTool for MachineRunTool {
    const ID: &'static str = MACHINE_RUN_TOOL_ID;
    type Input = MachineRunInput;
    type Output = MachineRunOutput;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(
            MACHINE_RUN_TOOL_ID,
            "Run a command on the machine this task's builds and tests run on. Your folder's \
             files go there first, as they stand, and what the command changes comes back. \
             Returns the exit code and the output.",
        )
        .side_effecting()
    }

    fn call(
        &self,
        input: Self::Input,
        ctx: AiToolContext,
    ) -> BoxFuture<'_, AgenkitResult<Self::Output>> {
        Box::pin(async move {
            tokio::select! {
                biased;
                () = ctx.cancelled() => Err(AgenkitError::Cancelled),
                output = self.run(input) => output,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_output_keeps_its_end() -> std::io::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let mut text = "first\n".to_owned();
        text.push_str(&"x\n".repeat(DEFAULT_MAX_STDOUT_BYTES * 2));
        text.push_str("error: the end\n");
        std::fs::write(file.path(), &text)?;
        let ends = String::from_utf8_lossy(&read_ends(file.path())?).into_owned();
        assert!(ends.starts_with("first\n"));
        assert!(ends.ends_with("error: the end\n"));
        let shown = truncate_output(ends.as_bytes(), DEFAULT_MAX_STDOUT_BYTES, DEFAULT_MAX_LINES);
        assert!(shown.text.contains("error: the end"));
        Ok(())
    }
}
