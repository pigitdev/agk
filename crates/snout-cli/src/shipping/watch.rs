//! One ship at work: the review, the fixes, and the watch until its pull
//! request is merged or closed. It works in a checkout of its own, so the
//! person's stays theirs, and it only ever adds commits to the branch.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use futures::future::BoxFuture;
use snout_agent::ToolProfile;
use snout_agent::plan::RunCost;
use snout_agent::recipes::TestOutcome;
use snout_agent::ship::{
    CheckState, Finding, FindingState, Remark, RemarkState, ShipCard, ShipCheck, ShipCommit,
    ShipLog, ShipState, ShipStatus,
};
use snout_core::ThinkingLevel;
use snout_run::git::{self, git, git_remote};
use snout_run::{AgentHarness, AgentTurn, Checker, Question, ThreadCost, TurnEvents};
use tokio::sync::{Notify, oneshot, watch};

use super::answers::{self, Answer};
use super::commit::checks;
use super::forge::{CheckRun, Gh, Pull, Said, Verdict};
use super::prompts;
use super::push::Destination;
use super::ships::{Ships, diff, now};
use super::store::{Record, Store};
use crate::recipes::Place;
use crate::tools::session::redact_text;

/// The session a ship belongs to, and what its agents run with.
#[derive(Clone, Debug)]
pub(crate) struct ShipSession {
    pub id: String,
    pub model: String,
    pub effort: ThinkingLevel,
    pub profile: ToolProfile,
}

/// What a ship works with.
pub(crate) struct ShipHost {
    pub harness: Arc<dyn AgentHarness>,
    pub checker: Arc<dyn Checker>,
    pub gh: Gh,
    /// The model that reviews. Unset, the session's.
    pub reviewer: Option<String>,
    pub check_every: Duration,
    /// Unset, the watch has no end of its own.
    pub limit: Option<Duration>,
}

pub(super) struct Ship {
    record: Mutex<Record>,
    store: Store,
    ships: Ships,
    host: ShipHost,
    cards: Mutex<HashMap<u64, oneshot::Sender<usize>>>,
    next_card: AtomicU64,
    wake: Notify,
    ending: watch::Sender<Option<ShipState>>,
}

/// What the ship does next.
enum Step {
    SentBack(usize, String),
    Review,
    Findings,
    Merge,
    Check(CheckRun),
    Said(Box<Said>),
}

/// How a step went.
#[derive(PartialEq, Eq)]
enum Went {
    Done,
    /// It can't be done yet: the next look tries again.
    Later,
}

/// How things stand at the remote.
enum Look {
    Over(ShipState, Option<String>),
    /// The pull request, when there is one.
    Open(Option<Box<Pull>>),
}

/// What became of a worker's change.
enum Sent {
    /// It changed nothing.
    Nothing,
    Pushed(ShipCommit),
    /// Its checks fail, and the person let it go.
    Dropped,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Ship {
    pub(super) fn new(record: Record, store: Store, ships: Ships, host: ShipHost) -> Self {
        Self {
            record: Mutex::new(record),
            store,
            ships,
            host,
            cards: Mutex::default(),
            // A card from before a restart never has the id of a new one.
            next_card: AtomicU64::new(now().saturating_mul(1_000)),
            wake: Notify::new(),
            ending: watch::Sender::new(None),
        }
    }

    pub(super) fn record(&self) -> Record {
        lock(&self.record).clone()
    }

    pub(super) fn status(&self) -> ShipStatus {
        lock(&self.record).status.clone()
    }

    /// Change what is known of the ship, keep it, and tell everyone.
    pub(super) fn change<T>(&self, change: impl FnOnce(&mut Record) -> T) -> T {
        let mut record = lock(&self.record);
        let result = change(&mut record);
        if let Err(error) = self.store.save(&record) {
            tracing::warn!(%error, "could not keep a ship's state");
        }
        self.ships.tell(&record.status);
        result
    }

    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    /// End the work now, in `state`.
    pub(super) fn end(&self, state: ShipState) {
        self.ending.send_replace(Some(state));
    }

    pub(super) fn answer(&self, card: u64, choice: usize) -> Result<()> {
        let choices = self
            .status()
            .cards
            .iter()
            .find(|open| open.id == card)
            .map(|open| open.choices.len())
            .context("That question is no longer open")?;
        if choice == 0 || choice > choices {
            bail!("Pick one of its {choices} choices");
        }
        let reply = lock(&self.cards)
            .remove(&card)
            .context("That question is no longer open")?;
        let _ = reply.send(choice - 1);
        Ok(())
    }

    /// Ask the person, for as long as they take.
    fn ask(self: &Arc<Self>, question: Question) -> BoxFuture<'static, Option<usize>> {
        let id = self.next_card.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        lock(&self.cards).insert(id, reply);
        self.change(|record| {
            record.status.cards.push(ShipCard {
                id,
                title: question.title,
                detail: question.detail,
                choices: question.choices,
            });
        });
        let card = OpenCard {
            ship: self.clone(),
            id,
        };
        Box::pin(async move {
            let choice = answer.await.ok();
            drop(card);
            choice
        })
    }

