//! Running a plan's commands on another machine (RFC-122 "Building on a
//! machine").
//!
//! The folder here stays the original. Before a command, its files go to a
//! copy on the machine; after it, what the command changed comes back. Both
//! travel as Git objects over the user's own `ssh`: a snapshot with no
//! history and no name on it, holding what Git tracks and what it doesn't
//! ignore. No Git credential leaves this computer, and nothing the machine
//! sends back can land in Snout's own files or outside the folder.
//!
//! On the machine, under the folder the user gave it:
//!
//! ```text
//! <folder>/<plan>/.snout-plan               marks the folder as Snout's
//! <folder>/<plan>/.snout-plan-active.<pid>  a command that runs now
//! <folder>/<plan>/cache/                    stays between the plan's tasks
//! <folder>/<plan>/<copy>/                   one task's files, or the checks'
//! ```

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};
use futures::future::BoxFuture;
use snout_agent::{MachineSpec, ParsedHostTarget};
use snout_run::{MachineFolder, MachineRun, git};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{Mutex, watch};

use super::ssh::{SshRunner, SystemSshRunner, shell_quote};

/// The ref a copy's files arrive under.
const SENT: &str = "refs/snout/sent";
/// The ref that keeps what a command left.
const LEFT: &str = "refs/snout/left";
/// Starts the line that says how a command ended. It goes to ssh's own
/// error output, which the command itself doesn't have.
const ENDED: &str = "SNOUT_ENDED ";

/// A machine that stopped answering, or never did, while a command was on
/// its way there or under way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineLost {
    pub machine: String,
    pub detail: String,
}

impl std::fmt::Display for MachineLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} stopped answering", self.machine)?;
        if !self.detail.is_empty() {
            write!(f, ": {}", self.detail)?;
        }
        Ok(())
    }
}

impl std::error::Error for MachineLost {}

/// The folder of a plan's own on a machine, under the machine's folder.
/// Two plans of one name, from two repositories or two computers, belong to
/// two sessions, so they never share it.
pub fn plan_folder(slug: &str, session: &str) -> String {
    let id = snout_primitives::sha256_hex(session.as_bytes());
    format!("{slug}-{}", id.get(..12).unwrap_or(&id))
}

/// One copy of a folder on a machine.
#[derive(Clone)]
pub struct RemoteCopy {
    ssh: SystemSshRunner,
    spec: MachineSpec,
    target: ParsedHostTarget,
    plan: String,
    copy: String,
    /// The worktree here.
    worktree: PathBuf,
    /// The turn's root inside it, empty at its top.
    prefix: PathBuf,
    /// Whether what a command changes comes back.
    bring_back: bool,
    /// One command at a time: the next needs what the last one changed.
    turn: Arc<Mutex<()>>,
    lost: Arc<watch::Sender<Option<MachineLost>>>,
}

impl std::fmt::Debug for RemoteCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteCopy")
            .field("machine", &self.spec.name)
            .field("plan", &self.plan)
            .field("copy", &self.copy)
            .finish_non_exhaustive()
    }
}

/// A name Snout makes for a folder on a machine.
fn check_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !name.starts_with(['.', '-'])
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')),
        "\"{name}\" can't name a folder on a machine"
    );
    Ok(())
}

/// Shell lines that put the machine's folder in `$TOP` and the plan's in
/// `$PLAN`.
fn find_plan(folder: &str, plan: &str) -> String {
    format!(
        "TOP={}\n\
         case \"$TOP\" in\n\
           '~') TOP=\"$HOME\" ;;\n\
           '~/'*) TOP=\"$HOME/${{TOP#'~/'}}\" ;;\n\
           /*) ;;\n\
           *) TOP=\"$HOME/$TOP\" ;;\n\
         esac\n\
         PLAN=\"$TOP\"/{}\n",
        shell_quote(folder),
        shell_quote(plan)
    )
}

/// Take a plan's folder away from a machine. A folder without Snout's mark in
/// it stays. The older mark is from when Snout was called AGK.
pub async fn remove_plan(ssh: &SystemSshRunner, spec: &MachineSpec, plan: &str) -> Result<()> {
    check_name(plan)?;
    let script = format!(
        "{}[ -f \"$PLAN/.snout-plan\" ] || [ -f \"$PLAN/.agk-plan\" ] || exit 0\nrm -rf -- \"$PLAN\"\n",
        find_plan(&spec.folder, plan)
    );
    let output = ssh.run(&spec.host_target()?, &script).await?;
    ensure!(
        output.success(),
        "Could not remove the plan's folder on {}: {}",
        spec.name,
        output.stderr.trim()
    );
    Ok(())
}

