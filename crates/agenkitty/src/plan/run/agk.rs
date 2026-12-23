//! Snout's own agent loop as an [`AgentHarness`]: a thread of the session the
//! work belongs to, with the session's provider and tools rooted at the
//! turn's folder, and whatever it would ask the person sent as a question.

use std::path::Path;
use std::sync::Arc;

use agenkitty_core::{ApprovalDecision, ApprovalRequest, FrameworkEventKind, ToolProfile};
use agk::server::{ToolCall, ToolDecision, ToolEnded};
use agk_core::{CostEstimate, SessionUsage, ThinkingLevel};
use anyhow::{Context as _, Result, bail};
use futures::future::BoxFuture;

use crate::policy::ToolApprover;
use crate::settings::ConfigChange;
use crate::supervisor::{AgentRunOptions, AgentRunReport, FrameworkRunner, ToolHooks};
use crate::tools::default_fs_read_only_tool_ids;
use crate::tools::process::MACHINE_RUN_TOOL_ID;
use crate::tools::session::redact_text;

use agenkitty_run::{
    AgentHarness, AgentReply, AgentTurn, GoalOutcome, MachineFolder, Question, ThreadCost,
    TurnEvents, Unstarted,
};

/// Files of the project's own settings that a worktree gets a copy of, so an
/// agent there runs under the same rules as the session.
const SETTINGS: [&str; 2] = ["config.toml", "instructions.md"];

/// Gives Snout's harness a runner rooted at a folder: the session's provider,
/// tools and settings, with that folder as the workspace, and `machine.run`
/// for the machine its turn has.
pub(crate) trait Runners: Send + Sync {
    fn runner<'a>(
        &'a self,
        root: &'a Path,
        machine: Option<Arc<dyn MachineFolder>>,
    ) -> BoxFuture<'a, Result<(FrameworkRunner, AgentRunOptions)>>;
}

pub(crate) struct AgkHarness {
    runners: Arc<dyn Runners>,
}

impl AgkHarness {
    pub(crate) fn new(runners: Arc<dyn Runners>) -> Self {
        Self { runners }
    }
}

impl AgentHarness for AgkHarness {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            if turn.root != turn.workspace {
                copy_settings(&turn.workspace, &turn.root)?;
            }
            let (runner, base) = self
                .runners
                .runner(&turn.root, turn.machine.clone())
                .await?;
            let offered = runner.session_models();
            if !offered.is_empty() && !offered.contains(&turn.model) {
                return Err(Unstarted(format!(
                    "{} isn't among the models this account offers",
                    turn.model
                ))
                .into());
            }
            let effort = effort_for(&runner, &turn.model, turn.effort);
            let runner = runner
                .with_configuration_overrides(ConfigChange {
                    model: Some(turn.model.clone()),
                    effort: Some(effort),
                    profile: Some(turn.profile),
                    goal: None,
                    planning: None,
                })
                .with_turn_goal(turn.goal.clone())
                .with_approver(Arc::new(AskingApprover {
                    events: events.clone(),
                    machine: turn.machine.as_ref().map(|m| m.machine().to_owned()),
                }))
                .with_tool_hooks(Arc::new(EventHooks(events.clone())));
            let tool_ids = if turn.profile == ToolProfile::ReadOnly {
                default_fs_read_only_tool_ids()
            } else {
                // Only the person's own conversation ships.
                base.tool_ids
                    .into_iter()
                    .filter(|tool| tool != agenkitty_core::ship::SHIP_TOOL)
                    .collect()
            };
            let system = match (base.system.trim(), turn.instructions.trim()) {
                ("", instructions) => instructions.to_owned(),
                (base, "") => base.to_owned(),
                (base, instructions) => format!("{base}\n\n{instructions}"),
            };
            let mut options = AgentRunOptions {
                agent_id: turn.role.clone(),
                model: turn.model.clone(),
                system,
                prompt: String::new(),
                thread_id: None,
                max_steps_per_turn: 0,
                tool_ids,
            };
            let thread = match &turn.thread {
                Some(thread) => thread.clone(),
                None => runner
                    .create_session_under(&options, turn.session.as_deref())
                    .await
                    .map_err(|error| {
                        Unstarted(format!(
                            "Could not start the agent's thread: {}",
                            redact_text(&format!("{error:#}"))
                        ))
                    })?,
            };
            events.started(&thread);
            options.thread_id = Some(thread.clone());
            options.prompt = turn.prompt;
            let report = runner.run_prompt(options).await?;
            if let Some(cost) = thread_cost(&report) {
                events.spent(&thread, cost);
            }
            if report.failed() {
                let message = report
                    .events
                    .iter()
                    .rev()
                    .find_map(|event| {
                        (event.kind == FrameworkEventKind::Failed)
                            .then(|| event.message.clone())
                            .flatten()
                    })
                    .unwrap_or_else(|| "The agent's turn failed".to_owned());
                // A model its provider doesn't know answers 404 before it
                // writes a word: the same turn again would fail the same way.
                if never_answered(&report) && message.contains(" 404") {
                    return Err(Unstarted(format!(
                        "{} isn't available from its provider: {message}",
                        turn.model
                    ))
                    .into());
                }
                bail!("{message}");
            }
            Ok(AgentReply {
                thread,
                text: crate::plan::draft::final_assistant_text(&report),
                goal: goal_outcome(&report),
            })
        })
    }

    fn models<'a>(&'a self, workspace: &'a Path) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            match self.runners.runner(workspace, None).await {
                Ok((runner, _)) => runner.session_models().to_vec(),
                Err(error) => {
                    tracing::warn!(%error, "could not list the models for a plan");
                    Vec::new()
                }
            }
        })
    }
}

