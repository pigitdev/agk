//! The checks every answer to [`Workspaces`] must pass. A host runs
//! [`every_check`] against its own answer, as Snout runs it against
//! [`GitWorktrees`](crate::GitWorktrees) and
//! [`MemoryWorkspaces`](crate::MemoryWorkspaces).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use futures::future::BoxFuture;

use crate::workspaces::{Attempt, Completed, HostLog, Keep, Landed, Line, LineStart, Workspaces};

/// Work an answer kept, to read back.
#[derive(Clone, Copy, Debug)]
pub enum Kept<'a> {
    /// A try set aside under this name.
    Aside(&'a str),
    /// A try closed with [`Keep::Work`].
    Closed(Attempt),
}

/// One answer under test, with the person's checkout it works for.
pub struct Subject<W, P> {
    pub answer: W,
    /// The person's own checkout: a repository whose one commit holds
    /// `README.md`, reading "A test repository.\n", and nothing else.
    pub workspace: PathBuf,
    /// Whatever must live as long as the subject, such as its temporary
    /// folders.
    pub keep: P,
}

/// What the checks need from a host: a fresh answer each time, and a way to
/// read back what it kept.
pub trait Bench: Send + Sync {
    type Answer: Workspaces;
    type Keep: Send;

    /// A fresh answer and a fresh checkout for it.
    fn fresh(&self) -> BoxFuture<'_, Result<Subject<Self::Answer, Self::Keep>>>;

    /// The contents of `path` in work the answer kept, or `None` when it
    /// isn't there.
    fn kept<'a>(
        &'a self,
        subject: &'a Subject<Self::Answer, Self::Keep>,
        line: &'a Line,
        kept: Kept<'a>,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>>;

    /// What a call could change about the person's checkout besides its
    /// files, such as where its `HEAD` is and what its index holds.
    fn state<'a>(&'a self, workspace: &'a Path) -> BoxFuture<'a, Result<String>>;
}

/// Run every check, each on a fresh answer, and say which failed.
pub async fn every_check<B: Bench>(bench: &B) -> Result<()> {
    a_read_leaves_an_open_try_alone(bench).await?;
    a_checked_candidate_keeps_its_receipt(bench).await?;
    direct_work_keeps_its_folder_and_becomes_the_first_try(bench).await?;
    a_line_that_exists_refuses_to_begin_again(bench)
        .await
        .context("A line that exists refuses to begin again")?;
    a_folder_left_from_an_earlier_run_refuses_to_begin(bench)
        .await
        .context("A folder left from an earlier run refuses to begin")?;
    a_missing_line_refuses_to_be_adopted(bench)
        .await
        .context("A line that doesn't exist refuses to be adopted")?;
    work_landed_on_an_adopted_line_sits_on_what_was_there(bench)
        .await
        .context("Work landed on an adopted line sits on top of what was there")?;
    an_agents_folder_carries_from_one_try_to_the_next(bench)
        .await
        .context("An agent's folder carries from one try to the next, on the line as it is")?;
    opening_a_try_twice_keeps_its_folder_and_work(bench)
        .await
        .context("Opening a try twice gives the same folder with its work kept")?;
    a_try_that_changed_nothing_completes_with_nothing(bench)
        .await
        .context("A try that changed nothing completes with nothing")?;
    a_try_names_its_changes_before_and_after_they_land(bench)
        .await
        .context("A try names what changed and shows one diff")?;
    tries_on_different_files_land_as_one_change(bench)
        .await
        .context("Two tries on different files land as one change that holds both")?;
    tries_on_the_same_lines_conflict_and_change_nothing(bench)
        .await
        .context("Two tries on the same lines name the try and files, and change nothing")?;
    a_try_set_aside_is_kept_and_the_next_starts_from_the_line(bench)
        .await
        .context("A try set aside is reachable, and the next try starts from the line")?;
    closing_a_try_removes_its_folder(bench)
        .await
        .context("Closing a try removes its folder, and keeps its work when asked")?;
    the_lines_folder_shows_what_landed(bench)
        .await
        .context("The line's own folder shows what has landed")?;
    a_kept_fix_is_on_the_line(bench)
        .await
        .context("A fix kept in the line's folder is on the line")?;
    snouts_own_files_never_land(bench)
        .await
        .context("Files under .agenkitty never land")?;
    the_persons_checkout_is_untouched(bench)
        .await
        .context("The person's own checkout is untouched by every call")?;
    Ok(())
}