    async fn choose(self: &Arc<Self>, title: String, detail: String, choices: &[&str]) -> usize {
        let last = choices.len().saturating_sub(1);
        self.ask(Question {
            title,
            detail: Some(detail),
            choices: choices.iter().map(|choice| (*choice).to_owned()).collect(),
        })
        .await
        .unwrap_or(last)
    }

    fn doing(&self, what: &str) {
        self.change(|record| {
            record.status.doing = Some(what.to_owned());
            record.status.ready = false;
        });
    }

    fn log(&self, text: impl Into<String>) {
        let text = text.into();
        self.change(|record| record.status.log.push(ShipLog { at: now(), text }));
    }

    /// Work until the ship is over, or the person pauses or stops it.
    pub(super) async fn run(self: &Arc<Self>) {
        let mut ending = self.ending.subscribe();
        let told = async {
            match ending.wait_for(Option::is_some).await {
                Ok(state) => (*state).unwrap_or(ShipState::Paused),
                Err(_) => ShipState::Paused,
            }
        };
        let limit = async {
            match self.host.limit {
                Some(limit) => tokio::time::sleep(limit).await,
                None => std::future::pending().await,
            }
        };
        let ended = tokio::select! {
            biased;
            state = told => Ok((state, None)),
            ended = self.work_on() => ended,
            () = limit => {
                self.log("The watch reached its time limit");
                Ok((ShipState::Paused, None))
            }
        };
        lock(&self.cards).clear();
        let state = self.change(|record| {
            let status = &mut record.status;
            status.cards.clear();
            status.doing = None;
            status.ready = false;
            match ended {
                Ok((state, by)) => {
                    status.state = state;
                    status.merged_by = by;
                }
                Err(error) => {
                    status.state = ShipState::Failed;
                    status.error = Some(redact_text(&format!("{error:#}")));
                }
            }
            if status.state.is_over() {
                status.ended_at = Some(now());
            }
            status.state
        });
        if state.is_over() {
            // A ship that began while Snout was called AGK has the older ref.
            for name in ["snout", "agk"] {
                let ours = format!("refs/{name}/ships/{}", self.status().id);
                let _ = git(&self.workspace(), &["update-ref", "-d", &ours]).await;
            }
            let checkout = self.checkout();
            if let Err(error) = git::remove_worktree(&self.workspace(), &checkout, None).await {
                tracing::warn!(%error, "could not take away a ship's checkout");
            }
        }
    }

    fn workspace(&self) -> PathBuf {
        PathBuf::from(&lock(&self.record).status.workspace)
    }

    fn checkout(&self) -> PathBuf {
        let record = lock(&self.record);
        self.store
            .checkout(Path::new(&record.status.workspace), &record.status.id)
    }

    /// Read `branch` from the remote, and return its commit. It runs where
    /// the person's git does, as a remote can be a path from there, and
    /// leaves what they fetched last alone.
    async fn fetch(&self, branch: &str) -> Result<String> {
        let workspace = self.workspace();
        let ours = format!("refs/snout/ships/{}", self.status().id);
        let refs = format!("+refs/heads/{branch}:{ours}");
        let fetch = ["fetch", "--quiet", "--no-write-fetch-head", "origin", &refs];
        git_remote(&workspace, &fetch).await?;
        git(&workspace, &["rev-parse", &format!("{ours}^{{commit}}")]).await
    }

    /// The workspace's folder in the ship's checkout.
    async fn root(&self) -> Result<PathBuf> {
        let (_, prefix) = git::locate(&self.workspace()).await?;
        Ok(self.checkout().join(prefix))
    }

    async fn work_on(self: &Arc<Self>) -> Result<(ShipState, Option<String>)> {
        loop {
            // A look that fails, as without a network, only waits.
            let mut wait = true;
            match self.look().await {
                Err(error) => {
                    let why = redact_text(&format!("{error:#}"));
                    let known = lock(&self.record).status.note.as_ref() == Some(&why);
                    if !known {
                        self.change(|record| record.status.note = Some(why));
                    }
                }
                Ok(Look::Over(state, by)) => return Ok((state, by)),
                Ok(Look::Open(pull)) => {
                    if let Some(step) = self.next(pull.as_deref()) {
                        self.change(|record| record.status.ready = false);
                        let went = tokio::select! {
                            biased;
                            over = self.until_over() => return Ok(over),
                            went = self.take(step) => went?,
                        };
                        wait = went == Went::Later;
                    } else {
                        self.settle(pull.as_deref());
                    }
                }
            }
            if wait {
                tokio::select! {
                    () = tokio::time::sleep(self.host.check_every) => {}
                    () = self.wake.notified() => {}
                }
            }
        }
    }

