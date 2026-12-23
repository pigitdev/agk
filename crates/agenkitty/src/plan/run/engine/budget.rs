//! What a run spends, held to the plan's `budget`. Once the threads the run
//! started have cost that much, nothing new starts until the person raises
//! the budget, takes it away or stops the plan. Agents already at work
//! finish, so a run can end a little over it.

use std::collections::VecDeque;

use agenkitty_core::plan::{clear_field_in_text, dollars, set_field_in_text};
use agenkitty_run::{Question, ThreadCost};
use anyhow::{Context as _, Result};

use super::super::log::RunEvent;
use super::super::task::Why;
use super::{CardAction, Flow, PlanRun, STOP};

const NO_BUDGET: &str = "Carry on with no budget";

/// A plan's `budget` in millionths of a dollar.
pub(super) fn micros(budget: f64) -> u64 {
    // A float cast saturates, and the parser takes only positive amounts.
    (budget * 1_000_000.0).round() as u64
}

/// What to raise a budget of `budget` to once `spent` is gone: as much
/// again, in whole cents.
fn raised(budget: u64, spent: u64) -> u64 {
    spent
        .max(budget)
        .saturating_add(budget)
        .div_ceil(10_000)
        .saturating_mul(10_000)
}

impl PlanRun {
    /// A thread of the run told what it has cost so far.
    pub(super) fn thread_spent(&mut self, thread: String, cost: ThreadCost) -> Result<()> {
        if self.progress.costs.get(&thread) == Some(&cost) {
            return Ok(());
        }
        self.record(RunEvent::Spent {
            thread,
            micros: cost.micros,
            unpriced: cost.unpriced,
        })?;
        self.show_cost();
        Ok(())
    }

    /// Put the run's cost and budget in its status.
    pub(super) fn show_cost(&mut self) {
        self.status.cost = self.progress.cost();
        self.status.budget_micros = self.budget;
    }

    /// Whether the budget is spent, or can't be kept because something the
    /// run used has no known price.
    pub(super) fn over_budget(&self) -> bool {
        let cost = self.progress.cost();
        self.budget
            .is_some_and(|budget| cost.unpriced || cost.micros >= budget)
    }

    /// Go on only within the budget: once it is spent, ask the person, for
    /// as long as they take. `None` when the run can go on.
    pub(super) async fn within_budget(
        &mut self,
        waiting: &mut VecDeque<(u32, Why)>,
    ) -> Result<Option<Flow>> {
        while let Some(budget) = self.budget.filter(|_| self.over_budget()) {
            let cost = self.progress.cost();
            let (title, detail, raise) = if cost.unpriced {
                (
                    "The plan's budget can't be kept".to_owned(),
                    format!(
                        "A model the plan uses has no known price, so Snout can't tell when {} is \
                         spent. Nothing new starts until you choose.",
                        dollars(budget)
                    ),
                    None,
                )
            } else {
                (
                    "The plan has spent its budget".to_owned(),
                    format!(
                        "It has spent {} of {}. Nothing new starts until you choose.",
                        dollars(cost.micros),
                        dollars(budget)
                    ),
                    Some(raised(budget, cost.micros)),
                )
            };
            let mut choices: Vec<String> = raise
                .iter()
                .map(|to| format!("Raise it to {}", dollars(*to)))
                .collect();
            choices.extend([NO_BUDGET.to_owned(), STOP.to_owned()]);
            let without = choices.len() - 2;
            let card = self.add_card(
                None,
                Question {
                    title,
                    detail: Some(detail),
                    choices,
                },
                CardAction::Blocking,
            )?;
            self.publish();
            match (self.wait_for_among(card, waiting).await?, raise) {
                (None, _) => return Ok(Some(self.halted())),
                (Some(0), Some(to)) => self.set_budget(Some(to))?,
                (Some(choice), _) if choice == without => self.set_budget(None)?,
                (Some(_), _) => return Ok(Some(Flow::Stopped)),
            }
            self.publish();
        }
        Ok(None)
    }

    /// The person's new budget, in the plan file too, so it holds when the
    /// plan carries on later. Their choice keeps the plan trusted.
    fn set_budget(&mut self, budget: Option<u64>) -> Result<()> {
        self.edit_keeping_trust(|text| match budget {
            Some(micros) => {
                let amount = format!("{:.2}", micros as f64 / 1_000_000.0);
                set_field_in_text(text, "budget", &amount)
            }
            None => clear_field_in_text(text, "budget"),
        })
        .context("Could not change the plan's budget")?;
        self.budget = budget;
        self.show_cost();
        let said = budget.map_or_else(
            || "the budget is off".to_owned(),
            |to| format!("the budget is {} now", dollars(to)),
        );
        self.note_with(agenkitty_core::plan::ProgressKind::Asked, &said, None, None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raised_budget_covers_what_is_spent_and_as_much_again() {
        assert_eq!(raised(5_000_000, 5_012_345), 10_020_000);
        assert_eq!(raised(5_000_000, 5_000_000), 10_000_000);
        assert!(raised(1, 12_000_000) > 12_000_000);
    }
}
