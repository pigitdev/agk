//! SSH runner trait and system `ssh` implementation.
//!
//! Snout stores no SSH keys and never accepts a new host key. Connections run the
//! system `ssh` binary with `-o BatchMode=yes`, `-o StrictHostKeyChecking=yes`,
//! `-o ForwardAgent=no`, and a child environment the caller chooses. The remote
//! command is fixed: a login shell starts `sh -s` under `env -i` with `PATH` and
//! `HOME` from that login and the C locale, and the script arrives on stdin, so
//! nothing a caller passes is ever parsed by the machine's login shell.

use std::ffi::OsString;
use std::future::Future;
use std::io::ErrorKind;
use std::pin::Pin;
use std::process::Stdio;
use std::time::{Duration, Instant};

use agenkitty_core::{ParsedHostTarget, parse_host_target};
use anyhow::{Context, Result};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Output of one SSH command execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshCommandOutput {
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
}

impl SshCommandOutput {
    pub fn success(&self) -> bool {
        self.status_code == Some(0)
    }
}

/// Classification of a non-zero SSH failure from `ssh`'s stderr.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshErrorKind {
    /// Host key is absent from `known_hosts` or changed. Stops adding the machine.
    UnknownHostKey,
    /// Host could not be reached, timed out, or refused authentication.
    Unreachable,
}

/// Async SSH execution boundary so checks and planner logic can be tested
/// completely offline without a network or real SSH host.
pub trait SshRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        target: &'a ParsedHostTarget,
        remote_script: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SshCommandOutput>> + Send + 'a>>;
}

/// Runs the user's system `ssh` client with Snout's strict non-interactive flags.
#[derive(Clone, Debug)]
pub struct SystemSshRunner {
    program: String,
    env: Vec<(String, OsString)>,
}

impl SystemSshRunner {
    /// `env` is the whole local environment `ssh` gets: pick it from
    /// [`LOCAL_SSH_ENV`] at the edge of the program.
    pub fn new(
        program: impl Into<String>,
        env: impl IntoIterator<Item = (String, OsString)>,
    ) -> Self {
        Self {
            program: program.into(),
            env: env.into_iter().collect(),
        }
    }

    pub(super) fn program(&self) -> &str {
        &self.program
    }

    pub(super) fn env(&self) -> &[(String, OsString)] {
        &self.env
    }

    /// The options every connection has, before its host.
    pub(super) fn options(target: &ParsedHostTarget) -> Vec<String> {
        let mut args: Vec<String> = [
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "ForwardAgent=no",
            "ClearAllForwardings=yes",
        ]
        .iter()
        .flat_map(|option| ["-o".to_owned(), (*option).to_owned()])
        .collect();
        if let Some(port) = target.port {
            args.push("-p".to_owned());
            args.push(port.to_string());
        }
        args
    }

    /// Build the exact `ssh` argument list. The remote command is always
    /// [`REMOTE_COMMAND`]; the script goes to its stdin.
    pub fn build_args(target: &ParsedHostTarget) -> Vec<String> {
        let mut args = Self::options(target);
        args.push("--".to_owned());
        args.push(target.destination.clone());
        args.push(REMOTE_COMMAND.to_owned());
        args
    }

    /// `ssh` ready to run a script from its stdin on `target`, with stdin,
    /// stdout and stderr piped.
    pub(super) fn command(&self, target: &ParsedHostTarget) -> Command {
        let mut command = Command::new(&self.program);
        command.args(Self::build_args(target));
        command.env_clear();
        command.envs(self.env.iter().map(|(key, value)| (key, value)));
        // A ProxyJump hop runs a second ssh that doesn't get BatchMode, and
        // it may ask for a password on the terminal the TUI is drawing on.
        // Send any prompt to an askpass that always fails instead.
        command.env("SSH_ASKPASS", "false");
        command.env("SSH_ASKPASS_REQUIRE", "force");
        command.stdin(Stdio::piped());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        // Closing the check (Esc, a new check, quitting) drops the future
        // that waits on it; the connection goes with it.
        command.kill_on_drop(true);
        command
    }

    /// Validate `raw_host` and parse it into an [`ParsedHostTarget`].
    pub fn parse_target(raw_host: &str) -> Result<ParsedHostTarget> {
        parse_host_target(raw_host).map_err(anyhow::Error::new)
    }
}

/// The local variables `ssh` needs to find `~/.ssh/config`, `known_hosts` and
/// the user's agent. Nothing else from the environment, such as API keys,
/// reaches it.
pub const LOCAL_SSH_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "SSH_AUTH_SOCK",
    "XDG_RUNTIME_DIR",
];

impl SshRunner for SystemSshRunner {
    fn run<'a>(
        &'a self,
        target: &'a ParsedHostTarget,
        remote_script: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SshCommandOutput>> + Send + 'a>> {
        let program = self.program.clone();
        Box::pin(async move {
            let mut command = self.command(target);
            let started = Instant::now();
            let mut child = command
                .spawn()
                .with_context(|| format!("launch `{program}`"))?;
            if let Some(mut stdin) = child.stdin.take() {
                // ssh may exit before reading, such as on an unknown host key;
                // its exit status and stderr say why.
                match stdin.write_all(remote_script.as_bytes()).await {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::BrokenPipe => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("send the script to `{program}`"));
                    }
                }
            }
            let output = child
                .wait_with_output()
                .await
                .with_context(|| format!("wait for `{program}`"))?;
            let elapsed = started.elapsed();