    /// Resolves once the pull request is merged or closed.
    async fn until_over(&self) -> (ShipState, Option<String>) {
        loop {
            tokio::time::sleep(self.host.check_every).await;
            if let Ok(Some(over)) = self.over().await {
                return over;
            }
        }
    }

    async fn over(&self) -> Result<Option<(ShipState, Option<String>)>> {
        let workspace = self.workspace();
        let (pull, branch, base, head) = {
            let record = lock(&self.record);
            (
                record.status.pull_request.clone(),
                record.status.branch.clone(),
                record.status.base.clone(),
                record.head.clone(),
            )
        };
        if let Some(pull) = pull {
            let (state, by) = self.host.gh.ending(&workspace, pull.number).await?;
            return Ok(ending(&state, by));
        }
        // Without a pull request, the branch says how it ended.
        let refs = format!("refs/heads/{branch}");
        let there = git_remote(&workspace, &["ls-remote", "origin", &refs]).await?;
        if !base.is_empty() {
            let theirs = self.fetch(&base).await?;
            let merged = ["merge-base", "--is-ancestor", &head, &theirs];
            if git::git_status(&workspace, &merged).await? {
                return Ok(Some((ShipState::Merged, None)));
            }
        }
        Ok(there.is_empty().then_some((ShipState::Closed, None)))
    }

    /// Read how things stand, and take what is new into the status.
    async fn look(&self) -> Result<Look> {
        let pull = lock(&self.record).status.pull_request.clone();
        let Some(pull) = pull else {
            return Ok(match self.over().await? {
                Some((state, by)) => Look::Over(state, by),
                None => Look::Open(None),
            });
        };
        let mut pull = self.host.gh.pull(&self.workspace(), pull.number).await?;
        if let Some((state, by)) = ending(&pull.state, pull.merged_by.clone()) {
            return Ok(Look::Over(state, by));
        }
        if pull.conflicts || pull.behind {
            let refs = format!("refs/heads/{}", self.status().base);
            let said = git_remote(&self.workspace(), &["ls-remote", "origin", &refs]).await?;
            pull.base_head = said.split_whitespace().next().map(str::to_owned);
        }
        let changed = {
            let mut record = lock(&self.record);
            let before = record.status.clone();
            take_in(&mut record, &mut pull);
            record.status != before
        };
        if changed {
            self.change(|_| ());
        }
        Ok(Look::Open(Some(Box::new(pull))))
    }

    fn next(&self, pull: Option<&Pull>) -> Option<Step> {
        let record = lock(&self.record);
        if let Some((finding, words)) = record.sent_back.first() {
            return Some(Step::SentBack(*finding, words.clone()));
        }
        if !record.reviewed {
            return Some(Step::Review);
        }
        if record
            .status
            .findings
            .iter()
            .any(|finding| finding.state == FindingState::Open)
        {
            return Some(Step::Findings);
        }
        let pull = pull?;
        // GitHub may say so for a while after it was settled.
        if let Some(base) = &pull.base_head
            && !record.handled.contains(&merge_key(&record.head, base))
        {
            return Some(Step::Merge);
        }
        if let Some(check) = pull.checks.iter().find(|check| {
            check.state == CheckState::Failed
                && !record.handled.contains(&check_key(check, &record.head))
        }) {
            return Some(Step::Check(check.clone()));
        }
        pull.said
            .iter()
            .find(|said| !record.handled.contains(&format!("said:{}", said.id)))
            .map(|said| Step::Said(Box::new(said.clone())))
    }

    /// There is nothing to do: say what it waits for.
    fn settle(&self, pull: Option<&Pull>) {
        let passed = |pull: &Pull| {
            pull.checks
                .iter()
                .all(|check| matches!(check.state, CheckState::Passed | CheckState::Skipped))
        };
        let (ready, doing) = match pull {
            Some(pull) if passed(pull) && pull.link.draft => {
                (false, Some("checks passed · still a draft".to_owned()))
            }
            Some(pull) => (passed(pull) && pull.approved && pull.mergeable, None),
            None => (false, None),
        };
        let status = self.status();
        if status.state != ShipState::Watching || status.ready != ready || status.doing != doing {
            self.change(|record| {
                record.status.state = ShipState::Watching;
                record.status.ready = ready;
                record.status.doing = doing;
            });
        }
    }

    async fn take(self: &Arc<Self>, step: Step) -> Result<Went> {
        match step {
            Step::SentBack(finding, words) => self.sent_back(finding, &words).await?,
            Step::Review => self.review().await?,
            Step::Findings => self.findings().await?,
            Step::Merge => self.merge_base().await?,
            Step::Check(check) => return self.check(&check).await,
            Step::Said(said) => self.said(&said).await?,
        }
        Ok(Went::Done)
    }