fn start(workspace: &Path, name: &str, key: &str) -> LineStart {
    LineStart {
        workspace: workspace.to_path_buf(),
        name: name.to_owned(),
        base: None,
        key: key.to_owned(),
        log: HostLog::discard(),
    }
}

fn first(task: u32) -> Attempt {
    Attempt::new(task, 1)
}

/// The first try at `task`, made by `agent`.
fn by(agent: u32, task: u32) -> Attempt {
    Attempt {
        agent: Some(agent),
        ..first(task)
    }
}

async fn begun<B: Bench>(bench: &B) -> Result<(Subject<B::Answer, B::Keep>, Line)> {
    let subject = bench.fresh().await?;
    let line = subject
        .answer
        .begin(&start(&subject.workspace, "plan/test", "test"))
        .await?;
    Ok((subject, line))
}

/// Open a try, write `files` in it and complete it, returning what it kept.
async fn tried(
    answer: &dyn Workspaces,
    line: &Line,
    attempt: Attempt,
    files: &[(&str, &str)],
) -> Result<Completed> {
    let place = answer.open(line, attempt).await?;
    for (path, contents) in files {
        let target = place.root.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(target, contents)?;
    }
    answer
        .complete(line, attempt, &format!("Task {}", attempt.task))
        .await
}

fn kept_something(completed: &Completed) -> bool {
    matches!(completed, Completed::Ready(Some(_)))
}

fn read(root: &Path, path: &str) -> Option<String> {
    std::fs::read_to_string(root.join(path)).ok()
}

async fn a_line_that_exists_refuses_to_begin_again<B: Bench>(bench: &B) -> Result<()> {
    let (subject, _) = begun(bench).await?;
    let again = subject
        .answer
        .begin(&start(&subject.workspace, "plan/test", "other"))
        .await;
    ensure!(again.is_err(), "the same line began twice");
    Ok(())
}

async fn a_folder_left_from_an_earlier_run_refuses_to_begin<B: Bench>(bench: &B) -> Result<()> {
    let (subject, _) = begun(bench).await?;
    let again = subject
        .answer
        .begin(&start(&subject.workspace, "plan/other", "test"))
        .await;
    ensure!(again.is_err(), "a line began in a folder already used");
    Ok(())
}

async fn a_missing_line_refuses_to_be_adopted<B: Bench>(bench: &B) -> Result<()> {
    let subject = bench.fresh().await?;
    let adopted = subject
        .answer
        .adopt(&start(&subject.workspace, "plan/missing", "missing"))
        .await;
    ensure!(adopted.is_err(), "a line that doesn't exist was adopted");
    Ok(())
}

async fn work_landed_on_an_adopted_line_sits_on_what_was_there<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    tried(&subject.answer, &line, first(1), &[("one.txt", "one\n")]).await?;
    subject.answer.land(&line, &[first(1)], "One").await?;
    subject.answer.close(&line, first(1), Keep::Nothing).await?;
    subject.answer.end(&line).await?;
    let adopted = subject
        .answer
        .adopt(&start(&subject.workspace, "plan/test", "again"))
        .await?;
    ensure!(adopted.name == line.name, "it adopted {}", adopted.name);
    let place = subject.answer.open(&adopted, first(2)).await?;
    ensure!(
        read(&place.root, "one.txt").as_deref() == Some("one\n"),
        "a try on the adopted line doesn't stand on what was there"
    );
    tried(&subject.answer, &adopted, first(2), &[("two.txt", "two\n")]).await?;
    let landed = subject.answer.land(&adopted, &[first(2)], "Two").await?;
    ensure!(
        matches!(
            landed,
            Landed::Taken {
                commit: Some(_),
                ..
            }
        ),
        "it landed as {landed:?}"
    );
    let tip = subject.answer.checkout(&adopted).await?;
    ensure!(
        read(&tip.root, "one.txt").as_deref() == Some("one\n")
            && read(&tip.root, "two.txt").as_deref() == Some("two\n"),
        "the adopted line lost what was on it, or didn't take the new work"
    );
    Ok(())
}