            Ok(SshCommandOutput {
                status_code: output.status.code(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                elapsed,
            })
        })
    }
}

/// The one command Snout asks a machine's login shell to run. It reads `PATH`
/// and `HOME` from a login, then runs the script from stdin with nothing else
/// in its environment and the C locale, so numbers always print the same way.
pub const REMOTE_COMMAND: &str =
    "sh -lc 'exec env -i PATH=\"$PATH\" HOME=\"$HOME\" LANG=C LC_ALL=C sh -s'";

/// `ssh` exits with 255 for its own failures; any other status is the remote
/// script's.
pub const SSH_FAILED: i32 = 255;

/// POSIX single-quote escaping.
pub fn shell_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Classify an SSH failure from its stderr output.
pub fn classify_ssh_error(stderr: &str) -> SshErrorKind {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("host key verification failed")
        || lower.contains("host key is known")
        || lower.contains("remote host identification has changed")
        || lower.contains("known_hosts")
    {
        SshErrorKind::UnknownHostKey
    } else {
        SshErrorKind::Unreachable
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn ssh_args_enforce_strict_non_interactive_flags_and_no_sendenv() {
        let target = SystemSshRunner::parse_target("ops@gpu-1.lan:2222").unwrap();
        let args = SystemSshRunner::build_args(&target);

        assert!(args.windows(2).any(|pair| pair == ["-o", "BatchMode=yes"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-o", "StrictHostKeyChecking=yes"])
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-o", "ForwardAgent=no"])
        );
        assert!(!args.iter().any(|arg| arg.contains("SendEnv")));
        assert!(args.windows(2).any(|pair| pair == ["-p", "2222"]));

        let sep = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(args[sep + 1], "ops@gpu-1.lan");
        assert_eq!(args[sep + 2], REMOTE_COMMAND);
        assert_eq!(args.len(), sep + 3);
        assert!(
            REMOTE_COMMAND.contains("env -i PATH=\"$PATH\" HOME=\"$HOME\" LANG=C LC_ALL=C sh -s")
        );
    }

    #[cfg(unix)]
    /// Write a program for a test to run. Another process writes it: a file
    /// this one had open for writing can't run while another test's child,
    /// between its fork and its exec, still holds the handle.
    pub(in crate::machines) fn write_program(path: &std::path::Path, text: &str) -> Result<()> {
        let source = path.with_extension("source");
        std::fs::write(&source, text)?;
        let copied = std::process::Command::new("install")
            .args(["-m", "755"])
            .args([&source, &path.to_path_buf()])
            .status()?;
        anyhow::ensure!(copied.success(), "install: {copied}");
        Ok(())
    }

    #[tokio::test]
    async fn the_script_goes_over_stdin_and_ssh_gets_only_the_env_it_was_given() -> Result<()> {
        // A stand-in `ssh` that prints its stdin and environment.
        let dir = tempfile::tempdir()?;
        let fake = dir.path().join("ssh");
        write_program(&fake, "#!/bin/sh\nenv | sort\necho ---\ncat\n")?;

        let runner = SystemSshRunner::new(
            fake.to_string_lossy(),
            [("PATH".to_owned(), OsString::from("/usr/bin:/bin"))],
        );
        let target = SystemSshRunner::parse_target("build-box")?;
        let output = runner.run(&target, "echo from-stdin\n").await?;
        assert!(output.success(), "{output:?}");
        let (env, stdin) = output.stdout.split_once("---\n").unwrap_or_default();
        assert_eq!(stdin, "echo from-stdin\n");
        let keys: Vec<&str> = env
            .lines()
            .filter_map(|line| line.split_once('=').map(|(key, _)| key))
            .filter(|key| !matches!(*key, "PWD" | "SHLVL" | "_" | "OLDPWD"))
            .collect();
        assert_eq!(keys, ["PATH", "SSH_ASKPASS", "SSH_ASKPASS_REQUIRE"]);
        Ok(())
    }

    #[test]
    fn classifies_host_key_errors_separately_from_unreachable() {
        assert_eq!(
            classify_ssh_error(
                "No ED25519 host key is known for build-box and you have requested strict checking.\nHost key verification failed."
            ),
            SshErrorKind::UnknownHostKey
        );
        assert_eq!(
            classify_ssh_error("WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!"),
            SshErrorKind::UnknownHostKey
        );
        assert_eq!(
            classify_ssh_error("ssh: connect to host mini.local port 22: Connection refused"),
            SshErrorKind::Unreachable
        );
        assert_eq!(
            classify_ssh_error("Permission denied (publickey)."),
            SshErrorKind::Unreachable
        );
    }

    #[test]
    fn shell_quote_escapes_embedded_single_quotes() {
        assert_eq!(shell_quote("echo 'hi'"), "'echo '\\''hi'\\'''");
    }
}