    /// Bring the ship's checkout to the branch as the remote has it, with
    /// nothing left from a step that was cut off.
    async fn tidy(&self) -> Result<()> {
        let workspace = self.workspace();
        let checkout = self.checkout();
        let (branch, head) = {
            let record = lock(&self.record);
            (record.status.branch.clone(), record.head.clone())
        };
        if !checkout.join(".git").exists() {
            if let Some(parent) = checkout.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let _ = git(&workspace, &["worktree", "prune"]).await;
            git(
                &workspace,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "--detach",
                    &checkout.to_string_lossy(),
                    &head,
                ],
            )
            .await
            .context("Could not make a checkout for the ship")?;
        }
        let head = self
            .fetch(&branch)
            .await
            .context("Could not read the branch from the remote")?;
        git::free_worktree(&checkout, &head).await?;
        self.change(|record| record.head = head);
        Ok(())
    }

    /// Put `text` where the ship's agents read it.
    async fn file(&self, name: &str, text: &str) -> Result<()> {
        let mut folder = self.root().await?;
        for part in Path::new(prompts::FILES).components() {
            folder.push(part);
            // A branch could hold a link here, to anywhere.
            if folder.is_symlink() {
                bail!("{} is a symbolic link", folder.display());
            }
        }
        std::fs::create_dir_all(&folder)?;
        let path = folder.join(name);
        if path.is_symlink() {
            bail!("{} is a symbolic link", path.display());
        }
        std::fs::write(&path, text).with_context(|| format!("Could not write {}", path.display()))
    }

    async fn write_diff(&self) -> Result<()> {
        let (base, head) = {
            let record = lock(&self.record);
            (record.status.base.clone(), record.head.clone())
        };
        let diff = diff(&self.checkout(), &base, &head).await?;
        self.file("change.diff", &diff).await
    }

    async fn turn(
        self: &Arc<Self>,
        role: &str,
        model: String,
        profile: ToolProfile,
        instructions: &str,
        thread: Option<String>,
        prompt: String,
    ) -> Result<snout_run::AgentReply> {
        let record = self.record();
        self.host
            .harness
            .run(
                AgentTurn {
                    workspace: self.workspace(),
                    root: self.root().await?,
                    session: Some(record.session),
                    thread,
                    role: role.to_owned(),
                    name: String::new(),
                    model,
                    effort: record.effort,
                    profile,
                    instructions: instructions.to_owned(),
                    prompt,
                    tools: Vec::new(),
                    goal: None,
                    machine: None,
                },
                Arc::new(Events(self.clone())),
            )
            .await
    }

    /// A turn of the agent that changes the branch.
    async fn worker(self: &Arc<Self>, prompt: String) -> Result<String> {
        let record = self.record();
        let reply = self
            .turn(
                "ship-worker",
                record.model,
                record.profile,
                prompts::WORKER,
                record.thread,
                prompt,
            )
            .await?;
        self.change(|record| record.thread = Some(reply.thread));
        Ok(reply.text)
    }

    async fn review(self: &Arc<Self>) -> Result<()> {
        self.change(|record| record.status.state = ShipState::Reviewing);
        self.doing("reading the change");
        self.tidy().await?;
        self.write_diff().await?;
        let record = self.record();
        let model = self.host.reviewer.clone().unwrap_or(record.model);
        let status = record.status;
        let reply = self
            .turn(
                "ship-reviewer",
                model.clone(),
                ToolProfile::ReadOnly,
                prompts::REVIEWER,
                None,
                prompts::review(&status.title, &status.body, &status.base),
            )
            .await?;
        let found = answers::findings(&reply.text);
        let said = match found.as_ref().map(Vec::len) {
            None => "The review's answer didn't read, so it found nothing".to_owned(),
            Some(0) => "The review found nothing".to_owned(),
            Some(1) => "The review found 1 thing".to_owned(),
            Some(count) => format!("The review found {count} things"),
        };
        self.change(|record| {
            record.reviewed = true;
            record.status.reader = Some(model);
            record.status.findings = found.unwrap_or_default();
        });
        self.log(said);
        Ok(())
    }

    async fn findings(self: &Arc<Self>) -> Result<()> {
        self.doing("checking what the review found");
        self.tidy().await?;
        self.write_diff().await?;
        let findings = self.status().findings;
        let open = || {
            findings
                .iter()
                .enumerate()
                .filter(|(_, finding)| finding.state == FindingState::Open)
                .map(|(index, finding)| (index + 1, finding))
        };
        let text = self.worker(prompts::findings(open())).await?;
        let (text, sent) = self.send(text, "Fix what the review found").await?;
        let settled = answers::settled(&text);
        self.change(|record| {
            for (number, _) in open() {
                let answer = settled.iter().find(|(settled, _, _)| *settled == number);
                settle_finding(&mut record.status.findings[number - 1], answer, &sent);
            }
        });
        Ok(())
    }

    async fn sent_back(self: &Arc<Self>, index: usize, words: &str) -> Result<()> {
        self.doing("reading your reply to a finding");
        self.tidy().await?;
        self.write_diff().await?;
        if let Some(finding) = self.status().findings.get(index) {
            let number = index + 1;
            let text = self
                .worker(prompts::reply_to_finding(number, finding, words))
                .await?;
            let (text, sent) = self.send(text, "Settle a finding of the review").await?;
            let settled = answers::settled(&text);
            let answer = settled.iter().find(|(settled, _, _)| *settled == number);
            self.change(|record| {
                if let Some(finding) = record.status.findings.get_mut(index) {
                    settle_finding(finding, answer, &sent);
                }
            });
        }
        self.change(|record| {
            if !record.sent_back.is_empty() {
                record.sent_back.remove(0);
            }
        });
        Ok(())
    }

    async fn merge_base(self: &Arc<Self>) -> Result<()> {
        let status = self.status();
        let (base, branch) = (status.base, status.branch);
        self.doing(&format!("merging {base}"));
        self.tidy().await?;
        let head = lock(&self.record).head.clone();
        let checkout = self.checkout();
        let theirs = self.fetch(&base).await?;
        let handled = || self.change(|record| record.handled.insert(merge_key(&head, &theirs)));
        let merged = git(
            &checkout,
            &["merge", "--quiet", "--no-commit", "--no-ff", &theirs],
        )
        .await;
        let mut files = unmerged(&checkout).await?;
        if files.is_empty() {
            merged.with_context(|| format!("Could not merge {base}"))?;
        }
        let conflicts = files.len();
        let mut text = String::new();
        let mut words = None;
        while !files.is_empty() {
            let mut prompt = prompts::conflict(&base, &files);
            if let Some(words) = words.take() {
                prompt = format!("{prompt}\n\n{words}");
            }
            text = self.worker(prompt).await?;
            let why = match answers::answer(&text) {
                Some(Answer::Stuck(why)) => why,
                _ => {
                    files = marked(&checkout, &files);
                    if files.is_empty() {
                        break;
                    }
                    format!("Conflict markers are still in {}", files.join(", "))
                }
            };
            let choice = self
                .choose(
                    format!("{base} conflicts with this branch"),
                    why,
                    &["Let it try again", "I'll merge it"],
                )
                .await;
            if choice != 0 {
                handled();
                self.log(format!("Left merging {base} to you"));
                return self.tidy().await;
            }
            words = Some("The person asks you to try again.".to_owned());
        }
        let title = format!("Merge {base} into {branch}");
        let (_, sent) = self.send(text, &title).await?;
        handled();
        match sent {
            Sent::Pushed(commit) => self.log(format!(
                "{base} moved: merged in as {}, {}",
                commit.short(),
                match conflicts {
                    0 => "no conflicts".to_owned(),
                    1 => "1 conflict settled".to_owned(),
                    count => format!("{count} conflicts settled"),
                }
            )),
            Sent::Nothing => {}
            Sent::Dropped => self.log(format!("{base} isn't merged in: the checks fail with it")),
        }
        Ok(())
    }

    async fn check(self: &Arc<Self>, check: &CheckRun) -> Result<Went> {
        let gh = &self.host.gh;
        let workspace = self.workspace();
        let head = lock(&self.record).head.clone();
        let key = check_key(check, &head);
        let done = |note: String| {
            self.log(format!("{}: {note}", check.name));
            self.change(|record| {
                record.handled.insert(key.clone());
                if let Some(shown) = record
                    .status
                    .checks
                    .iter_mut()
                    .find(|shown| shown.name == check.name)
                {
                    shown.note = Some(note);
                }
            });
            Ok(Went::Done)
        };
        let (Some(run), Some(job)) = (&check.run, &check.job) else {
            return done("failed · open it to see why".to_owned());
        };
        self.doing(&format!("reading why {} failed", check.name));
        // Nothing to read until its whole run ended.
        let Ok(log) = gh.failed_log(&workspace, run, job).await else {
            return Ok(Went::Later);
        };
        let mut words = None;
        if lock(&self.record).fixes.contains_key(&check.name) {
            let choice = self
                .choose(
                    format!("{} fails again after a fix", check.name),
                    last_lines(&log),
                    &["Let it fix it again", "I'll look into it"],
                )
                .await;
            if choice != 0 {
                return done("failed · yours to look into".to_owned());
            }
            words = Some("Your last fix didn't settle it. Look again from the start.");
        }
        self.tidy().await?;
        self.write_diff().await?;
        self.file("check.log", &log).await?;
        let again = format!("again:{}:{head}", check.name);
        let ran_again = lock(&self.record).handled.contains(&again);
        let text = self
            .worker(prompts::failed_check(&check.name, ran_again, words))
            .await?;
        let why = match answers::answer(&text) {
            Some(Answer::Flaky(why)) if !ran_again => {
                if gh.run_again(&workspace, run).await.is_err() {
                    return Ok(Went::Later);
                }
                self.change(|record| record.handled.insert(again));
                return done(format!("flaky, runs again · {why}"));
            }
            Some(Answer::Stuck(why) | Answer::Flaky(why)) => why,
            _ => {
                let title = format!("Fix {}", check.name);
                let (_, sent) = self.send(text, &title).await?;
                return match sent {
                    Sent::Pushed(commit) => {
                        self.change(|record| {
                            *record.fixes.entry(check.name.clone()).or_default() += 1;
                        });
                        done(format!("failed, fixed · {}", commit.short()))
                    }
                    Sent::Nothing => done("failed · it found nothing to change".to_owned()),
                    Sent::Dropped => done("failed · its fix was dropped".to_owned()),
                };
            }
        };
        let choice = self
            .choose(
                format!("{} needs you", check.name),
                why,
                &["Done: run it again", "Leave it"],
            )
            .await;
        if choice == 0 && gh.run_again(&workspace, run).await.is_ok() {
            return done("runs again".to_owned());
        }
        done("failed · yours to look into".to_owned())
    }

    async fn said(self: &Arc<Self>, said: &Said) -> Result<()> {
        self.doing(&format!("reading what {} said", said.who));
        self.tidy().await?;
        self.write_diff().await?;
        let mut text = self.worker(prompts::said(said)).await?;
        if let Some(Answer::Ask { question, replies }) = answers::answer(&text) {
            let mut choices = replies.clone();
            choices.push("I'll answer it myself".to_owned());
            let place = said
                .place
                .as_ref()
                .map(|place| format!(" · {place}"))
                .unwrap_or_default();
            let choice = self
                .ask(Question {
                    title: format!("{} asks{place}", said.who),
                    detail: Some(format!("{}\n{question}", said.text.trim())),
                    choices,
                })
                .await;
            let Some(answer) = choice.and_then(|choice| replies.get(choice)) else {
                self.remark(said, RemarkState::Yours, None);
                return Ok(());
            };
            self.doing(&format!("answering {}", said.who));
            // The question may have waited long enough for the branch to move.
            self.tidy().await?;
            self.write_diff().await?;
            text = self.worker(prompts::person_answered(said, answer)).await?;
        }
        if answers::answer(&text) == Some(Answer::Nothing) {
            self.remark(said, RemarkState::Answered, None);
            return Ok(());
        }
        let title = format!("Do what {} asked", said.who);
        let (text, sent) = self.send(text, &title).await?;
        let (Some(Answer::Done(reply) | Answer::Fixed(reply)), Sent::Nothing | Sent::Pushed(_)) =
            (answers::answer(&text), &sent)
        else {
            self.remark(
                said,
                RemarkState::Yours,
                Some("it couldn't answer this one".to_owned()),
            );
            return Ok(());
        };
        let reply = match &sent {
            Sent::Pushed(commit) => format!("{reply}\n\nIn {}.", commit.short()),
            _ => reply,
        };
        let number = self
            .status()
            .pull_request
            .context("The pull request is gone")?
            .number;
        self.host
            .gh
            .reply(&self.workspace(), number, said, &reply)
            .await?;
        self.remark(said, RemarkState::Answered, Some(reply));
        Ok(())
    }

    fn remark(&self, said: &Said, state: RemarkState, answer: Option<String>) {
        self.log(match state {
            RemarkState::Yours => format!("Left {}'s comment to you", said.who),
            _ => format!("Answered {}", said.who),
        });
        self.change(|record| {
            record.handled.insert(format!("said:{}", said.id));
            if let Some(remark) = record
                .status
                .remarks
                .iter_mut()
                .find(|remark| remark.id == said.id)
            {
                remark.state = state;
                remark.answer = answer;
            }
        });
    }

    /// Check, commit and push what a worker changed. When the checks fail it
    /// goes back to the worker, and then to the person. Returns the worker's
    /// last answer with what became of its change.
    async fn send(self: &Arc<Self>, mut text: String, title: &str) -> Result<(String, Sent)> {
        let checkout = self.checkout();
        let merging = git::git_status(
            &checkout,
            &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
        )
        .await?;
        if !merging {
            let keeps = !answers::settled(&text).is_empty()
                || matches!(
                    answers::answer(&text),
                    Some(Answer::Fixed(_) | Answer::Done(_))
                );
            if !keeps || git::uncommitted(&checkout).await?.is_empty() {
                return Ok((text, Sent::Nothing));
            }
        }
        let root = self.root().await?;
        let workspace = self.workspace();
        let place = Place {
            workspace: &workspace,
            worktree: &checkout,
            root: &root,
        };
        let mut failed_before = false;
        loop {
            self.doing("running your checks");
            let before = lock(&self.record).before.clone();
            let runs = checks(self.host.checker.as_ref(), place, before).await?;
            let Some(failed) = runs
                .into_iter()
                .find(|run| run.outcome == TestOutcome::Failed)
            else {
                break;
            };
            if failed_before {
                let choice = self
                    .choose(
                        "The checks fail with its change".to_owned(),
                        format!("{}\n{}", failed.command, last_lines(&failed.output)),
                        &["Let it try again", "Drop the change"],
                    )
                    .await;
                if choice != 0 {
                    return Ok((text, Sent::Dropped));
                }
            }
            failed_before = true;
            self.doing("fixing what the checks found");
            text = self
                .worker(prompts::checks_failed(&failed.command, &failed.output))
                .await?;
        }
        let title = if merging {
            title.to_owned()
        } else {
            answers::commit_title(&text).unwrap_or_else(|| title.to_owned())
        };
        if git::commit_all(&checkout, &title).await?.is_none() {
            if !merging {
                return Ok((text, Sent::Nothing));
            }
            // A merge is a commit even when it changes no file.
            git(
                &checkout,
                &["commit", "--quiet", "--no-verify", "-m", &title],
            )
            .await?;
        }
        let commit = ShipCommit {
            id: git::head(&checkout).await?,
            subject: title,
        };
        self.push().await?;
        self.forward().await;
        self.log(format!("Pushed {} {}", commit.short(), commit.subject));
        self.change(|record| record.status.commits.push(commit.clone()));
        Ok((text, Sent::Pushed(commit)))
    }

    /// Push the checkout's commits to the branch, on top of whatever came
    /// there since. Never by force.
    async fn push(&self) -> Result<()> {
        self.doing("pushing");
        let workspace = self.workspace();
        let checkout = self.checkout();
        let (allowed, branch, mut known) = {
            let record = lock(&self.record);
            (
                record.destination.clone(),
                record.status.branch.clone(),
                record.head.clone(),
            )
        };
        if Destination::read(&workspace).await? != allowed {
            bail!(
                "The remote or this repository's git settings changed since you let it push. \
                 Type /ship to look at them and go on"
            );
        }
        loop {
            let refs = format!("{}:refs/heads/{branch}", git::head(&checkout).await?);
            let Err(error) = git_remote(&workspace, &["push", "origin", &refs]).await else {
                break;
            };
            let theirs = self.fetch(&branch).await?;
            if theirs == known {
                return Err(error.context("Could not push"));
            }
            git(
                &checkout,
                &["merge", "--quiet", "--no-edit", "--no-verify", &theirs],
            )
            .await
            .context("Someone pushed to the branch, and it conflicts")?;
            known = theirs;
        }
        let head = git::head(&checkout).await?;
        self.change(|record| {
            let old = std::mem::replace(&mut record.head, head);
            record.handled.insert(format!("head:{old}"));
            record.handled.insert(format!("head:{known}"));
        });
        Ok(())
    }

    /// Bring the person's own branch along, where that touches none of their
    /// work.
    async fn forward(&self) {
        let workspace = self.workspace();
        let (branch, head) = {
            let record = lock(&self.record);
            (record.status.branch.clone(), record.head.clone())
        };
        let moved = async {
            match git::checked_out_at(&workspace, &branch).await? {
                Some(path) => git(&path, &["merge", "--quiet", "--ff-only", &head]).await,
                None => {
                    let refs = format!("{head}:refs/heads/{branch}");
                    git(&workspace, &["fetch", "--quiet", ".", &refs]).await
                }
            }
        }
        .await;
        let behind = moved.is_err().then(|| BEHIND.to_owned());
        self.change(|record| record.status.note = behind);
    }
}

