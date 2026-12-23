//! Adding a task to a plan at work or paused (RFC-129). The coordinator
//! drafts it beside the run, a card shows the draft, and adding it writes
//! the plan and the script together. Nothing at work restarts: the run
//! reads its new steps once the step under way is over.

use agenkitty_core::plan::{PlanEffort, add_task_in_text};

use super::super::adding::{Wish, draft};
use super::super::script::place::{Place, edited, placed, written};
use super::*;

const ADD: &str = "Add it";
const CHANGE: &str = "Change it";
const NO_TASK: &str = "Drop it";

/// Stops the drafting with the run.
pub(super) struct Drafting(tokio::task::JoinHandle<()>);

impl Drop for Drafting {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl PlanRun {
    /// Have the coordinator draft a task for `words`, or say why it can't
    /// now.
    pub(super) fn add_task(
        &mut self,
        words: &str,
        changes: Option<TaskDraft>,
    ) -> Result<Result<(), String>> {
        let refused = |why: &str| Ok(Err(why.to_owned()));
        if words.trim().is_empty() {
            return refused("Say what the task is to do");
        }
        if self.adding.is_some() {
            return refused("The task before this one waits for your answer");
        }
        if self.replan.is_some() || self.replanning {
            return refused("The coordinator is rewriting the plan; ask again once it has");
        }
        if self.over_budget() {
            return refused("The plan has spent its budget");
        }
        let Some((coordinator, root)) = self.drafts_with.clone() else {
            return refused("The plan is still starting; ask again in a moment");
        };
        let markdown = std::fs::read_to_string(&self.markdown)
            .with_context(|| format!("Could not read {}", self.markdown.display()))?;
        let plan = match parse(&markdown) {
            Ok(plan) => plan,
            Err(error) => return Ok(Err(format!("The plan doesn't parse: {error}"))),
        };
        let limits = Limits::new(&plan, &self.offered, &self.progress.unavailable);
        let words = redact_text(words.trim());
        let wish = Wish {
            words: words.clone(),
            plan,
            markdown,
            open: self.open_groups(),
            before: changes,
            root,
        };
        let control = self.control_tx.clone();
        self.drafting = Some(Drafting(tokio::spawn(async move {
            let drafted = draft(&coordinator, &wish, &limits).await;
            let _ = control.send(Control::Drafted(drafted));
        })));
        self.adding = Some(AddingTask {
            words,
            draft: None,
            card: None,
        });
        self.show_adding();
        Ok(Ok(()))
    }

    fn show_adding(&mut self) {
        self.status.adding.clone_from(&self.adding);
    }