impl RemoteCopy {
    /// The copy `copy` of `root`, a folder in the worktree at `worktree`,
    /// for the plan whose folder is `plan`. Nothing is made until a command
    /// runs.
    pub fn new(
        ssh: SystemSshRunner,
        spec: MachineSpec,
        plan: &str,
        copy: &str,
        worktree: &Path,
        root: &Path,
        bring_back: bool,
    ) -> Result<Self> {
        check_name(plan)?;
        check_name(copy)?;
        ensure!(copy != "cache", "A copy can't take the cache's folder");
        let prefix = root
            .strip_prefix(worktree)
            .context("The folder isn't in its worktree")?
            .to_path_buf();
        Ok(Self {
            target: spec.host_target()?,
            ssh,
            spec,
            plan: plan.to_owned(),
            copy: copy.to_owned(),
            worktree: worktree.to_path_buf(),
            prefix,
            bring_back,
            turn: Arc::new(Mutex::new(())),
            lost: Arc::new(watch::Sender::new(None)),
        })
    }

    /// Resolves once the machine stops answering, and never otherwise.
    pub async fn lost(&self) -> MachineLost {
        let mut lost = self.lost.subscribe();
        loop {
            if let Some(lost) = lost.borrow_and_update().clone() {
                return lost;
            }
            if lost.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    fn lose(&self, detail: &str) -> anyhow::Error {
        let lost = MachineLost {
            machine: self.spec.name.clone(),
            detail: detail.trim().to_owned(),
        };
        self.lost.send_replace(Some(lost.clone()));
        lost.into()
    }

    /// Folders of Snout's own that neither go nor come back, besides the one
    /// at the worktree's top.
    fn own(&self) -> Vec<PathBuf> {
        if self.prefix.as_os_str().is_empty() {
            Vec::new()
        } else {
            vec![self.prefix.join(".agenkitty")]
        }
    }

    /// Make the copy's repository when it isn't there, and return its full
    /// path on the machine.
    async fn prepare(&self) -> Result<String> {
        let script = format!(
            "set -e\numask 077\n{find}\
             mkdir -p \"$PLAN/cache\" \"$PLAN\"/{copy}\n\
             : > \"$PLAN/.snout-plan\"\n\
             cd \"$PLAN\"/{copy}\n\
             export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null\n\
             [ -d .git ] || git init --quiet --template= .\n\
             git config core.hooksPath /dev/null\n\
             printf 'SNOUT_COPY=%s\\n' \"$(pwd -P)\"\n",
            find = find_plan(&self.spec.folder, &self.plan),
            copy = shell_quote(&self.copy),
        );
        let output = self.ssh.run(&self.target, &script).await?;
        if !output.success() {
            // ssh itself, or a signal, rather than the script.
            if matches!(output.status_code, None | Some(super::ssh::SSH_FAILED)) {
                return Err(self.lose(&output.stderr));
            }
            bail!(
                "Could not make a folder on {}: {}",
                self.spec.name,
                output.stderr.trim()
            );
        }
        output
            .stdout
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix("SNOUT_COPY="))
            .filter(|path| path.starts_with('/'))
            .map(str::to_owned)
            .with_context(|| format!("{} didn't say where its folder is", self.spec.name))
    }

    /// Git's name for the copy at `path`. The port goes in the ssh command.
    fn url(&self, path: &str) -> String {
        let (user, host) = match self.target.destination.split_once('@') {
            Some((user, host)) => (format!("{user}@"), host),
            None => (String::new(), self.target.destination.as_str()),
        };
        // An IPv6 address, whose colons would end the host too early.
        if host.contains(':') {
            format!("{user}[{host}]:{path}")
        } else {
            format!("{user}{host}:{path}")
        }
    }

    /// Run git here with the copy as its remote.
    async fn git(&self, args: &[&str]) -> Result<()> {
        let ssh = self.ssh.command_line(&self.target);
        let env = self.ssh.environment();
        match git::git_over_ssh(&self.worktree, &ssh, &env, args).await {
            Ok(_) => Ok(()),
            // The copy was made a moment ago on this connection's settings,
            // so what fails now is the way there, unless git says why.
            Err(error) => {
                let said = format!("{error:#}");
                if said.contains("Could not read from remote repository")
                    || said.contains("the remote end hung up")
                    || said.contains("early EOF")
                {
                    Err(self.lose(&said))
                } else {
                    Err(error.context(format!("Could not copy files to {}", self.spec.name)))
                }
            }
        }
    }

    /// `git <service>` on the machine, with its login's `PATH` and `HOME`
    /// and nothing else. Git adds the copy's path, quoted.
    fn service(service: &str) -> String {
        format!(
            "sh -lc 'exec env -i PATH=\"$PATH\" HOME=\"$HOME\" LANG=C LC_ALL=C \
             GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null git {service} \"$0\"'"
        )
    }

    async fn run_in(&self, command: &str, cwd: Option<&Path>, log: &Path) -> Result<MachineRun> {
        let _turn = self.turn.lock().await;
        let mut folder = self.prefix.clone();
        if let Some(cwd) = cwd {
            ensure!(
                cwd.components()
                    .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
                "The folder must be inside the task's own"
            );
            folder.push(cwd);
        }
        let folder = folder
            .to_str()
            .context("The folder's name isn't UTF-8")?
            .to_owned();
        let own = self.own();
        let sent = git::snapshot(&self.worktree, &own).await?;
        let path = self.prepare().await?;
        let url = self.url(&path);
        self.git(&[
            "push",
            "--quiet",
            "--force",
            "--no-verify",
            "--no-signed",
            "--recurse-submodules=no",
            "--receive-pack",
            &Self::service("receive-pack"),
            &url,
            &format!("{sent}:{SENT}"),
        ])
        .await?;

        let script = self.script(command, &folder);
        let (exit_code, left) = self.carry_out(&script, log).await?;
        let mut changed = false;
        if self.bring_back {
            let left = left.with_context(|| {
                format!(
                    "The command ended on {} with exit {exit_code}, but what it changed \
                     couldn't be kept there",
                    self.spec.name
                )
            })?;
            let tree = |commit: &str| format!("{commit}^{{tree}}");
            let ours = git::git(&self.worktree, &["rev-parse", &tree(&sent)]).await?;
            if left.tree != ours {
                self.git(&[
                    "-c",
                    "fetch.fsckObjects=true",
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--recurse-submodules=no",
                    "--upload-pack",
                    &Self::service("upload-pack"),
                    &url,
                    LEFT,
                ])
                .await?;
                let got = git::git(&self.worktree, &["rev-parse", &tree(&left.commit)]).await?;
                ensure!(got == left.tree, "The files that came back don't match");
                git::apply_change(&self.worktree, &sent, &left.commit, &own)
                    .await
                    .with_context(|| {
                        format!(
                            "What the command changed on {} doesn't fit the files here, which \
                             changed while it ran",
                            self.spec.name
                        )
                    })?;
                changed = true;
            }
        }
        Ok(MachineRun { exit_code, changed })
    }

    /// The script that puts the files sent in place, runs `command` in
    /// `folder` and keeps what it left.
    ///
    /// All of it is one group, which the shell reads whole before it starts.
    /// The rest of its input is the connection: when that closes, because
    /// the plan stopped or this computer went away, the command and all it
    /// started end.
    fn script(&self, command: &str, folder: &str) -> String {
        let keep = if self.bring_back {
            format!(
                "exec 2>/dev/null\n\
                   set -e\n\
                   cd \"$PLAN\"/{copy}\n\
                   git add --all\n\
                   TREE=$(git write-tree)\n\
                   LEFT=$(git commit-tree \"$TREE\" -m 'snout: files from a machine')\n\
                   git update-ref {LEFT} \"$LEFT\"\n\
                   printf '%s %s' \"$LEFT\" \"$TREE\"\n",
                copy = shell_quote(&self.copy),
            )
        } else {
            "true".to_owned()
        };
        format!(
            "{{\n\
             umask 077\n\
             {find}\
             exec 3<&0 4>&2 </dev/null\n\
             export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null\n\
             export GIT_AUTHOR_NAME=snout GIT_AUTHOR_EMAIL=snout@localhost\n\
             export GIT_COMMITTER_NAME=snout GIT_COMMITTER_EMAIL=snout@localhost\n\
             cd \"$PLAN\"/{copy} && git checkout --quiet --force --detach {SENT} \
               && git clean --quiet --force -d && cd ./{folder} || exit 1\n\
             run() {{ exec env -u GIT_CONFIG_NOSYSTEM -u GIT_CONFIG_GLOBAL \
               -u GIT_AUTHOR_NAME -u GIT_AUTHOR_EMAIL -u GIT_COMMITTER_NAME \
               -u GIT_COMMITTER_EMAIL PLAN_CACHE=\"$PLAN/cache\" \"$@\" 2>&1 3<&- 4>&-; }}\n\
             if command -v setsid >/dev/null 2>&1; then\n\
               run setsid sh -c {command} &\n\
               PID=$!\n\
             else\n\
               set -m\n\
               run sh -c {command} &\n\
               PID=$!\n\
               set +m\n\
             fi\n\
             ACTIVE=\"$PLAN/.snout-plan-active.$PID\"\n\
             : > \"$ACTIVE\"\n\
             ( cat <&3; kill -KILL \"-$PID\"; rm -f \"$ACTIVE\" ) >/dev/null 2>&1 4>&- &\n\
             WATCH=$!\n\
             wait \"$PID\"\n\
             CODE=$?\n\
             kill \"$WATCH\" >/dev/null 2>&1\n\
             kill -KILL \"-$PID\" >/dev/null 2>&1\n\
             rm -f \"$ACTIVE\"\n\
             KEPT=$({keep})\n\
             printf '\\n{ENDED}%s %s\\n' \"$CODE\" \"$KEPT\" >&4\n\
             exit 0\n\
             }}\n",
            find = find_plan(&self.spec.folder, &self.plan),
            copy = shell_quote(&self.copy),
            folder = shell_quote(folder),
            command = shell_quote(command),
        )
    }

    /// Run the script over ssh with the command's output going to `log`.
    /// Returns the command's exit code and what it left.
    async fn carry_out(&self, script: &str, log: &Path) -> Result<(i32, Option<Left>)> {
        let output = std::fs::File::create(log)
            .with_context(|| format!("Could not create {}", log.display()))?;
        let mut child = self
            .ssh
            .command(&self.target)
            .stdout(Stdio::from(output))
            .spawn()
            .context("Could not run ssh")?;
        // Kept open until the command ends: closing it ends the command.
        let mut input = child.stdin.take().context("ssh has no input")?;
        let send = async {
            // ssh may go before it reads; its error output says why.
            let _ = input.write_all(script.as_bytes()).await;
            let _ = input.flush().await;
            input
        };
        let (input, done) = tokio::join!(send, child.wait_with_output());
        drop(input);
        let done = done.context("Could not run ssh")?;
        let said = String::from_utf8_lossy(&done.stderr);
        let Some(ended) = said.lines().rev().find_map(|line| line.strip_prefix(ENDED)) else {
            if done.status.code() == Some(1) {
                bail!(
                    "Could not put the files in place on {}: {}",
                    self.spec.name,
                    said.trim()
                );
            }
            return Err(self.lose(&said));
        };
        let mut parts = ended.split_whitespace();
        let code = parts
            .next()
            .and_then(|code| code.parse().ok())
            .with_context(|| format!("{} didn't say how the command ended", self.spec.name))?;
        let id = |part: Option<&str>| {
            part.filter(|id| {
                matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .map(str::to_owned)
        };
        let left = match (id(parts.next()), id(parts.next())) {
            (Some(commit), Some(tree)) => Some(Left { commit, tree }),
            _ => None,
        };
        Ok((code, left))
    }
}

/// What a command left on the machine.
struct Left {
    commit: String,
    tree: String,
}

impl MachineFolder for RemoteCopy {
    fn machine(&self) -> &str {
        &self.spec.name
    }

    fn run<'a>(
        &'a self,
        command: &'a str,
        cwd: Option<&'a Path>,
        log: &'a Path,
    ) -> BoxFuture<'a, Result<MachineRun>> {
        Box::pin(self.run_in(command, cwd, log))
    }
}

impl SystemSshRunner {
    /// The environment `ssh` gets when git runs it.
    fn environment(&self) -> Vec<(String, OsString)> {
        let mut env = self.env().to_vec();
        env.push(("SSH_ASKPASS".to_owned(), OsString::from("false")));
        env.push(("SSH_ASKPASS_REQUIRE".to_owned(), OsString::from("force")));
        env
    }

    /// `ssh` with Snout's options as a shell command, for git to add the host
    /// and what to run there.
    fn command_line(&self, target: &ParsedHostTarget) -> String {
        let mut line = shell_quote(self.program());
        for arg in Self::options(target) {
            line.push(' ');
            line.push_str(&shell_quote(&arg));
        }
        line
    }
}

#[cfg(test)]
pub(crate) mod tests;