/// Marks this base as dealt with for this head.
fn merge_key(head: &str, base: &str) -> String {
    format!("merge:{head}:{base}")
}

const BEHIND: &str = "your checkout is behind the branch · git pull brings the fixes";

/// Take what a look found into the record.
fn take_in(record: &mut Record, pull: &mut Pull) {
    record.status.note = record.status.note.take().filter(|note| note == BEHIND);
    record.status.pull_request = Some(pull.link.clone());
    if pull.head != record.head {
        if record.handled.contains(&format!("head:{}", pull.head)) {
            // The pull request hasn't caught up with the last push.
            for check in &mut pull.checks {
                check.state = CheckState::Running;
            }
            pull.conflicts = false;
            pull.behind = false;
            pull.mergeable = false;
        } else if !pull.head.is_empty() {
            record.head.clone_from(&pull.head);
        }
    }
    let notes: HashMap<_, _> = record
        .status
        .checks
        .drain(..)
        .filter_map(|check| Some((check.name, check.note?)))
        .collect();
    record.status.checks = pull
        .checks
        .iter()
        .map(|check| ShipCheck {
            name: check.name.clone(),
            state: check.state,
            note: notes.get(&check.name).cloned(),
        })
        .collect();
    let skip = std::mem::take(&mut record.skip_earlier);
    for said in &pull.said {
        if skip {
            record.handled.insert(format!("said:{}", said.id));
            continue;
        }
        if record
            .status
            .remarks
            .iter()
            .any(|known| known.id == said.id)
            || record.handled.contains(&format!("said:{}", said.id))
        {
            continue;
        }
        let answered = said.text.trim().is_empty() || !said.trusted;
        let state = match said.verdict {
            Some(Verdict::Approved) if said.trusted && answered => RemarkState::Approved,
            Some(Verdict::ChangesAsked) if said.trusted && answered => RemarkState::ChangesAsked,
            _ if !said.trusted => RemarkState::Outside,
            _ => RemarkState::Open,
        };
        if answered {
            record.handled.insert(format!("said:{}", said.id));
        }
        record.status.remarks.push(Remark {
            id: said.id.clone(),
            who: said.who.clone(),
            state,
            text: match &said.place {
                Some(place) => format!("{place} · {}", said.text.trim()),
                None => said.text.trim().to_owned(),
            },
            answer: None,
        });
    }
}