/// What the turn's thread has cost, from the usage the turn ended with.
fn thread_cost(report: &AgentRunReport) -> Option<ThreadCost> {
    let usage: SessionUsage = report
        .events
        .iter()
        .rev()
        .find(|event| event.kind == FrameworkEventKind::SessionUsage)
        .and_then(|event| {
            serde_json::from_value(event.payload.as_ref()?.get("usage")?.clone()).ok()
        })?;
    let micros = usage
        .cost
        .as_ref()
        .map_or(0, |cost| (cost.amount * 1_000_000.0).round() as u64);
    let unpriced = |cost: Option<&CostEstimate>, used: u64| cost.is_none() && used > 0;
    Some(ThreadCost {
        micros,
        unpriced: unpriced(
            usage.cost.as_ref(),
            usage.turns.total() + usage.compaction.total(),
        ) || usage.last_turn.as_ref().is_some_and(|turn| {
            unpriced(
                turn.cost.as_ref(),
                turn.generation.total() + turn.compaction.total(),
            )
        }),
    })
}

/// How the turn's last goal check went, if it had one.
fn goal_outcome(report: &crate::supervisor::AgentRunReport) -> Option<GoalOutcome> {
    let event = report
        .events
        .iter()
        .rev()
        .find(|event| event.kind == FrameworkEventKind::GoalChecked)?;
    let reason = event.message.clone().unwrap_or_default();
    let verdict = event.payload.as_ref()?.get("verdict")?.as_str()?;
    Some(match verdict {
        "met" => GoalOutcome::Met,
        "stuck" => GoalOutcome::Stuck(reason),
        // A turn that ends always ends on a final verdict; anything else
        // means the check didn't work.
        _ => GoalOutcome::Unchecked(reason),
    })
}

/// The effort to run `model` at: `asked`, or the highest level the model
/// offers below it. A plan's effort is a ceiling, and a model without
/// levels runs without one.
fn effort_for(runner: &FrameworkRunner, model: &str, asked: ThinkingLevel) -> ThinkingLevel {
    let rank = |level: ThinkingLevel| match level {
        ThinkingLevel::Off => 0,
        ThinkingLevel::Minimal => 1,
        ThinkingLevel::Low => 2,
        ThinkingLevel::Medium => 3,
        ThinkingLevel::High => 4,
        ThinkingLevel::ExtraHigh => 5,
        ThinkingLevel::Max => 6,
    };
    crate::settings::effort_levels(runner.model_registry(), model)
        .into_iter()
        .filter(|level| rank(*level) <= rank(asked))
        .max_by_key(|level| rank(*level))
        .unwrap_or(ThinkingLevel::Off)
}

/// Copy the project's settings from `workspace` into the folder at `root`,
/// refusing a committed link in their place, which would send the copy
/// somewhere else.
fn copy_settings(workspace: &Path, root: &Path) -> Result<()> {
    let from = workspace.join(".agenkitty");
    let to = root.join(".agenkitty");
    let linked = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    };
    for name in SETTINGS {
        let source = from.join(name);
        if !source.is_file() {
            continue;
        }
        let target = to.join(name);
        if linked(&to) || linked(&target) {
            bail!(
                "{} is a symbolic link; Snout won't copy settings through it",
                target.display()
            );
        }
        std::fs::create_dir_all(&to)
            .with_context(|| format!("Could not create {}", to.display()))?;
        std::fs::copy(&source, &target)
            .with_context(|| format!("Could not copy {} into the worktree", source.display()))?;
    }
    Ok(())
}

/// Sends each approval the session's profile asks for as a question.
struct AskingApprover {
    events: Arc<dyn TurnEvents>,
    /// The machine `machine.run` reaches.
    machine: Option<String>,
}

impl ToolApprover for AskingApprover {
    fn approve<'a>(&'a self, request: ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            let mut detail = redact_text(&request.reason);
            if let Some(value) = &request.detail {
                detail.push('\n');
                detail.push_str(&redact_text(&value.to_string()));
            }
            let question = Question {
                title: match &self.machine {
                    Some(machine) if request.tool_id == MACHINE_RUN_TOOL_ID => {
                        format!("Asks to run a command on {machine}")
                    }
                    _ => format!("Asks to use {}", redact_text(&request.tool_id)),
                },
                detail: Some(detail),
                choices: vec!["Allow".to_owned(), "Deny".to_owned()],
            };
            match self.events.ask(question).await {
                Some(0) => ApprovalDecision::Approved,
                Some(_) => ApprovalDecision::denied("The person denied it"),
                None => ApprovalDecision::denied("It couldn't be answered before the plan stopped"),
            }
        })
    }
}

/// Whether a failed turn ended before its model wrote anything or used a
/// tool.
fn never_answered(report: &AgentRunReport) -> bool {
    !report.events.iter().any(|event| {
        matches!(
            event.kind,
            FrameworkEventKind::AssistantText
                | FrameworkEventKind::ToolStarted
                | FrameworkEventKind::ToolCompleted
                | FrameworkEventKind::ToolFileChanges
        )
    })
}

/// The run's tool hooks, as the runner hears them: each call once approved,
/// and each batch once it ended.
struct EventHooks(Arc<dyn TurnEvents>);

impl ToolHooks for EventHooks {
    fn before_tool<'a>(&'a self, call: &'a ToolCall) -> BoxFuture<'a, ToolDecision> {
        self.0.before_tool(call)
    }

    fn tools_ended<'a>(&'a self, ended: &'a [ToolEnded]) -> BoxFuture<'a, ()> {
        self.0.tools_ended(ended)
    }
}