async fn an_agents_folder_carries_from_one_try_to_the_next<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let place = subject.answer.open(&line, by(7, 1)).await?;
    let other = subject.answer.open(&line, by(8, 2)).await?;
    ensure!(place != other, "two agents share a folder");
    tried(&subject.answer, &line, by(7, 1), &[("one.txt", "one\n")]).await?;
    subject.answer.land(&line, &[by(7, 1)], "One").await?;
    subject.answer.close(&line, by(7, 1), Keep::Nothing).await?;
    ensure!(
        subject.answer.find(&line, by(7, 1)).await?.is_none(),
        "a closed try is still found in its agent's folder"
    );
    let next = subject.answer.open(&line, by(7, 3)).await?;
    ensure!(
        next == place,
        "the agent's folder moved: {place:?}, then {next:?}"
    );
    ensure!(
        read(&next.root, "one.txt").as_deref() == Some("one\n"),
        "the agent's next try doesn't stand on the line as it is"
    );
    ensure!(
        subject.answer.find(&line, by(7, 3)).await? == Some(next),
        "the open try isn't found in its agent's folder"
    );
    Ok(())
}

async fn opening_a_try_twice_keeps_its_folder_and_work<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let place = subject.answer.open(&line, first(1)).await?;
    std::fs::write(place.root.join("half.txt"), "half\n")?;
    let again = subject.answer.open(&line, first(1)).await?;
    ensure!(
        again == place,
        "the try's folder moved: {place:?}, then {again:?}"
    );
    ensure!(
        read(&again.root, "half.txt").as_deref() == Some("half\n"),
        "the try's work went"
    );
    Ok(())
}

async fn a_try_that_changed_nothing_completes_with_nothing<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let completed = tried(&subject.answer, &line, first(1), &[]).await?;
    ensure!(
        completed == Completed::Ready(None),
        "it completed with {completed:?}"
    );
    Ok(())
}

async fn a_try_names_its_changes_before_and_after_they_land<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let answer = &subject.answer;
    let (one, two) = (by(1, 1), by(2, 2));
    let place = answer.open(&line, one).await?;
    answer.open(&line, two).await?;
    ensure!(
        answer.changed(&line, one).await?.is_empty(),
        "A fresh try has changes"
    );
    let path = Path::new("a file.txt");
    std::fs::write(place.root.join(path), "one\n")?;
    std::fs::write(place.root.join("README.md"), "new\n")?;
    answer.tools_ended(&line, one, &[]).await?;
    let check = |mut files: Vec<PathBuf>| -> Result<()> {
        files.sort();
        ensure!(
            files == [PathBuf::from("README.md"), path.to_path_buf()],
            "Wrong changed paths: {files:?}"
        );
        Ok(())
    };
    check(answer.changed(&line, one).await?)?;
    ensure!(
        answer.changed(&line, two).await?.is_empty(),
        "Another try saw the first try's changes as its own"
    );
    let working = answer.working(&line, two).await?;
    if working.is_empty() {
        ensure!(
            answer.show_working(&line, one, path).await.is_err(),
            "An unlisted change could be read"
        );
    } else {
        ensure!(
            working.iter().all(|w| w.attempt == one),
            "A working change names the wrong try"
        );
        check(working.into_iter().map(|w| w.path).collect())?;
        ensure!(
            answer.show_working(&line, one, path).await?.contains("one"),
            "The saved change doesn't read back"
        );
    }
    answer.complete(&line, one, "One").await?;
    check(answer.changed(&line, one).await?)?;
    let Landed::Taken {
        commit: Some(commit),
        files,
    } = answer.land(&line, &[one], "One").await?
    else {
        anyhow::bail!("The first try didn't land")
    };
    check(files)?;
    answer.close(&line, one, Keep::Nothing).await?;
    let diff = answer.show(&line, &commit, path).await?;
    ensure!(
        diff.contains("+one") && !diff.contains("+new"),
        "Expected one file's change: {diff}"
    );
    ensure!(
        answer.working(&line, two).await?.is_empty(),
        "A closed try still appears to be working"
    );
    Ok(())
}

async fn tries_on_different_files_land_as_one_change<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let one = tried(&subject.answer, &line, first(1), &[("one.txt", "one\n")]).await?;
    let two = tried(&subject.answer, &line, first(2), &[("two.txt", "two\n")]).await?;
    ensure!(
        kept_something(&one) && kept_something(&two),
        "a try kept nothing"
    );
    let landed = subject
        .answer
        .land(&line, &[first(1), first(2)], "Both")
        .await?;
    ensure!(
        matches!(
            landed,
            Landed::Taken {
                commit: Some(_),
                ..
            }
        ),
        "it landed as {landed:?}"
    );
    let place = subject.answer.checkout(&line).await?;
    ensure!(
        read(&place.root, "one.txt").as_deref() == Some("one\n")
            && read(&place.root, "two.txt").as_deref() == Some("two\n"),
        "the line doesn't hold both tries' work"
    );
    let history = subject.answer.history(&line).await?;
    ensure!(
        history.changes.lines().count() == 1,
        "it landed as more than one change: {history:?}"
    );
    Ok(())
}

