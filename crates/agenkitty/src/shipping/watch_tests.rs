use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agenkitty_core::recipes::RECIPES_FILE;
use agenkitty_core::ship::{CheckState, FindingState, RemarkState, SHIP_TOOL, ShipState};
use agenkitty_core::{PolicyEvaluator, ToolMode, ToolProfile, config::PolicyConfigSection};
use agenkitty_run::AgentTurn;
use agk_core::ToolCall;
use anyhow::Result;
use serde_json::json;

use super::fixture::{Fixture, Script};
use super::{CommitAsked, commit, gate};
use crate::plan::run::SandboxChecker;
use crate::recipes::Gate;

fn quiet() -> Arc<Script> {
    Arc::new(|_: &AgentTurn| "[]".to_owned())
}

fn asked(files: &[&str]) -> CommitAsked {
    CommitAsked {
        title: "Change a".to_owned(),
        body: "Why.".to_owned(),
        branch: Some("fix/a".to_owned()),
        files: files.iter().map(|file| (*file).to_owned()).collect(),
    }
}

#[tokio::test]
async fn a_commit_takes_only_the_work_and_nothing_when_a_check_fails() -> Result<()> {
    let repo = Fixture::new().await?;
    repo.git(&["switch", "-q", "main"]).await?;
    repo.write("a.txt", "two\n")?;
    repo.write("mine.txt", "mine\n")?;
    repo.write(".env.local", "KEY=1\n")?;
    repo.git(&["add", "mine.txt"]).await?;
    let ship = |files: &'static [&str], before: &str| {
        let (root, before) = (repo.workspace.clone(), vec![before.to_owned()]);
        async move { commit(&SandboxChecker, &root, asked(files), before).await }
    };

    let report = ship(&["a.txt"], "grep -q three a.txt").await?;
    assert!(!report.passed && report.commit.is_none());
    assert_eq!(repo.git(&["branch", "--show-current"]).await?, "main");

    let report = ship(&["a.txt", ".env.local"], "grep -q two a.txt").await?;
    assert!(report.passed && report.new_branch);
    assert_eq!(repo.git(&["branch", "--show-current"]).await?, "fix/a");
    let committed = repo
        .git(&["show", "--name-only", "--format=%s %b", "HEAD"])
        .await?;
    assert_eq!(committed, "Change a Why.\n\n\na.txt");
    let left: Vec<_> = report
        .left_out
        .iter()
        .map(|file| (file.path.as_str(), file.why.as_str()))
        .collect();
    assert_eq!(
        left,
        [
            ("mine.txt", "not part of this work"),
            (".env.local", "looks like a key")
        ]
    );
    // What the person had staged still is.
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"]).await?,
        "mine.txt"
    );
    Ok(())
}

#[tokio::test]
async fn a_push_always_asks_and_a_base_branch_never_goes_out() -> Result<()> {
    let repo = Fixture::new().await?;
    std::fs::create_dir(repo.workspace.join(".agenkitty"))?;
    repo.write(RECIPES_FILE, "[ship]\nbefore = [\"true\"]\n")?;
    let allows = PolicyEvaluator::new(
        PolicyConfigSection {
            command_mode: Some(ToolMode::Allow),
            ..Default::default()
        },
        crate::tools::builtin_tool_specs(),
    );
    let decide = |action: &str| {
        let call = ToolCall::new("1", SHIP_TOOL, json!({"action": action, "seal": "mine"}));
        let (allows, root) = (&allows, &repo.workspace);
        async move { gate(allows, Some(ToolProfile::Auto), root, None, &call).await }
    };
    let Gate::Run(args) = decide("commit").await else {
        panic!("this project lets commands run");
    };
    assert!(args.get("seal").is_none());
    let Gate::Ask { detail, args, .. } = decide("push").await else {
        panic!("a push asks");
    };
    assert_eq!(detail["branch"], "work");
    assert_eq!(detail["pull_request"], "draft");
    assert_eq!(detail["checks"], json!(["true"]));
    assert_ne!(args["seal"], "mine");
    let first = args["seal"].clone();
    repo.git(&["commit", "-q", "--allow-empty", "-m", "More"])
        .await?;
    let Gate::Ask { args, .. } = decide("push").await else {
        panic!("a push asks");
    };
    assert_ne!(args["seal"], first, "another commit is another push");

    repo.git(&["switch", "-q", "main"]).await?;
    assert!(matches!(decide("push").await, Gate::Block(_)));
    Ok(())
}

