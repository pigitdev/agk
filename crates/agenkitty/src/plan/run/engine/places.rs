//! Where the run's work goes: a task or check found its place, moved, or
//! goes back to its machine on the person's word.

use std::collections::VecDeque;

use agenkitty_core::MachineSpec;
use agenkitty_core::plan::{Moved, ProgressKind, RunMachine, RunStep, TaskRunState};
use anyhow::Result;

use agenkitty_run::{CheckJob, CheckRun, MachineFolder as _};

use super::super::log::{Place, RunEvent};
use super::super::machines::{Placed, PlanMachines, Wanted};
use super::super::script::ScriptTask;
use super::super::task::Why;
use super::{CardAction, PlanRun};

impl Placed {
    fn event(&self) -> Place {
        Place {
            machine: self.machine(),
            from: self.from.clone(),
            why: if self.from.is_some() {
                self.why.clone()
            } else {
                String::new()
            },
        }
    }

    /// The place as a note names it.
    fn name(&self) -> String {
        self.machine().unwrap_or_else(|| "this computer".to_owned())
    }

    fn moved(&self) -> Option<Moved> {
        super::moved(&self.event())
    }
}

/// Run a check on the machine `spec`. What it writes there stays there.
pub(super) async fn check_there(
    machines: &PlanMachines,
    spec: &MachineSpec,
    plan: &str,
    job: CheckJob<'_>,
) -> Result<CheckRun> {
    let copy = machines.copy(spec, plan, "checks", job.worktree, job.cwd, false)?;
    let run = copy.run(job.command, None, job.log).await?;
    Ok(CheckRun {
        passed: run.exit_code == 0,
        ending: format!("exit {} on {}", run.exit_code, spec.name),
    })
}

impl PlanRun {
    /// Wait for `work` while the run hears its controls. `None` when the
    /// plan stops first, and `work` with it.
    pub(super) async fn while_controlled<T>(
        &mut self,
        work: impl Future<Output = T>,
    ) -> Result<Option<T>> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                done = &mut work => return Ok(Some(done)),
                Some(control) = self.control.recv() => {
                    self.handle(control, &mut VecDeque::new())?;
                    if self.stopping {
                        return Ok(None);
                    }
                }
            }
        }
    }

    pub(super) fn task_placed(&mut self, number: u32, placed: Placed) -> Result<()> {
        let place = placed.event();
        let last = self
            .progress
            .tasks
            .get(&number)
            .and_then(|task| task.place.clone());
        self.record(RunEvent::TaskPlaced {
            task: number,
            place: place.clone(),
        })?;
        // A task that carries on where it was has nothing new to say.
        if last.as_ref() != Some(&place) {
            let (kind, line) = if placed.from.is_some() {
                (
                    ProgressKind::Moved,
                    format!("task {number} to {}", placed.name()),
                )
            } else {
                (
                    ProgressKind::Started,
                    format!("task {number} on {}", placed.name()),
                )
            };
            self.note_with(kind, &line, None, Some(&placed.why));
        }
        self.set_task(number, |task| {
            task.machine = placed.machine();
            task.moved = placed.moved();
        });
        Ok(())
    }

    pub(super) fn check_placed(
        &mut self,
        index: usize,
        command: &str,
        placed: &Placed,
    ) -> Result<()> {
        if placed.spec.is_none() && placed.from.is_none() {
            return Ok(());
        }
        self.record(RunEvent::CheckPlaced {
            step: index,
            place: placed.event(),
        })?;
        if placed.from.is_some() {
            self.note_with(
                ProgressKind::Moved,
                &format!("the check \"{command}\" to {}", placed.name()),
                None,
                Some(&placed.why),
            );
        }
        if let Some(RunStep::Check { machine, moved, .. }) = self.status.steps.get_mut(index) {
            *machine = placed.machine();
            *moved = placed.moved();
        }
        self.publish();
        Ok(())
    }

    /// Where the script and the run so far want `script`'s task.
    pub(super) fn wanted(&self, script: &ScriptTask) -> Wanted {
        let progress = self.progress.tasks.get(&script.number);
        Wanted {
            on: script.on.clone(),
            lost: progress.map(|task| task.lost.clone()).unwrap_or_default(),
            wait: progress.is_some_and(|task| task.wait),
            tools: Vec::new(),
        }
    }

    pub(super) fn machine_seen(&mut self, name: &str, problem: Option<String>) {
        let seen = RunMachine {
            name: name.to_owned(),
            problem,
        };
        match self
            .status
            .machines
            .iter_mut()
            .find(|machine| machine.name == name)
        {
            Some(machine) => *machine = seen,
            None => self.status.machines.push(seen),
        }
    }

    pub(super) fn waits_for_machine(&mut self, number: u32, machine: Option<String>) {
        self.set_task(number, |task| {
            task.state = TaskRunState::Waiting;
            task.machine = None;
            task.moved = None;
            task.waits_for = machine;
        });
    }

    /// Have a moved task wait for the machine its script names, or one that
    /// waits run where it can. `Err` says why neither.
    pub(super) fn send_back(&mut self, number: u32) -> Result<Result<(), String>> {
        let Some(task) = self.status.tasks.iter().find(|task| task.number == number) else {
            return Ok(Err(format!("The plan has no task {number}")));
        };
        if matches!(
            task.state,
            TaskRunState::Checking
                | TaskRunState::Finished
                | TaskRunState::Taken
                | TaskRunState::Dropped
        ) {
            return Ok(Err(format!("Task {number} is over")));
        }
        let (machine, wait) = match (&task.waits_for, &task.moved) {
            (Some(machine), _) => (machine.clone(), false),
            (None, Some(moved)) => (moved.from.clone(), true),
            (None, None) => return Ok(Err(format!("Task {number} wasn't moved"))),
        };
        self.record(RunEvent::TaskWaits { task: number, wait })?;
        self.note_with(
            ProgressKind::Moved,
            &if wait {
                format!("task {number} waits for {machine}")
            } else {
                format!("task {number} waits no longer for {machine}")
            },
            None,
            Some("You asked."),
        );
        self.set_task(number, |task| {
            task.machine = None;
            task.moved = None;
            task.waits_for = wait.then_some(machine);
        });
        // What its turn was asking has no one waiting for the answer now.
        let cards: Vec<u64> = self
            .cards
            .iter()
            .filter(|(_, action)| {
                matches!(action, CardAction::Approval { task: Some(task), .. } if *task == number)
            })
            .map(|(id, _)| *id)
            .collect();
        self.cards.retain(|(id, _)| !cards.contains(id));
        self.status.cards.retain(|card| !cards.contains(&card.id));
        // Its turn or its wait ends, and it starts again. One that isn't
        // going is placed when it is.
        if let Some(back) = self.backs.remove(&number) {
            let _ = back.send(());
        }
        Ok(Ok(()))
    }

    /// Start a task again after its turn ended to send it back.
    pub(super) fn start_again(&mut self, number: u32, waiting: &mut VecDeque<(u32, Why)>) {
        let progress = self
            .progress
            .tasks
            .get(&number)
            .cloned()
            .unwrap_or_default();
        let why = match progress.answered {
            Some((question, answer)) => Why::Answered { question, answer },
            None if progress.thread.is_some() => Why::SentBack,
            None => Why::Fresh,
        };
        waiting.push_front((number, why));
        self.set_task(number, |task| {
            task.state = TaskRunState::Waiting;
            task.note = None;
        });
    }
}