async fn tries_on_the_same_lines_conflict_and_change_nothing<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let place = subject.answer.checkout(&line).await?;
    tried(&subject.answer, &line, first(1), &[("shared.txt", "one\n")]).await?;
    tried(&subject.answer, &line, first(2), &[("shared.txt", "two\n")]).await?;
    let landed = subject
        .answer
        .land(&line, &[first(1), first(2)], "Both")
        .await?;
    ensure!(
        landed
            == Landed::Conflict {
                attempt: first(2),
                files: vec!["shared.txt".to_owned()],
            },
        "it landed as {landed:?}"
    );
    ensure!(
        read(&place.root, "shared.txt").is_none(),
        "the line changed on a conflict"
    );
    let history = subject.answer.history(&line).await?;
    ensure!(
        history.changes.trim().is_empty(),
        "something landed: {history:?}"
    );
    Ok(())
}

async fn a_try_set_aside_is_kept_and_the_next_starts_from_the_line<B: Bench>(
    bench: &B,
) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    tried(
        &subject.answer,
        &line,
        first(1),
        &[("first.txt", "first\n")],
    )
    .await?;
    let name = subject.answer.aside_name(&line, first(1));
    subject.answer.set_aside(&line, first(1)).await?;
    let kept = bench
        .kept(&subject, &line, Kept::Aside(&name), "first.txt")
        .await?;
    ensure!(
        kept.as_deref() == Some("first\n"),
        "the try set aside isn't under {name}"
    );
    let next = Attempt::new(1, 2);
    ensure!(
        subject.answer.aside_name(&line, next) != name,
        "two tries are set aside under one name"
    );
    let place = subject.answer.open(&line, next).await?;
    ensure!(
        read(&place.root, "first.txt").is_none(),
        "the next try didn't start from the line"
    );
    Ok(())
}

async fn closing_a_try_removes_its_folder<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    tried(&subject.answer, &line, first(1), &[("gone.txt", "gone\n")]).await?;
    let place = subject.answer.open(&line, first(1)).await?;
    subject.answer.close(&line, first(1), Keep::Nothing).await?;
    ensure!(!place.root.exists(), "the folder stayed");
    ensure!(
        subject.answer.find(&line, first(1)).await?.is_none(),
        "a closed try is still found"
    );
    tried(&subject.answer, &line, first(2), &[("kept.txt", "kept\n")]).await?;
    subject.answer.close(&line, first(2), Keep::Work).await?;
    let kept = bench
        .kept(&subject, &line, Kept::Closed(first(2)), "kept.txt")
        .await?;
    ensure!(
        kept.as_deref() == Some("kept\n"),
        "a try closed with its work lost it"
    );
    Ok(())
}

async fn the_lines_folder_shows_what_landed<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let place = subject.answer.checkout(&line).await?;
    tried(
        &subject.answer,
        &line,
        first(1),
        &[("landed.txt", "landed\n")],
    )
    .await?;
    subject.answer.land(&line, &[first(1)], "One").await?;
    ensure!(
        read(&place.root, "landed.txt").as_deref() == Some("landed\n"),
        "the line's folder doesn't show what landed"
    );
    Ok(())
}

async fn a_kept_fix_is_on_the_line<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let place = subject.answer.checkout(&line).await?;
    ensure!(
        subject.answer.keep_fix(&line, "Nothing").await?.is_none(),
        "a fix that changed nothing kept something"
    );
    std::fs::write(place.root.join("fixed.txt"), "fixed\n")?;
    ensure!(
        subject.answer.keep_fix(&line, "Fix").await?.is_some(),
        "the fix wasn't kept"
    );
    let next = subject.answer.open(&line, first(1)).await?;
    ensure!(
        read(&next.root, "fixed.txt").as_deref() == Some("fixed\n"),
        "a try opened after the fix doesn't have it"
    );
    Ok(())
}