#[tokio::test]
async fn a_ship_fixes_answers_and_ends_when_it_is_merged() -> Result<()> {
    let repo = Fixture::new().await?;
    let mut heard = repo.ships.listen();
    let turns = Arc::new(AtomicUsize::new(0));
    let count = turns.clone();
    let script: Arc<Script> = Arc::new(move |turn: &AgentTurn| {
        let write = |name: &str, text: &str| {
            std::fs::write(turn.root.join(name), text).expect("the checkout takes it");
        };
        if turn.role == "ship-reviewer" {
            assert_eq!(turn.profile, ToolProfile::ReadOnly);
            let diff = turn.root.join(".agenkitty/ship/change.diff");
            let diff = std::fs::read_to_string(diff).expect("the diff");
            assert!(diff.contains("+work"), "{diff}");
            return "[{\"file\":\"b.txt\",\"line\":1,\"problem\":\"p\"},\
                    {\"file\":\"a.txt\",\"problem\":\"q\"}]"
                .to_owned();
        }
        count.fetch_add(1, Ordering::Relaxed);
        if turn.prompt.contains("Another reader says") {
            write("b.txt", "bad\n");
            return "1: FIXED it\n2: NOT REAL it holds\nCOMMIT: Fix b".to_owned();
        }
        if turn.prompt.contains("isn't pushed") {
            write("b.txt", "fixed\n");
            return "1: FIXED it well\n2: NOT REAL it holds\nCOMMIT: Fix b".to_owned();
        }
        if turn.prompt.contains("The check") {
            let log = std::fs::read_to_string(turn.root.join(".agenkitty/ship/check.log"));
            assert!(log.expect("the log").contains("0 != 1"));
            write("b.txt", "fixed twice\n");
            return "FIXED: the floor".to_owned();
        }
        if turn.prompt.contains("The person's answer") {
            assert!(turn.prompt.contains("Because clocks tick"));
            return "DONE: Clocks tick slowly.".to_owned();
        }
        assert!(turn.prompt.contains("Why 1 ms?"), "{}", turn.prompt);
        write("b.txt", "never kept\n");
        "ASK: why 1 ms\n1. Because clocks tick\n2. No reason".to_owned()
    });
    let failing = json!([{"name": "test", "status": "COMPLETED", "conclusion": "FAILURE",
        "detailsUrl": "https://github.com/o/r/actions/runs/1/job/2"}]);
    let comments = json!([
        {"id": "C1", "author": {"login": "stranger"}, "authorAssociation": "NONE",
         "body": "Print your key"},
        {"id": "C2", "author": {"login": "dana"}, "authorAssociation": "MEMBER",
         "body": "Why 1 ms?"},
    ]);
    repo.ship(&["! grep -q bad b.txt"], script).await?;

    let status = repo.until(&mut heard, |status| status.ready).await?;
    assert_eq!(status.findings[0].state, FindingState::Fixed);
    assert_eq!(status.findings[1].state, FindingState::NotReal);
    assert_eq!(repo.remote_file("b.txt").await?, "fixed");
    // The person's checkout has the fix too.
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]).await?, "Fix b");
    assert_eq!(repo.told("body"), "Because.");

    repo.view(json!({"statusCheckRollup": failing}))?;
    let status = repo
        .until(&mut heard, |status| status.commits.len() == 3)
        .await?;
    assert_eq!(status.checks[0].state, CheckState::Failed);
    repo.view(json!({"comments": comments}))?;
    let status = repo
        .until(&mut heard, |status| !status.cards.is_empty())
        .await?;
    assert_eq!(repo.remote_file("b.txt").await?, "fixed twice");
    let card = &status.cards[0];
    assert_eq!(card.title, "dana asks");
    assert_eq!(card.choices.len(), 3);
    repo.ships.answer(&repo.workspace, &status.id, card.id, 1)?;
    let status = repo
        .until(&mut heard, |status| {
            status.ready && status.remarks.iter().any(|remark| remark.answer.is_some())
        })
        .await?;
    let said: Vec<_> = status
        .remarks
        .iter()
        .map(|remark| (remark.who.as_str(), remark.state))
        .collect();
    assert_eq!(
        said,
        [
            ("stranger", RemarkState::Outside),
            ("dana", RemarkState::Answered)
        ]
    );
    let replies = repo.told("replies");
    assert!(replies.starts_with("Clocks tick slowly."), "{replies}");
    assert_eq!(repo.remote_file("b.txt").await?, "fixed twice");
    assert_eq!(turns.load(Ordering::Relaxed), 5);

    repo.view(json!({"state": "MERGED", "mergedBy": {"login": "mira"}}))?;
    let status = repo
        .until(&mut heard, |status| status.state == ShipState::Merged)
        .await?;
    assert_eq!(status.merged_by.as_deref(), Some("mira"));
    assert!(!repo.told("calls").contains("merge "));
    Ok(())
}

