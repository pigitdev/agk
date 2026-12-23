//! An agent's question is for the answerer. Only a person's card can
//! approve a tool.

use std::sync::atomic::Ordering;

use anyhow::{Context as _, Result, ensure};
use futures::future::{Either, select};
use serde_json::Value;

use super::book::Book;
use super::engine::{Inner, TaskEvents};
use super::log::{CardKind, RunEvent};
use super::tools::words;
use super::{Answer, AnsweredBy, Asked, Steerer, TaskId, TodoFrom, TodoId};

impl TaskEvents {
    pub(super) async fn question(&self, input: &Value) -> Result<Value> {
        self.inner
            .answerer
            .as_ref()
            .context("This run has no answerer")?;
        let question = words(&input["question"])?.to_owned();
        let choices: Vec<String> = input
            .get("choices")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()?
            .unwrap_or_default();
        ensure!(
            choices.iter().all(|v| !v.trim().is_empty()),
            "A choice needs words"
        );
        let lean = input.get("lean").map(words).transpose()?.map(str::to_owned);
        let asked = self.inner.record_with(|book| {
            self.current(book)?;
            let card = book.next_card();
            let thread = book.agent(self.agent).and_then(|a| a.thread.clone());
            let asked = Asked {
                card,
                task: self.task,
                agent: self.agent,
                thread,
                question,
                choices,
                lean,
                turn_gone: false,
            };
            Ok((
                RunEvent::Asked {
                    card,
                    task: Some(self.task),
                    agent: Some(self.agent),
                    thread: asked.thread.clone(),
                    question: Some(asked.question.clone()),
                    choices: asked.choices.clone(),
                    lean: asked.lean.clone(),
                    kind: CardKind::Turn,
                    title: String::new(),
                    detail: None,
                },
                asked,
            ))
        })?;
        let answer = self
            .inner
            .answer(&asked, Some(self))
            .await?
            .context("No answer came")?;
        Ok(serde_json::to_value(answer)?)
    }
}

fn valid(asked: &Asked, answer: &Answer) -> Result<()> {
    ensure!(
        answer.by != AnsweredBy::Host || answer.basis.is_some(),
        "A host answer needs a basis"
    );
    if let Some(i) = answer.choice {
        ensure!(i < asked.choices.len(), "The question has no such choice");
    }
    ensure!(
        answer.choice.is_some() || answer.text.as_ref().is_some_and(|s| !s.trim().is_empty()),
        "An answer needs a choice or words"
    );
    if let Some(adds) = &answer.adds {
        ensure!(
            !adds.trim().is_empty() && answer.basis.is_some(),
            "An added item needs words and a basis"
        );
    }
    Ok(())
}

impl Inner {
    async fn answer(&self, asked: &Asked, turn: Option<&TaskEvents>) -> Result<Option<Answer>> {
        let answerer = self.answerer.as_ref().context("This run has no answerer")?;
        let mut updates = self.updates.subscribe();
        let mut future = answerer.answer(asked);
        let answer = loop {
            ensure!(
                !self.stopping.load(Ordering::SeqCst)
                    && turn.is_none_or(|t| t.active.load(Ordering::SeqCst)),
                "The turn is over"
            );
            match select(future, Box::pin(updates.changed())).await {
                Either::Left((answer, _)) => break answer,
                Either::Right((_, next)) => future = next,
            }
        };
        let card = asked.card;
        let answer = answer.context("The run stopped before the answer")?;
        if let Err(error) = valid(asked, &answer) {
            let why = error.to_string();
            self.record(RunEvent::AnswerRefused {
                card,
                why: why.clone(),
            })?;
            self.host.watcher.answer_refused(card, &why);
            return Ok(None);
        }
        self.record_with(|book| {
            if let Some(turn) = turn {
                turn.current(book)?;
            }
            ensure!(
                book.questions.get(&card) == Some(asked),
                "This question has already been answered"
            );
            Ok((
                RunEvent::Answered {
                    card,
                    choice: answer.choice,
                    text: answer.text.clone(),
                    by: Some(answer.by.clone()),
                    basis: answer.basis.clone(),
                    adds: answer.adds.clone(),
                },
                (),
            ))
        })?;
        Ok(Some(answer))
    }

    pub(super) async fn ask_again(&self, task: TaskId) -> Result<()> {
        let waiting: Vec<_> = self
            .book()
            .questions
            .values()
            .filter(|q| q.task == task && q.turn_gone)
            .cloned()
            .collect();
        for asked in waiting {
            self.answer(&asked, None).await?;
        }
        Ok(())
    }
}

impl Book {
    pub(super) fn answered(&mut self, asked: Asked, answer: &Answer) {
        let task = asked.task;
        let Some(entry) = self.tasks.get(&task) else {
            return;
        };
        if let (Some(text), Some(basis)) = (&answer.adds, &answer.basis) {
            self.due.push_back(RunEvent::TodoAdded {
                task,
                todo: TodoId(entry.last_todo + 1),
                text: text.clone(),
                from: TodoFrom::Host {
                    basis: basis.clone(),
                },
                announce: !asked.turn_gone,
            });
        }
        if asked.turn_gone
            && let Some(agent) = entry.agent
        {
            let reply = answer
                .choice
                .and_then(|n| asked.choices.get(n))
                .into_iter()
                .chain(answer.text.as_ref())
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            self.due.push_back(RunEvent::Steered {
                steer: self.next_steer(),
                agent,
                task,
                by: Steerer::Host { todo: None },
                text: format!("You asked {} The answer is {reply}", asked.question),
            });
        }
    }
}