    /// The groups no work has begun in, which a new task can join. The
    /// group at work was checked for tasks that touch different files.
    fn open_groups(&self) -> Vec<String> {
        let begun = |number: u32| {
            self.progress
                .tasks
                .get(&number)
                .is_some_and(|own| own.runs > 0 || own.finished.is_some() || own.dropped)
        };
        self.steps
            .iter()
            .enumerate()
            .filter_map(|(index, step)| match step {
                Step::Group { name, tasks }
                    if !self.at_step(index)
                        && !self.progress.taken.contains_key(name)
                        && !tasks.iter().any(|task| begun(task.number)) =>
                {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// Whether the run is at step `index` or past it.
    fn at_step(&self, index: usize) -> bool {
        self.going && index <= self.status.step
    }

    /// Where a task for `group` goes now: that group while it hasn't
    /// started, or one of its own after the others.
    fn place_for(&self, group: &str) -> Result<Place> {
        if self.open_groups().iter().any(|open| open == group) {
            return Ok(Place::Group(group.to_owned()));
        }
        let mut names: Vec<(usize, &String)> = Vec::new();
        for (index, step) in self.steps.iter().enumerate() {
            if let Step::Group { name, .. } = step {
                names.push((index, name));
            }
        }
        let highest = names
            .iter()
            .filter_map(|(_, name)| name.chars().next())
            .max();
        let name = match highest {
            None => 'A',
            Some('Z') => bail!("The plan has groups up to Z, so it has no name for one more"),
            Some(letter) => char::from(letter as u8 + 1),
        }
        .to_string();
        let (at, last) = names.last().context("The plan has no groups")?;
        let checks = &self.steps[at + 1..];
        let begun = checks.iter().enumerate().any(|(offset, step)| {
            let index = at + 1 + offset;
            self.at_step(index)
                || matches!(step, Step::Check { command, .. }
                    if self.progress.check_done(index, command))
        });
        Ok(match begun {
            true => Place::End {
                name,
                checks: checks.to_vec(),
            },
            false => Place::After {
                last: (*last).clone(),
                name,
            },
        })
    }

    fn runs_where(&self, place: &Place) -> String {
        match place {
            Place::Group(name) => format!("in group {name}"),
            Place::After { last, name } => {
                format!("in a new group {name}, after {last} is taken")
            }
            Place::End { name, .. } => format!("in a new group {name}, last"),
        }
    }

    /// The coordinator's draft, or why there is none: a card shows it.
    pub(super) fn drafted(&mut self, drafted: Result<Drafted>) -> Result<()> {
        self.drafting = None;
        let Some(adding) = &self.adding else {
            return Ok(());
        };
        let words = adding.words.clone();
        let (title, detail, draft) = match drafted {
            Ok(Drafted::Task(mut draft)) => {
                let place = self.place_for(&draft.group)?;
                draft.number = self.next_number()?;
                draft.runs = self.runs_where(&place);
                (
                    format!("New task {}: {}", draft.number, draft.title),
                    described(&draft),
                    Some(draft),
                )
            }
            Ok(Drafted::Covered(task, why)) => {
                (format!("Task {task} covers that already"), why, None)
            }
            Ok(Drafted::Outside(why)) => {
                ("The plan's goal doesn't cover that".to_owned(), why, None)
            }
            Err(error) => (
                "The task couldn't be drafted".to_owned(),
                format!("{error:#}"),
                None,
            ),
        };
        let mut choices = vec![CHANGE.to_owned(), NO_TASK.to_owned()];
        if draft.is_some() {
            choices.insert(0, ADD.to_owned());
        }
        let question = Question {
            title,
            detail: Some(detail),
            choices,
        };
        let card = self.add_card(None, question, CardAction::NewTask(draft.clone()))?;
        self.adding = Some(AddingTask {
            words,
            draft,
            card: Some(card),
        });
        self.show_adding();
        Ok(())
    }

    /// The person's answer to the draft.
    pub(super) fn new_task_answered(
        &mut self,
        draft: Option<TaskDraft>,
        choice: usize,
    ) -> Result<()> {
        let words = self.adding.take().map(|adding| adding.words);
        self.show_adding();
        // Words that change a draft come as a new request, with the draft.
        if let (Some(draft), 0) = (draft, choice)
            && let Err(error) = self.add_drafted(&draft)
        {
            let message = redact_text(&format!("{error:#}"));
            let headline = format!("task \"{}\" couldn't be added", draft.title);
            self.note_with(ProgressKind::Failed, &headline, None, Some(&message));
            let card = self.add_card(
                None,
                Question {
                    title: "The task couldn't be added".to_owned(),
                    detail: Some(message),
                    choices: vec![CHANGE.to_owned(), NO_TASK.to_owned()],
                },
                CardAction::NewTask(None),
            )?;
            self.adding = Some(AddingTask {
                words: words.unwrap_or_default(),
                draft: None,
                card: Some(card),
            });
            self.show_adding();
        }
        Ok(())
    }

    fn next_number(&self) -> Result<u32> {
        // A task an earlier plan had keeps its number, and its past.
        let used = self.status.tasks.iter().map(|task| task.number);
        used.chain(self.progress.tasks.keys().copied())
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .context("The plan has no number left for a task")
    }

    /// Write the task into the plan and the script, each read back first.
    fn add_drafted(&mut self, draft: &TaskDraft) -> Result<()> {
        // The run went on while the card waited, so its place is looked at
        // again.
        let place = self.place_for(&draft.group)?;
        let number = self.next_number()?;
        let markdown = std::fs::read_to_string(&self.markdown)
            .with_context(|| format!("Could not read {}", self.markdown.display()))?;
        let source = std::fs::read_to_string(&self.script)
            .with_context(|| format!("Could not read {}", self.script.display()))?;
        if source != self.source {
            bail!(
                "The plan's script changed since the run read it. Pause the plan and carry it on first"
            );
        }
        let mut brief = draft.brief.clone();
        brief.push(draft.done_when.clone());
        brief.extend(draft.evals.iter().map(|command| format!("Eval: {command}")));
        let task = PlanTask {
            number,
            status: TaskStatus::Pending,
            title: draft.title.clone(),
            brief,
        };
        let (group, starts) = match &place {
            Place::Group(name) => (name, None),
            Place::After { last, name } => (name, Some(format!("starts when {last} is taken"))),
            Place::End { name, .. } => (name, Some("starts when the rest is done".to_owned())),
        };
        let letter = group.chars().next().context("The group has no name")?;
        let markdown = add_task_in_text(&markdown, letter, starts.as_deref(), &task)
            .map_err(anyhow::Error::msg)?;
        let plan = parse(&markdown).map_err(|error| anyhow!("The new plan: {error}"))?;
        let scripted = ScriptTask {
            number,
            model: draft.model.clone(),
            effort: PlanEffort::parse(&draft.effort).context("The task has no effort")?,
            on: None,
        };
        let steps = placed(&self.steps, &place, &scripted);
        // Both scripts say what the run read a moment ago and one task
        // more, so reading them back is as quick as it was then.
        let says = |script: &String| {
            let read = plan_steps(&plan, script, Arc::new(AtomicBool::new(false)));
            matches!(read, Ok(read) if read == steps)
        };
        let script = edited(&source, &place, &scripted)
            .filter(says)
            .or_else(|| Some(written(&steps)).filter(says))
            .context("The script couldn't take the task")?;

        let (workspace, slug) = (self.request.workspace.clone(), self.request.slug.clone());
        let trust = self.host.trust.clone();
        let trust = trust.filter(|trust| trust.is_trusted(&workspace, &slug).unwrap_or(false));
        recover::write_plan(
            &self.markdown,
            &self.script,
            &recover::Replanned {
                markdown,
                script,
                why: String::new(),
            },
        )?;
        if let Some(trust) = trust {
            trust.trust(&workspace, &slug)?;
        }
        self.record(RunEvent::TaskAdded {
            task: number,
            group: group.clone(),
        })?;
        let shown = status_of(&workspace, &slug, &plan, &steps, &self.progress);
        let mut known: HashMap<u32, RunTask> = std::mem::take(&mut self.status.tasks)
            .into_iter()
            .map(|task| (task.number, task))
            .collect();
        self.status.tasks = shown
            .tasks
            .into_iter()
            .map(|task| known.remove(&task.number).unwrap_or(task))
            .collect();
        // What each step came to stays; only the new ones are new.
        let mut old = std::mem::take(&mut self.status.steps)
            .into_iter()
            .peekable();
        self.status.steps = shown
            .steps
            .into_iter()
            .map(|step| match old.next_if(|old| same_step(old, &step)) {
                Some(old) => old,
                None => step,
            })
            .collect();
        self.steps = steps;
        self.source = std::fs::read_to_string(&self.script)?;
        self.added = true;
        self.note_with(
            ProgressKind::Added,
            &format!("task {number}, {}", draft.title),
            Some(&format!("group {group}")),
            Some(&draft.why),
        );
        Ok(())
    }

    /// Before the plan ends, hear out a draft that isn't settled. `None`
    /// once there is none.
    pub(super) async fn settle_adding(&mut self) -> Result<Option<Flow>> {
        while self.adding.is_some() {
            if self.stopping || self.pausing {
                return Ok(Some(self.halted()));
            }
            let Some(control) = self.control.recv().await else {
                break;
            };
            self.handle(control, &mut VecDeque::new())?;
        }
        Ok(self.added.then_some(Flow::Replanned))
    }

    /// Add a task to the plan while it doesn't run. `true` when the person
    /// carries the plan on meanwhile: the draft goes on with the run.
    async fn add_idle(&mut self) -> Result<bool> {
        let plan = self.read_plan().await?;
        let setup = self
            .progress
            .setup
            .clone()
            .context("The plan hasn't started; change its draft instead")?;
        let line = line_of(&self.request.workspace, &setup, self.host_log());
        let tree = self.host.workspaces.checkout(&line).await?;
        self.offered = self.host.harness.models(&self.request.workspace).await;
        self.drafts_with = Some((self.coordinator(&plan, &setup), tree.root));
        loop {
            match self.control.recv().await {
                None => return Ok(false),
                Some(Control::CarryOn) => return Ok(true),
                Some(control) => self.handle(control, &mut VecDeque::new())?,
            }
            if self.stopping || self.pausing || self.adding.is_none() {
                return Ok(false);
            }
        }
    }

    /// Settle one more task for a plan that isn't running, which stays as it
    /// was, or runs once the person carries it on.
    pub async fn run_adding(mut self) -> (PlanRunStatus, RunLock) {
        let outcome = self.add_idle().await;
        if matches!(outcome, Ok(true)) {
            return self.run().await;
        }
        // What the draft cost can still be on its way, and so can the
        // person's wish to carry the plan on.
        while let Ok(control) = self.control.try_recv() {
            match control {
                Control::Spent { thread, cost } => {
                    if let Err(error) = self.thread_spent(thread, cost) {
                        tracing::warn!(%error, "could not record what a draft cost");
                    }
                }
                Control::CarryOn => return self.run().await,
                Control::AddTask { reply, .. } => {
                    let why = outcome.as_ref().err().map_or_else(
                        || "The task before this one was just settled; ask again".to_owned(),
                        |error| redact_text(&format!("{error:#}")),
                    );
                    let _ = reply.send(Err(why));
                }
                _ => {}
            }
        }
        if let Err(error) = outcome {
            tracing::warn!(%error, "could not add a task to the plan");
        }
        self.drop_adding();
        self.cards.clear();
        self.status.cards.clear();
        self.publish();
        (self.status, self.lock)
    }

    /// Let go of a draft the plan has moved past.
    pub(super) fn drop_adding(&mut self) {
        self.drafting = None;
        let Some(adding) = self.adding.take() else {
            return;
        };
        if let Some(card) = adding.card {
            self.cards.retain(|(id, _)| *id != card);
            self.status.cards.retain(|shown| shown.id != card);
        }
        self.show_adding();
        self.note_with(
            ProgressKind::Learned,
            "a task asked for wasn't added: the plan moved on before it was settled",
            None,
            Some(&adding.words),
        );
    }
}

fn same_step(old: &RunStep, new: &RunStep) -> bool {
    match (old, new) {
        (RunStep::Group { name: old, .. }, RunStep::Group { name: new, .. }) => old == new,
        (RunStep::Check { command: old, .. }, RunStep::Check { command: new, .. }) => old == new,
        _ => false,
    }
}

/// The draft in words, for a client that has no view of its own for it.
fn described(draft: &TaskDraft) -> String {
    let mut lines = draft.brief.clone();
    lines.push(draft.done_when.clone());
    lines.extend(draft.evals.iter().map(|command| format!("Eval: {command}")));
    lines.push(format!(
        "Runs {} on {} · {}",
        draft.runs, draft.model, draft.effort
    ));
    lines.push(format!("Why: {}", draft.why));
    lines.join("\n")
}