fn ending(state: &str, by: Option<String>) -> Option<(ShipState, Option<String>)> {
    match state {
        "MERGED" => Some((ShipState::Merged, by)),
        "CLOSED" => Some((ShipState::Closed, None)),
        _ => None,
    }
}

/// Names one run of a check: the same check fails anew on a new commit, and
/// when it runs again.
fn check_key(check: &CheckRun, head: &str) -> String {
    format!(
        "check:{}:{head}:{}",
        check.name,
        check.job.as_deref().unwrap_or_default()
    )
}

fn settle_finding(
    finding: &mut Finding,
    answer: Option<&(usize, FindingState, String)>,
    sent: &Sent,
) {
    let (state, why) = match (answer, sent) {
        (Some((_, FindingState::Fixed, why)), Sent::Pushed(commit)) => {
            (FindingState::Fixed, format!("{why} · {}", commit.short()))
        }
        (Some((_, FindingState::Fixed, _)), Sent::Dropped) => (
            FindingState::Unsettled,
            "its fix failed your checks and was dropped".to_owned(),
        ),
        (Some((_, FindingState::Fixed, why)), Sent::Nothing) => {
            (FindingState::Unsettled, format!("nothing changed · {why}"))
        }
        (Some((_, state, why)), _) => (*state, why.clone()),
        (None, _) => (
            FindingState::Unsettled,
            "the agent didn't say how it went".to_owned(),
        ),
    };
    finding.state = state;
    finding.answer = Some(why);
}