async fn snouts_own_files_never_land<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let place = subject.answer.checkout(&line).await?;
    tried(
        &subject.answer,
        &line,
        first(1),
        &[(".agenkitty/notes.md", "notes\n"), ("work.txt", "work\n")],
    )
    .await?;
    subject.answer.land(&line, &[first(1)], "One").await?;
    ensure!(
        read(&place.root, "work.txt").as_deref() == Some("work\n"),
        "the work didn't land"
    );
    ensure!(
        read(&place.root, ".agenkitty/notes.md").is_none(),
        "Snout's own files landed"
    );
    Ok(())
}

async fn the_persons_checkout_is_untouched<B: Bench>(bench: &B) -> Result<()> {
    let subject = bench.fresh().await?;
    let before = (
        files(&subject.workspace)?,
        bench.state(&subject.workspace).await?,
    );
    let answer = &subject.answer;
    let line = answer
        .begin(&start(&subject.workspace, "plan/test", "test"))
        .await?;
    let place = answer.checkout(&line).await?;
    tried(answer, &line, first(1), &[("one.txt", "one\n")]).await?;
    tried(answer, &line, first(2), &[("one.txt", "two\n")]).await?;
    answer.land(&line, &[first(1), first(2)], "Both").await?;
    answer.set_aside(&line, first(2)).await?;
    answer.land(&line, &[first(1)], "One").await?;
    answer.close(&line, first(1), Keep::Nothing).await?;
    std::fs::write(place.root.join("fixed.txt"), "fixed\n")?;
    answer.keep_fix(&line, "Fix").await?;
    answer.history(&line).await?;
    answer.end(&line).await?;
    let adopted = answer
        .adopt(&start(&subject.workspace, "plan/test", "again"))
        .await?;
    tried(answer, &adopted, by(1, 3), &[("three.txt", "three\n")]).await?;
    answer.land(&adopted, &[by(1, 3)], "Three").await?;
    answer.close(&adopted, by(1, 3), Keep::Nothing).await?;
    answer.end(&adopted).await?;
    let after = (
        files(&subject.workspace)?,
        bench.state(&subject.workspace).await?,
    );
    ensure!(before == after, "the checkout changed");
    Ok(())
}

/// Every file of a checkout but Git's own folder, with its contents.
fn files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            if entry.file_name() == ".git" {
                continue;
            }
            if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            } else {
                files.insert(entry.path(), std::fs::read(entry.path())?);
            }
        }
    }
    Ok(files)
}

async fn direct_work_keeps_its_folder_and_becomes_the_first_try<B: Bench>(bench: &B) -> Result<()> {
    let (subject, line) = begun(bench).await?;
    let ws = &subject.answer;
    let Some(d) = ws.direct() else { return Ok(()) };
    let work = crate::DirectAttempt {
        agent: 7,
        number: 1,
    };
    let place = d.open_direct(&line, work).await?;
    std::fs::write(place.root.join("direct.txt"), "first")?;
    let saved = d.save_direct(&line, work, &[]).await?;
    ensure!(
        saved.files == [PathBuf::from("direct.txt")],
        "missing saved changes"
    );
    let task = ws.open(&line, by(7, 1)).await?;
    ensure!(
        task == place && !task.root.join("direct.txt").exists(),
        "direct work leaked into a task"
    );
    ws.close(&line, by(7, 1), Keep::Nothing).await?;
    ensure!(
        d.open_direct(&line, work).await? == place
            && read(&place.root, "direct.txt").as_deref() == Some("first"),
        "the direct work did not return"
    );
    for _ in 0..2 {
        d.hand_over(&line, work, by(7, 2)).await?;
    }
    let task = ws.open(&line, by(7, 2)).await?;
    ensure!(
        task == place && read(&task.root, "direct.txt").as_deref() == Some("first"),
        "the first try lost the direct work"
    );
    ws.close(&line, by(7, 2), Keep::Nothing).await?;
    let next = crate::DirectAttempt { number: 2, ..work };
    d.open_direct(&line, next).await?;
    std::fs::write(place.root.join("direct.txt"), "second")?;
    d.save_direct(&line, next, &[]).await?;
    let landed = d.land_direct(&line, next, "Second").await?;
    ensure!(
        landed.is_some() && d.land_direct(&line, next, "Second").await? == landed,
        "a repeated landing changed the result"
    );
    let last = crate::DirectAttempt { number: 3, ..work };
    d.open_direct(&line, last).await?;
    ensure!(
        read(&place.root, "direct.txt").as_deref() == Some("second"),
        "direct work did not land"
    );
    for _ in 0..2 {
        d.discard_direct(&line, last).await?;
    }
    Ok(())
}

