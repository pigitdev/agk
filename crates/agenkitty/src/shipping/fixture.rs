//! A repository with a remote, a `gh` that answers from files, and agents
//! that do what a test says.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agenkitty_core::ToolProfile;
use agenkitty_core::recipes::PullRequest;
use agenkitty_core::ship::{ShipState, ShipStatus};
use agenkitty_run::git::git;
use agenkitty_run::{AgentHarness, AgentReply, AgentTurn, TurnEvents};
use agk_core::ThinkingLevel;
use anyhow::{Context as _, Result};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::push::Outgoing;
use super::{Gh, PushAsked, Pushed, ShipHost, ShipSession, Ships, push};
use crate::plan::run::SandboxChecker;

const GH: &str = r#"#!/bin/sh
echo "$*" >> "$FAKE/calls"
head=$(git --git-dir="$FAKE/remote.git" rev-parse refs/heads/work 2>/dev/null)
case "$1 $2" in
  "pr list") echo "[]" ;;
  "pr create") cat > "$FAKE/body"; echo "https://github.com/o/r/pull/7" ;;
  "pr view") sed "s/@HEAD@/$head/" "$FAKE/view.json" ;;
  "pr comment") cat >> "$FAKE/replies" ;;
  "api --paginate") echo "[]" ;;
  "run view") echo "test_floor failed: 0 != 1" ;;
  "run rerun") ;;
  *) echo "no such command" >&2; exit 1 ;;
esac
"#;

pub(super) type Script = dyn Fn(&AgentTurn) -> String + Send + Sync;

struct Scripted(Arc<Script>);

impl AgentHarness for Scripted {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        _events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            Ok(AgentReply {
                text: (self.0)(&turn),
                thread: format!("t-{}", turn.role),
                goal: None,
            })
        })
    }
}

pub(super) struct Fixture {
    dir: tempfile::TempDir,
    pub workspace: PathBuf,
    pub ships: Ships,
}

impl Fixture {
    /// `work` is checked out, one commit ahead of `main`, which the remote
    /// has.
    pub(super) async fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let workspace = root.join("repo");
        std::fs::create_dir(&workspace)?;
        let gh = root.join("gh");
        std::fs::write(&gh, GH)?;
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))?;
        }
        git(&root, &["init", "-q", "--bare", "-b", "main", "remote.git"]).await?;
        git(&workspace, &["init", "-q", "-b", "main"]).await?;
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            git(&workspace, &["config", key, value]).await?;
        }
        let remote = root.join("remote.git");
        git(
            &workspace,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        )
        .await?;
        let fixture = Self {
            dir,
            workspace,
            ships: Ships::default(),
        };
        fixture.ships.kept_in(root.join("data"));
        fixture.write("a.txt", "one\n")?;
        fixture.write(".gitignore", ".agenkitty/\n")?;
        fixture.git(&["add", "-A"]).await?;
        fixture.git(&["commit", "-qm", "init"]).await?;
        fixture.git(&["push", "-q", "origin", "main"]).await?;
        fixture.git(&["switch", "-q", "-c", "work"]).await?;
        fixture.write("b.txt", "work\n")?;
        fixture.git(&["add", "-A"]).await?;
        fixture.git(&["commit", "-qm", "Do the work"]).await?;
        fixture.view(json!({}))?;
        Ok(fixture)
    }

    pub(super) async fn git(&self, args: &[&str]) -> Result<String> {
        git(&self.workspace, args).await
    }

    pub(super) fn write(&self, name: &str, text: &str) -> Result<()> {
        Ok(std::fs::write(self.workspace.join(name), text)?)
    }

    fn root(&self) -> &Path {
        self.workspace.parent().unwrap_or(self.dir.path())
    }

    /// What `gh` says of the pull request, with `changes` over a calm one.
    pub(super) fn view(&self, changes: Value) -> Result<()> {
        let mut view = json!({
            "number": 7, "url": "https://github.com/o/r/pull/7", "isDraft": false,
            "state": "OPEN", "mergedBy": null, "headRefOid": "@HEAD@", "reviewDecision": "",
            "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [], "comments": [], "reviews": [],
        });
        for (key, value) in changes.as_object().into_iter().flatten() {
            view[key] = value.clone();
        }
        // `gh` may read it at any moment.
        let next = self.root().join("view.next");
        std::fs::write(&next, view.to_string())?;
        Ok(std::fs::rename(next, self.root().join("view.json"))?)
    }

    /// What was asked of `gh`, or what a file of its holds.
    pub(super) fn told(&self, name: &str) -> String {
        std::fs::read_to_string(self.root().join(name)).unwrap_or_default()
    }

    pub(super) async fn remote_file(&self, name: &str) -> Result<String> {
        git(
            &self.root().join("remote.git"),
            &["show", &format!("work:{name}")],
        )
        .await
    }

    pub(super) fn gh(&self) -> Gh {
        let env = [
            (
                OsString::from("PATH"),
                std::env::var_os("PATH").unwrap_or_default(),
            ),
            (OsString::from("FAKE"), self.root().into()),
        ];
        Gh::new(self.root().join("gh"), env)
    }

    pub(super) fn host(&self, script: Arc<Script>) -> ShipHost {
        ShipHost {
            harness: Arc::new(Scripted(script)),
            checker: Arc::new(SandboxChecker),
            gh: self.gh(),
            reviewer: None,
            check_every: Duration::from_millis(20),
            limit: None,
        }
    }

    /// Push `work` as the tool does, and watch it.
    pub(super) async fn ship(&self, before: &[&str], script: Arc<Script>) -> Result<()> {
        let out = Outgoing::read(&self.workspace).await?;
        let asked = PushAsked {
            title: "Do the work".to_owned(),
            body: "Because.".to_owned(),
        };
        let report = push(&self.gh(), &self.workspace, asked, PullRequest::Ready, &out).await?;
        assert_eq!(report.note, None);
        self.ships.pushed(
            &self.workspace,
            Pushed {
                report,
                head: out.head,
                commits: out.commits,
                destination: out.destination,
                before: before.iter().map(|command| (*command).to_owned()).collect(),
            },
        );
        let session = ShipSession {
            id: "s".to_owned(),
            model: "mock/model".to_owned(),
            effort: ThinkingLevel::Off,
            profile: ToolProfile::Auto,
        };
        self.ships
            .start(&self.workspace, "work", session, self.host(script))
    }

    /// Follow the ship until `done`, and return it as it stands then.
    pub(super) async fn until(
        &self,
        heard: &mut tokio::sync::mpsc::UnboundedReceiver<ShipStatus>,
        done: impl Fn(&ShipStatus) -> bool,
    ) -> Result<ShipStatus> {
        let mut last = None;
        let waited = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(status) = heard.recv().await {
                if done(&status) {
                    return Some(status);
                }
                assert_ne!(status.state, ShipState::Failed, "{:?}", status.error);
                last = Some(status);
            }
            None
        })
        .await;
        waited
            .ok()
            .flatten()
            .with_context(|| format!("it never came to that: {last:#?}"))
    }
}