async fn unmerged(checkout: &Path) -> Result<Vec<String>> {
    let files = git(
        checkout,
        &["diff", "--name-only", "--no-ext-diff", "--diff-filter=U"],
    )
    .await?;
    Ok(files.lines().map(str::to_owned).collect())
}

/// Those of `files` that still have a conflict marker.
fn marked(checkout: &Path, files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter(|file| {
            std::fs::read(checkout.join(file)).is_ok_and(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .lines()
                    .any(|line| line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> "))
            })
        })
        .cloned()
        .collect()
}

/// The end of an output, for a card.
fn last_lines(text: &str) -> String {
    let lines: Vec<_> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    redact_text(&lines[lines.len().saturating_sub(4)..].join("\n"))
}

/// A question that is open until its answer comes, or nobody waits for one.
struct OpenCard {
    ship: Arc<Ship>,
    id: u64,
}

impl Drop for OpenCard {
    fn drop(&mut self) {
        lock(&self.ship.cards).remove(&self.id);
        self.ship
            .change(|record| record.status.cards.retain(|card| card.id != self.id));
    }
}

/// What a turn of the ship's agents tells it.
struct Events(Arc<Ship>);

impl TurnEvents for Events {
    fn started(&self, _thread: &str) {}

    fn spent(&self, thread: &str, cost: ThreadCost) {
        self.0.change(|record| {
            record.spent.insert(
                thread.to_owned(),
                RunCost {
                    micros: cost.micros,
                    unpriced: cost.unpriced,
                },
            );
            record.status.cost = RunCost {
                micros: record.spent.values().map(|cost| cost.micros).sum(),
                unpriced: record.spent.values().any(|cost| cost.unpriced),
            };
        });
    }

    fn ask(&self, question: Question) -> BoxFuture<'static, Option<usize>> {
        self.0.ask(question)
    }
}
