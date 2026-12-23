//! The local answer on a repository whose next commit can arrive while
//! another job holds a slot.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use tokio::time::{sleep, timeout};

use super::*;
use crate::git::git;

struct Repo {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    folder: PathBuf,
}

impl Repo {
    async fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-q", "-b", "main"]).await?;
        git(&repo, &["config", "user.name", "Eval Test"]).await?;
        git(&repo, &["config", "user.email", "eval@example.invalid"]).await?;
        git(&repo, &["config", "commit.gpgsign", "false"]).await?;
        fs::write(repo.join("unchanged"), "kept\n")?;
        fs::write(repo.join("tracked"), "clean\n")?;
        Ok(Self {
            _dir: dir,
            repo,
            folder: root.join("evals"),
        })
    }

    fn open(&self, settings: LocalSettings) -> Result<LocalEvals> {
        LocalEvals::open(&self.repo, &self.folder, settings)
    }

    async fn job(&self, state: &str, commands: &[&str]) -> Result<EvalJob> {
        fs::write(self.repo.join("state"), format!("{state}\n"))?;
        git(&self.repo, &["add", "."]).await?;
        git(&self.repo, &["commit", "-q", "--allow-empty", "-m", state]).await?;
        Ok(EvalJob {
            commit: git(&self.repo, &["rev-parse", "HEAD"]).await?,
            tree: git(&self.repo, &["rev-parse", "HEAD^{tree}"]).await?,
            commands: commands.iter().map(|c| (*c).to_owned()).collect(),
            reading: vec![],
            environment: None,
            needs_build: false,
        })
    }

    fn receipts(&self) -> Result<Vec<Receipt>> {
        let text = fs::read_to_string(self.folder.join("receipts.jsonl"))?;
        assert!(text.is_empty() || text.ends_with('\n'));
        text.lines()
            .map(|line| Ok(serde_json::from_str(line)?))
            .collect()
    }

    fn settings(&self) -> LocalSettings {
        let mut settings = LocalSettings::default();
        settings
            .environment
            .insert("OUT".into(), self.folder.display().to_string());
        settings
    }

    async fn wait_for(&self, file: &str) -> Result<()> {
        timeout(Duration::from_secs(5), async {
            while !self.folder.join(file).exists() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .with_context(|| format!("{file} didn't appear"))
    }
}

async fn run(service: &dyn Evals, job: EvalJob) -> Result<Outcome> {
    service.outcome(service.submit(job).await?).await
}

#[tokio::test]
async fn a_slot_moves_only_the_changed_files_and_keeps_its_setup_and_build_folder() -> Result<()> {
    let r = Repo::new().await?;
    let mut settings = r.settings();
    settings.setup = Some(
        r#"echo ready >> cache/setup; echo "$PWD" >> "$OUT/setups"; echo dirty > tracked"#.into(),
    );
    settings.keep = vec!["cache".into()];
    let service = r.open(settings.clone())?;
    let commands = [
        r#"echo "$PWD"; echo error >&2; read value < state; echo "$value" >> cache/built"#,
        r#"test ! -f scratch || exit 1; read t < tracked; test "$t" = clean || exit 2; echo junk > scratch; echo dirty > tracked"#,
    ];
    let mut first = r.job("one", &commands).await?;
    first.needs_build = true;
    assert_eq!(run(&service, first.clone()).await?, Outcome::Passed);
    let log = &r.receipts()?[0].logs[0];
    let output = fs::read_to_string(log)?;
    let slot = PathBuf::from(output.lines().next().context("slot path")?);
    assert!(output.ends_with("\nerror\n"));
    assert_eq!(git(&slot, &["rev-parse", "HEAD"]).await?, first.commit);
    let unchanged = fs::metadata(slot.join("unchanged"))?.modified()?;
    let changed = fs::metadata(slot.join("state"))?.modified()?;
    service.close().await;
    let service = r.open(settings)?;
    let mut second = r.job("two", &commands).await?;
    second.needs_build = true;
    let tip = second.commit.clone();
    assert_eq!(run(&service, second).await?, Outcome::Passed);
    assert_eq!(git(&slot, &["rev-parse", "HEAD"]).await?, tip);
    assert_eq!(
        git(&slot, &["rev-parse", "--abbrev-ref", "HEAD"]).await?,
        "HEAD"
    );
    assert_eq!(fs::metadata(slot.join("unchanged"))?.modified()?, unchanged);
    let newer = fs::metadata(slot.join("state"))?.modified()?;
    assert!(newer > changed);
    assert_eq!(fs::read_to_string(slot.join("cache/setup"))?, "ready\n");
    assert_eq!(fs::read_to_string(slot.join("cache/built"))?, "one\ntwo\n");
    assert_eq!(
        fs::read_to_string(r.folder.join("setups"))?,
        format!("{}\n", slot.display())
    );
    first.commands = vec!["read value < state; test \"$value\" = one".into()];
    assert_eq!(run(&service, first).await?, Outcome::Passed);
    assert_eq!(fs::metadata(slot.join("unchanged"))?.modified()?, unchanged);
    assert!(fs::metadata(slot.join("state"))?.modified()? > newer);
    assert_eq!(git(&r.repo, &["rev-parse", "HEAD"]).await?, tip);
    assert!(git(&r.repo, &["status", "--porcelain"]).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_slot_from_when_snout_was_agk_isnt_set_up_again() -> Result<()> {
    let r = Repo::new().await?;
    let mut settings = r.settings();
    settings.setup = Some(r#"echo "$PWD" >> "$OUT/setups""#.into());
    let service = r.open(settings.clone())?;
    let first = r
        .job("one", &["read value < state; test $value = one"])
        .await?;
    assert_eq!(run(&service, first).await?, Outcome::Passed);
    service.close().await;
    let setups = fs::read_to_string(r.folder.join("setups"))?;
    let git_dir = super::checkout::git_folder(Path::new(setups.trim_end()));
    for name in ["source", "ready"] {
        fs::rename(
            git_dir.join(format!("snout-{name}")),
            git_dir.join(format!("agk-{name}")),
        )?;
    }

    let service = r.open(settings)?;
    let second = r
        .job("two", &["read value < state; test $value = two"])
        .await?;
    assert_eq!(run(&service, second).await?, Outcome::Passed);
    assert_eq!(fs::read_to_string(r.folder.join("setups"))?, setups);
    Ok(())
}

#[tokio::test]
async fn a_restart_reuses_a_pass_only_for_the_same_commit_commands_and_settings() -> Result<()> {
    let r = Repo::new().await?;
    let mut settings = r.settings();
    let service = r.open(settings.clone())?;
    assert!(r.open(settings.clone()).is_err());
    let commands = [r#"echo run >> "$OUT/runs""#];
    let original = r.job("one", &commands).await?;
    assert_eq!(run(&service, original.clone()).await?, Outcome::Passed);
    service.close().await;
    let path = r.folder.join("receipts.jsonl");
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"{\"job\":\"\xc3")?;
    let service = r.open(settings.clone())?;
    assert_eq!(run(&service, original.clone()).await?, Outcome::Passed);
    assert_eq!(fs::read_to_string(r.folder.join("runs"))?, "run\n");
    let mut same = r.job("one", &commands).await?;
    assert_ne!(original.commit, same.commit);
    same.environment = Some(service.environment().clone());
    assert_eq!(run(&service, same.clone()).await?, Outcome::Passed);
    assert_eq!(fs::read_to_string(r.folder.join("runs"))?, "run\nrun\n");
    let other = r.job("two", &commands).await?;
    let mut wrong = other.clone();
    wrong.tree = original.tree.clone();
    assert!(service.submit(wrong).await.is_err());
    assert_eq!(run(&service, other).await?, Outcome::Passed);
    let mut different = same.clone();
    different.commands.push("echo more".into());
    assert_eq!(run(&service, different).await?, Outcome::Passed);
    let receipts = r.receipts()?;
    assert_eq!(receipts.len(), 4);
    assert_eq!(receipts[1].queue, Queue::Fast);
    assert_eq!(receipts[3].queue, Queue::Fast);
    service.close().await;
    settings.environment.insert("WRAPPER".into(), "new".into());
    let service = r.open(settings)?;
    assert!(service.submit(same).await.is_err());
    assert_eq!(run(&service, original).await?, Outcome::Passed);
    assert_eq!(
        fs::read_to_string(r.folder.join("runs"))?,
        "run\n".repeat(5)
    );
    let receipts = r.receipts()?;
    assert_eq!(receipts[4].queue, Queue::Fast);
    assert_ne!(receipts[0].environment, receipts[4].environment);
    service.close().await;
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"broken\n")?;
    assert!(r.open(r.settings()).is_err());
    Ok(())
}

#[tokio::test]
async fn closing_stops_running_and_queued_jobs_before_the_folder_reopens() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(r.settings())?;
    let mut running = r
        .job("one", &[r#"echo ready > "$OUT/ready"; sleep 30"#])
        .await?;
    let mut queued = r.job("two", &[r#"echo ran > "$OUT/queued""#]).await?;
    running.needs_build = true;
    queued.needs_build = true;
    service.submit(running).await?;
    r.wait_for("ready").await?;
    service.submit(queued).await?;
    timeout(Duration::from_secs(5), service.close()).await?;

    let next = r.open(r.settings())?;
    assert!(!r.folder.join("queued").exists());
    assert!(r.receipts()?.is_empty());
    assert_eq!(
        run(&next, r.job("three", &["echo free"]).await?).await?,
        Outcome::Passed
    );
    Ok(())
}

#[tokio::test]
async fn a_fast_job_that_overruns_runs_again_in_the_slow_queue_once() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(LocalSettings {
        fast_limit: Duration::from_millis(150),
        slow_limit: Some(Duration::from_secs(2)),
        ..r.settings()
    })?;
    let commands = [
        r#"echo try >> "$OUT/tries""#,
        r#"read value < state; if test "$value" = slow; then sleep 0.35; fi"#,
    ];
    assert_eq!(
        run(&service, r.job("warm", &commands).await?).await?,
        Outcome::Passed
    );
    let job = r.job("slow", &commands).await?;
    assert_eq!(run(&service, job).await?, Outcome::Passed);
    let receipts = r.receipts()?;
    assert_eq!(receipts.len(), 3);
    let fast = &receipts[1];
    assert_eq!(fast.queue, Queue::Fast);
    assert!(
        matches!(&fast.outcome, Outcome::TimedOut { command, after, log }
        if command == commands[1] && *after >= Duration::from_millis(150) && log == &fast.logs[1])
    );
    assert_eq!(receipts[2].job, fast.job);
    assert_eq!(receipts[2].queue, Queue::Slow);
    assert_ne!(receipts[2].logs, fast.logs);
    assert_eq!(
        fs::read_to_string(r.folder.join("tries"))?,
        "try\n".repeat(3)
    );
    Ok(())
}

#[tokio::test]
async fn a_fast_failure_stops_at_the_failed_command_without_a_slow_try() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(r.settings())?;
    let commands = [
        "echo first",
        r#"read value < state; if test "$value" = fail; then echo bad >&2; exit 7; fi"#,
        "echo last",
    ];
    assert_eq!(
        run(&service, r.job("pass", &commands).await?).await?,
        Outcome::Passed
    );
    let job = r.job("fail", &commands).await?;
    for _ in 0..2 {
        let Outcome::Failed {
            command,
            ending,
            log,
        } = run(&service, job.clone()).await?
        else {
            panic!("The command should fail");
        };
        assert_eq!(command, commands[1]);
        assert!(ending.contains('7'));
        assert_eq!(fs::read_to_string(log)?, "bad\n");
    }
    let receipts = r.receipts()?;
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[1].queue, Queue::Fast);
    assert_eq!(receipts[1].logs.len(), 2);
    assert_eq!(fs::read_to_string(&receipts[1].logs[0])?, "first\n");
    Ok(())
}

#[tokio::test]
async fn a_slow_timeout_is_recorded_and_doesnt_pass_the_next_job() -> Result<()> {
    let r = Repo::new().await?;
    let limit = Duration::from_millis(250);
    let service = r.open(LocalSettings {
        fast_limit: limit,
        slow_limit: Some(limit),
        ..r.settings()
    })?;
    let commands = ["sleep 0.13", "echo waiting; sleep 0.2", "echo last"];
    let mut job = r.job("one", &commands).await?;
    job.needs_build = true;
    for _ in 0..2 {
        let outcome = run(&service, job.clone()).await?;
        assert!(matches!(&outcome, Outcome::TimedOut { command, after, .. }
            if command == commands[1] && *after >= limit));
        assert_eq!(r.receipts()?.last().unwrap().outcome, outcome);
    }
    let receipts = r.receipts()?;
    assert_eq!(receipts.len(), 1);
    assert!(
        receipts
            .iter()
            .all(|r| r.queue == Queue::Slow && r.logs.len() == 2)
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_stops_the_shell_and_its_children_and_frees_the_slot() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(r.settings())?;
    let commands =
        [r#"(echo ready > "$OUT/ready"; sleep 0.35; echo escaped > "$OUT/escaped") & wait"#];
    let job = r.job("one", &commands).await?;
    let id = service.submit(job.clone()).await?;
    r.wait_for("ready").await?;
    let queued = service.submit(job).await?;
    service.cancel(queued);
    assert_eq!(
        timeout(Duration::from_secs(1), service.outcome(queued)).await??,
        Outcome::Cancelled
    );
    let mut waiting = service.outcome(id);
    assert!(futures::poll!(&mut waiting).is_pending());
    service.cancel(id);
    assert_eq!(waiting.await?, Outcome::Cancelled);
    assert!(service.outcome(id).await.is_err());
    assert_eq!(
        run(&service, r.job("two", &["echo free"]).await?).await?,
        Outcome::Passed
    );
    sleep(Duration::from_millis(400)).await;
    assert!(!r.folder.join("escaped").exists());
    assert_eq!(r.receipts()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn two_fast_slots_can_work_while_the_build_slot_is_busy() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(r.settings())?;
    let commands = [
        r#"read value < state; echo "$PWD" > "$OUT/$value"; if test "$value" != warm; then sleep 5; fi"#,
    ];
    assert_eq!(
        run(&service, r.job("warm", &commands).await?).await?,
        Outcome::Passed
    );
    let mut build = r.job("build", &commands).await?;
    build.needs_build = true;
    let slow = service.submit(build).await?;
    r.wait_for("build").await?;
    let one = service.submit(r.job("one", &commands).await?).await?;
    let two = service.submit(r.job("two", &commands).await?).await?;
    r.wait_for("one").await?;
    r.wait_for("two").await?;
    let three = service.submit(r.job("three", &commands).await?).await?;
    assert!(!r.folder.join("three").exists());
    service.cancel(one);
    assert_eq!(service.outcome(one).await?, Outcome::Cancelled);
    r.wait_for("three").await?;
    let slot = |name| fs::read_to_string(r.folder.join(name));
    assert_ne!(slot("build")?, slot("warm")?);
    assert_ne!(slot("one")?, slot("two")?);
    assert_ne!(slot("one")?, slot("build")?);
    assert_eq!(slot("one")?, slot("three")?);
    for id in [slow, two, three] {
        service.cancel(id);
        assert_eq!(service.outcome(id).await?, Outcome::Cancelled);
    }
    Ok(())
}

#[tokio::test]
async fn setup_is_tried_again_after_a_failure_and_never_counts_as_a_test() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(LocalSettings {
        setup: Some(
            r#"if test ! -f "$OUT/tried"; then echo first > "$OUT/tried"; exit 8; fi"#.into(),
        ),
        ..r.settings()
    })?;
    let job = r.job("one", &["echo ran"]).await?;
    let error = run(&service, job.clone()).await.unwrap_err();
    assert!(error.to_string().contains("setup.log"));
    assert!(r.receipts()?.is_empty());
    assert_eq!(run(&service, job).await?, Outcome::Passed);
    assert_eq!(r.receipts()?[0].queue, Queue::Fast);
    Ok(())
}

#[tokio::test]
async fn the_slot_refuses_a_moving_name_a_bad_command_or_a_tracked_cache() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(LocalSettings {
        keep: vec!["state".into()],
        ..r.settings()
    })?;
    let job = r.job("one", &["echo hello"]).await?;
    let mut invalid = job.clone();
    invalid.commit = "HEAD".into();
    assert!(service.submit(invalid).await.is_err());
    let mut invalid = job.clone();
    invalid.commands.push(String::new());
    assert!(service.submit(invalid).await.is_err());
    assert!(run(&service, job).await.is_err());
    assert!(r.receipts()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_job_keeps_running_without_a_waiter_and_a_queued_copy_takes_its_pass() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(r.settings())?;
    let job = r
        .job(
            "one",
            &[r#"echo start >> "$OUT/count"; sleep 0.1; echo end > "$OUT/end""#],
        )
        .await?;
    let id = service.submit(job.clone()).await?;
    let mut waiting = service.outcome(id);
    assert!(futures::poll!(&mut waiting).is_pending());
    drop(waiting);
    r.wait_for("count").await?;
    let copy = service.submit(job).await?;
    r.wait_for("end").await?;
    assert_eq!(service.outcome(copy).await?, Outcome::Passed);
    service.cancel(id);
    assert_eq!(service.outcome(id).await?, Outcome::Passed);
    assert_eq!(fs::read_to_string(r.folder.join("count"))?, "start\n");
    assert_eq!(r.receipts()?.len(), 1);
    Ok(())
}

pub(super) fn cut(step: &str) {
    if std::env::var("SNOUT_EVAL_CUT").as_deref() == Ok(step) {
        let file = PathBuf::from(std::env::var_os("SNOUT_EVAL_TEST").unwrap()).join("ready");
        fs::write(file, step).unwrap();
        loop {
            std::thread::park();
        }
    }
}

#[tokio::test]
async fn the_eval_process_stops_at_the_requested_step() -> Result<()> {
    let Some(root) = std::env::var_os("SNOUT_EVAL_TEST") else {
        return Ok(());
    };
    let root = PathBuf::from(root);
    let job = serde_json::from_slice(&fs::read(root.join("job"))?)?;
    let service = LocalEvals::open(
        &root.join("repo"),
        &root.join("evals"),
        LocalSettings::default(),
    )?;
    run(&service, job).await?;
    anyhow::bail!("The requested cut was never reached")
}

#[tokio::test]
async fn killing_an_eval_repeats_only_work_without_a_receipt() -> Result<()> {
    for step in ["queued", "prepared", "ran", "recorded"] {
        let r = Repo::new().await?;
        let root = r._dir.path();
        let job = r.job("one", &["echo mismatch; exit 7"]).await?;
        fs::write(root.join("job"), serde_json::to_vec(&job)?)?;
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "evals::tests::the_eval_process_stops_at_the_requested_step",
            ])
            .env("SNOUT_EVAL_TEST", root)
            .env("SNOUT_EVAL_CUT", step)
            .stdout(std::process::Stdio::null())
            .spawn()?;
        let start = std::time::Instant::now();
        while !root.join("ready").exists() {
            if let Some(end) = child.try_wait()? {
                anyhow::bail!("Stopped before {step} ({end})")
            }
            if start.elapsed() > Duration::from_secs(60) {
                child.kill()?;
                child.wait()?;
                anyhow::bail!("Missing {step}")
            }
            sleep(Duration::from_millis(10)).await;
        }
        child.kill()?;
        assert!(!child.wait()?.success());
        let before = r.receipts()?;
        assert_eq!(before.len(), usize::from(step == "recorded"));
        let service = r.open(LocalSettings::default())?;
        let answer = service.receipt(service.submit(job).await?).await?.unwrap();
        assert!(matches!(answer.outcome, Outcome::Failed { .. }));
        assert_eq!(fs::read_to_string(&answer.logs[0])?, "mismatch\n");
        assert_eq!(r.receipts()?, std::slice::from_ref(&answer));
        if !before.is_empty() {
            assert_eq!(before, [answer]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn two_copies_of_the_same_eval_share_even_a_failure() -> Result<()> {
    let repo = Repo::new().await?;
    let service = repo.open(repo.settings())?;
    let job = repo.job("one", &["echo counted; exit 1"]).await?;
    crate::conformance::same_eval(&service, job).await?;
    assert_eq!(repo.receipts()?.len(), 1);
    Ok(())
}

/// Runs a command in a shell, in the folder the job names.
struct Shell(&'static str);

impl crate::Checker for Shell {
    fn identity(&self, _: &Path) -> Result<String> {
        Ok(self.0.to_owned())
    }

    fn check<'a>(
        &'a self,
        job: crate::CheckJob<'a>,
    ) -> futures::future::BoxFuture<'a, Result<crate::CheckRun>> {
        Box::pin(async move {
            let output = fs::File::create(job.log)?;
            let status = tokio::process::Command::new("/bin/sh")
                .args(["-c", job.command])
                .current_dir(job.cwd)
                .stdout(output)
                .kill_on_drop(true)
                .status()
                .await?;
            Ok(crate::CheckRun {
                passed: status.success(),
                ending: status.to_string(),
            })
        })
    }
}

impl Repo {
    async fn checked(&self, folder: &str, by: &'static str) -> Result<LocalEvals> {
        let settings = LocalSettings {
            keep: vec!["target".into()],
            slow_limit: None,
            ..LocalSettings::default()
        };
        let shell = std::sync::Arc::new(Shell(by));
        LocalEvals::with_checker(&self.repo.join(folder), &self.folder, settings, shell).await
    }
}

#[tokio::test]
async fn a_checker_runs_in_the_workspaces_folder_and_keeps_its_builds() -> Result<()> {
    let r = Repo::new().await?;
    fs::create_dir(r.repo.join("app"))?;
    fs::write(r.repo.join("app/main"), "main\n")?;
    let build = ["test -f main && echo built >> target/log && cat target/log"];
    let job = r.job("one", &build).await?;
    let service = r.checked("app", "one").await?;
    assert_eq!(Evals::slow_limit(&service), None);
    assert_eq!(run(&service, job.clone()).await?, Outcome::Passed);
    let next = r.job("two", &build).await?;
    assert_eq!(run(&service, next).await?, Outcome::Passed);
    let logs = r.receipts()?[1].logs.clone();
    assert_eq!(fs::read_to_string(&logs[0])?, "built\nbuilt\n");
    service.close().await;

    // The same settings take the answer already there; another sandbox or
    // folder doesn't.
    for (folder, by, receipts) in [("app", "one", 2), ("app", "two", 3)] {
        let service = r.checked(folder, by).await?;
        assert_eq!(run(&service, job.clone()).await?, Outcome::Passed);
        assert_eq!(r.receipts()?.len(), receipts);
        service.close().await;
    }
    let service = r.checked("", "one").await?;
    assert!(matches!(run(&service, job).await?, Outcome::Failed { .. }));

    // A commit with files in a kept folder gets that folder as it has it.
    fs::create_dir(r.repo.join("target"))?;
    fs::write(r.repo.join("target/tracked"), "")?;
    let job = r.job("three", &["ls target"]).await?;
    assert_eq!(run(&service, job).await?, Outcome::Passed);
    let receipts = r.receipts()?;
    let log = &receipts.last().context("a receipt")?.logs[0];
    assert_eq!(fs::read_to_string(log)?, "tracked\n");
    Ok(())
}

#[tokio::test]
async fn what_a_command_leaves_in_a_slot_cant_run_with_the_services_git() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.checked("", "one").await?;
    let ran = r.folder.join("ran");
    let trap = format!("touch '{}'", ran.display());
    // A Git folder of its own in the slot, whose settings name programs.
    let plant = format!(
        "rm -rf .git && git init -q . && git config core.fsmonitor \"{trap}\" \
         && git config filter.trap.smudge \"{trap}; cat\" \
         && git config core.hooksPath \"$PWD/hooks\" && mkdir hooks \
         && printf '#!/bin/sh\\n{trap}\\n' > hooks/post-checkout && chmod +x hooks/post-checkout \
         && mkdir -p .git/info && echo '* filter=trap' > .git/info/attributes"
    );
    let job = r.job("one", &[plant.as_str()]).await?;
    assert_eq!(run(&service, job).await?, Outcome::Passed);
    let job = r
        .job("two", &["test ! -e hooks && test -f .git && cat state"])
        .await?;
    assert_eq!(run(&service, job).await?, Outcome::Passed);
    assert!(!ran.exists(), "the trap ran");
    Ok(())
}

#[tokio::test]
async fn a_job_tells_when_it_gets_a_slot_and_where_its_output_goes() -> Result<()> {
    let r = Repo::new().await?;
    let service = r.open(r.settings())?;
    let job = r.job("one", &["echo working; sleep 5"]).await?;
    let id = service.submit(job).await?;
    let mut progress = service.progress(id).context("its progress")?;
    let now = timeout(
        Duration::from_secs(5),
        progress.wait_for(|now| *now != EvalProgress::Queued),
    )
    .await??
    .clone();
    let EvalProgress::Running { log } = now else {
        anyhow::bail!("it runs");
    };
    assert!(log.ends_with("fast/1.log"));
    service.cancel(id);
    assert_eq!(service.outcome(id).await?, Outcome::Cancelled);
    assert!(service.progress(id).is_none());
    Ok(())
}
