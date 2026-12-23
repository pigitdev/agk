//! Where a worker's question goes, and how its answer gets back.

use std::collections::VecDeque;

use agenkitty_core::plan::{ProgressKind, TaskRunState, add_decision_in_text};
use anyhow::Result;

use super::super::log::RunEvent;
use super::super::questions::{self, Ruling, TaskQuestion};
use super::super::task::Why;
use super::{CardAction, GroupContext, Look, PlanRun, Question, Recovering, one_line};
use crate::tools::session::redact_text;

impl PlanRun {
    /// Task `number` waits on an answer: from the coordinator when the
    /// plan's `answers` limit lets it, else from the person.
    pub(super) fn route_question(
        &mut self,
        number: u32,
        question: TaskQuestion,
        at: &GroupContext<'_>,
        recovering: &mut Recovering,
    ) -> Result<()> {
        if !question.is_for_coordinator(at.plan.front_matter.answers) {
            return self.question_card(number, &question, None);
        }
        self.set_task(number, |task| {
            task.state = TaskRunState::Waiting;
            task.note = Some(format!("The coordinator answers: {question}"));
        });
        self.looking.insert(number);
        let coordinator = at.coordinator.clone();
        let plan = at.plan.clone();
        let decided = self.decided.clone();
        let workspaces = at.crew.workspaces.clone();
        let line = at.crew.line.clone();
        let attempt = self.attempt(number);
        let mut root = at.plan_tree.root.clone();
        recovering.push(Box::pin(async move {
            if let Ok(Some(own)) = workspaces.find(&line, attempt).await {
                root = own.root;
            }
            let ruling =
                questions::rule(&coordinator, &plan, number, &question, &decided, &root).await;
            (number, Look::Question(question, ruling))
        }));
        Ok(())
    }

    /// What the coordinator made of task `number`'s question.
    pub(super) fn ruled(
        &mut self,
        number: u32,
        question: &TaskQuestion,
        ruling: Result<Ruling>,
        waiting: &mut VecDeque<(u32, Why)>,
    ) -> Result<()> {
        self.looking.remove(&number);
        match ruling {
            Ok(Ruling::Answer { choice, basis }) => self.answer_question(
                number,
                question,
                choice,
                "Coordinator",
                Some(&basis),
                waiting,
            )?,
            Ok(Ruling::Ask(why)) => self.question_card(number, question, Some(&why))?,
            Err(error) => {
                let why = format!("The coordinator couldn't answer it: {error:#}");
                self.question_card(number, question, Some(&why))?;
            }
        }
        self.publish();
        Ok(())
    }

    fn question_card(
        &mut self,
        number: u32,
        question: &TaskQuestion,
        why: Option<&str>,
    ) -> Result<()> {
        self.add_card(
            Some(number),
            Question {
                title: format!("Task {number} asks: {question}"),
                detail: why.map(str::to_owned),
                choices: question
                    .choices
                    .iter()
                    .map(|text| redact_text(text))
                    .collect(),
            },
            CardAction::Question(number, question.clone()),
        )?;
        self.set_task(number, |task| {
            task.state = TaskRunState::NeedsYou;
            task.note = None;
        });
        Ok(())
    }

    /// Keep the answer as one of the plan's decisions, and have the task
    /// carry on with it.
    pub(super) fn answer_question(
        &mut self,
        number: u32,
        question: &TaskQuestion,
        choice: usize,
        by: &str,
        basis: Option<&str>,
        waiting: &mut VecDeque<(u32, Why)>,
    ) -> Result<()> {
        let Some(answer) = question.choices.get(choice).cloned() else {
            return Ok(());
        };
        let decision = redact_text(&one_line(&format!("{question} -> {answer}")));
        self.record(RunEvent::TaskAnswered {
            task: number,
            answer: answer.clone(),
            by: by.to_owned(),
        })?;
        let time = chrono::Local::now().format("%H:%M");
        self.edit_plan(|text| add_decision_in_text(text, &format!("- {time} {by}: {decision}")));
        self.note_with(
            ProgressKind::Asked,
            &format!("task {number}: {decision}"),
            Some(by),
            basis.map(redact_text).as_deref(),
        );
        self.decided.push(decision);
        waiting.push_back((
            number,
            Why::Answered {
                question: question.text.clone(),
                answer,
            },
        ));
        self.set_task(number, |task| {
            task.state = TaskRunState::Waiting;
            task.note = None;
        });
        Ok(())
    }
}