async fn a_read_leaves_an_open_try_alone<B: Bench>(bench: &B) -> Result<()> {
    use snout::server::{ToolCall, ToolDecision};
    let (subject, line) = begun(bench).await?;
    let ws = &subject.answer;
    let one = first(1);
    let place = ws.open(&line, one).await?;
    let call = ToolCall::new("read", "Read", serde_json::json!({"file_path":"notes"}));
    ensure!(
        matches!(
            ws.before_tool(&line, one, &call).await,
            ToolDecision::Proceed
        ),
        "A read was blocked"
    );
    ensure!(
        ws.conflicts(&line, one)
            .await?
            .is_none_or(|paths| paths.is_empty()),
        "A new attempt has conflicts"
    );
    ensure!(
        ws.find(&line, one).await?.as_ref() == Some(&place),
        "The read moved the folder"
    );
    Ok(())
}

async fn a_checked_candidate_keeps_its_receipt<B: Bench>(bench: &B) -> Result<()> {
    use crate::{Frozen, Staged, evals::*};
    let (subject, line) = begun(bench).await?;
    let Some(host) = subject.answer.batches() else {
        return Ok(());
    };
    let attempt = by(1, 1);
    tried(&subject.answer, &line, attempt, &[("test", "mine")]).await?;
    let work = [Frozen {
        attempt,
        message: "Keep test".into(),
        eval: crate::run::Eval::default(),
    }];
    let Staged::Ready(mut fresh) = host.stage(&line, 1, &work).await? else {
        anyhow::bail!("Candidate refused")
    };
    let first = fresh.pop().context("Missing candidate")?;
    ensure!(
        first.checked.is_none() && !first.published,
        "Already checked"
    );
    let base = host.revision(&line, None).await?;
    let candidate = host.revision(&line, Some(&first.commit)).await?;
    ensure!(
        base.commit == line.base
            && candidate.parent.as_ref() == Some(&base.commit)
            && candidate.tree == first.tree
            && candidate.files == [std::path::PathBuf::from("test")],
        "The revision changed"
    );
    let previous = host.evaluator(&line, 0, &base.commit).await?;
    ensure!(
        read(&previous.root, "test").as_deref() != Some("mine"),
        "A round checked a different tree"
    );
    let slot = host.evaluator(&line, 0, &first.commit).await?;
    ensure!(
        read(&slot.root, "test").as_deref() == Some("mine"),
        "Wrong candidate"
    );
    let mut receipt = Receipt {
        job: JobId(1),
        commit: first.commit,
        tree: first.tree,
        commands: vec![],
        reading: vec![],
        environment: EnvironmentDigest("script".into()),
        settings: Some(LocalSettings::default().public()),
        queue: Queue::Fast,
        elapsed: std::time::Duration::ZERO,
        logs: vec![],
        outcome: Outcome::Passed,
    };
    receipt.commands.push("another".into());
    ensure!(
        host.checked(&line, 1, &receipt).await.is_err(),
        "Accepted a different eval"
    );
    receipt.commands.clear();
    host.checked(&line, 1, &receipt).await?;
    let Staged::Ready(recovered) = host.stage(&line, 1, &work).await? else {
        anyhow::bail!("Lost checked candidate")
    };
    ensure!(
        recovered.first().and_then(|c| c.checked.as_ref()) == Some(&receipt),
        "Lost receipt"
    );
    Ok(())
}

/// Submit two copies before collecting either. A service must give both
/// the same durable receipt, with the runner settings it advertised.
pub async fn same_eval(service: &dyn crate::Evals, job: crate::evals::EvalJob) -> Result<()> {
    let one = service.submit(job.clone()).await?;
    let two = service.submit(job.clone()).await?;
    let r = service.receipt(one).await?.context("Cancelled eval")?;
    ensure!(
        r.final_answer() && r.matches(&job, service.environment()) && r.settings.is_some(),
        "Wrong receipt"
    );
    ensure!(service.receipt(two).await? == Some(r), "An eval ran twice");
    ensure!(
        service.receipt(one).await.is_err(),
        "A job was collected twice"
    );
    Ok(())
}