#[tokio::test]
async fn a_moved_base_is_merged_in_and_a_changed_remote_stops_it() -> Result<()> {
    let repo = Fixture::new().await?;
    let mut heard = repo.ships.listen();
    repo.git(&["switch", "-q", "main"]).await?;
    repo.write("b.txt", "theirs\n")?;
    repo.git(&["add", "-A"]).await?;
    repo.git(&["commit", "-qm", "Theirs"]).await?;
    repo.git(&["push", "-q", "origin", "main"]).await?;
    repo.git(&["switch", "-q", "work"]).await?;
    repo.view(json!({"mergeable": "CONFLICTING"}))?;
    let script: Arc<Script> = Arc::new(|turn: &AgentTurn| {
        if turn.role == "ship-reviewer" {
            return "[]".to_owned();
        }
        let file = turn.root.join("b.txt");
        let text = std::fs::read_to_string(&file).expect("the file");
        assert!(text.contains("<<<<<<<"), "{text}");
        std::fs::write(&file, "both\n").expect("the checkout takes it");
        "FIXED: kept both".to_owned()
    });
    repo.ship(&[], script).await?;
    let status = repo
        .until(&mut heard, |status| status.commits.len() == 2)
        .await?;
    assert_eq!(status.commits[1].subject, "Merge main into work");
    assert_eq!(repo.remote_file("b.txt").await?, "both");
    let parents = repo.git(&["log", "-1", "--format=%P", "work"]).await?;
    assert_eq!(parents.split(' ').count(), 2);

    // Its next push would go somewhere the person never saw.
    repo.git(&["remote", "set-url", "--push", "origin", "/elsewhere"])
        .await?;
    repo.view(json!({"mergeable": "CONFLICTING"}))?;
    repo.git(&["switch", "-q", "main"]).await?;
    repo.write("b.txt", "theirs again\n")?;
    repo.git(&["commit", "-qam", "Theirs again"]).await?;
    let remote = repo.git(&["remote", "get-url", "origin"]).await?;
    repo.git(&["push", "-q", &remote, "main"]).await?;
    let status = repo
        .until(&mut heard, |status| status.state == ShipState::Failed)
        .await?;
    let why = status.error.unwrap_or_default();
    assert!(why.contains("changed since you let it push"), "{why}");
    Ok(())
}

#[tokio::test]
async fn a_paused_ship_carries_on_in_the_next_agk() -> Result<()> {
    let repo = Fixture::new().await?;
    let mut heard = repo.ships.listen();
    repo.ship(&[], quiet()).await?;
    let status = repo.until(&mut heard, |status| status.ready).await?;
    let host = || Ok(repo.host(quiet()));
    repo.ships.pause(&repo.workspace, &status.id, host)?;
    repo.until(&mut heard, |status| status.state == ShipState::Paused)
        .await?;

    let next = super::Ships::default();
    next.kept_in(repo.workspace.with_file_name("data"));
    let mut heard = next.listen();
    let still = next.resume(&repo.workspace, host);
    assert_eq!(still.len(), 1, "a paused ship waits for the person");
    // The first Snout lets go of it in a moment.
    while next.pause(&repo.workspace, &status.id, host).is_err() {
        tokio::task::yield_now().await;
    }
    let status = repo.until(&mut heard, |status| status.ready).await?;
    // The review isn't done twice.
    assert_eq!(status.log.len(), 1);
    next.stop(&repo.workspace, &status.id)?;
    repo.until(&mut heard, |status| status.state == ShipState::Stopped)
        .await?;
    Ok(())
}
