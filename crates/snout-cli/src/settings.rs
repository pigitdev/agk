use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Result, ensure};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use snout_agent::{
    PolicyDecision, PolicyEvaluator, SessionConfiguration, SessionIdentity, ToolMode, ToolProfile,
};
use snout_core::{ModelRef, ThinkingLevel, ToolCall, ToolSideEffectPolicy};

use crate::supervisor::AgentRunOptions;

#[derive(Clone, Debug, Default)]
pub(crate) struct ConfigChange {
    pub model: Option<String>,
    pub effort: Option<ThinkingLevel>,
    pub profile: Option<ToolProfile>,
    /// `Some(None)` clears the goal.
    pub goal: Option<Option<String>>,
    /// Puts the session into planning, or takes it out.
    pub planning: Option<bool>,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionSettings {
    pub workspace: PathBuf,
    /// The person's `machines.toml`, for a planning turn to choose from.
    pub machines: Option<PathBuf>,
    pub models: Vec<String>,
    pub registry: Arc<snout::server::ModelRegistry>,
    pub default_effort: Option<ThinkingLevel>,
    pub thought_summaries: bool,
    pub default_profile: ToolProfile,
    pub overrides: ConfigChange,
    /// The recipes this user lets Snout run (RFC-130).
    pub recipe_trust: Option<crate::recipes::RecipeTrust>,
}

impl SessionSettings {
    pub fn legacy_configuration(&self, identity: &SessionIdentity) -> SessionConfiguration {
        let model = if identity.model.contains('/') {
            identity.model.clone()
        } else {
            self.models
                .iter()
                .find(|model| {
                    model
                        .split_once('/')
                        .is_some_and(|(_, id)| id == identity.model)
                })
                .cloned()
                .unwrap_or_else(|| identity.model.clone())
        };
        SessionConfiguration {
            model,
            effort: ThinkingLevel::Off,
            tool_profile: ToolProfile::Configured,
            tool_ids: identity.tool_ids.clone(),
            goal: None,
            goal_owner: None,
            planning: false,
            goal_hand_off: None,
        }
    }

    pub fn resolve(
        &self,
        options: &AgentRunOptions,
        saved: Option<SessionConfiguration>,
        change: &ConfigChange,
        policy: &PolicyEvaluator,
    ) -> Result<SessionConfiguration> {
        let model = change
            .model
            .clone()
            .or_else(|| saved.as_ref().map(|config| config.model.clone()))
            .unwrap_or_else(|| options.model.clone());
        ensure!(
            self.models.contains(&model),
            "session model is outside the host model list"
        );

        let supported = effort_levels(&self.registry, &model);
        let effort = match change
            .effort
            .or_else(|| saved.is_none().then_some(self.default_effort).flatten())
        {
            Some(effort) => {
                ensure!(
                    supported.contains(&effort),
                    "reasoning effort is unavailable for the selected model"
                );
                effort
            }
            None => {
                let preferred = saved
                    .as_ref()
                    .map(|config| config.effort)
                    .unwrap_or_default();
                if supported.contains(&preferred) {
                    preferred
                } else {
                    ThinkingLevel::Off
                }
            }
        };
        let tool_profile = change.profile.unwrap_or_else(|| {
            saved
                .as_ref()
                .map_or(self.default_profile, |config| config.tool_profile)
        });
        let goal = match &change.goal {
            Some(goal) => goal
                .as_deref()
                .map(str::trim)
                .filter(|goal| !goal.is_empty())
                .map(str::to_owned),
            None => saved.as_ref().and_then(|config| config.goal.clone()),
        };
        let planning = change
            .planning
            .unwrap_or_else(|| saved.as_ref().is_some_and(|config| config.planning));
        // Setting or clearing the goal takes it back from a plan, and from
        // its way to one.
        let (goal_owner, goal_hand_off) = match &change.goal {
            Some(_) => (None, None),
            None => saved.as_ref().map_or((None, None), |config| {
                (config.goal_owner.clone(), config.goal_hand_off.clone())
            }),
        };
        let mut tool_ids = profile_tools(&options.tool_ids, tool_profile, policy);
        // The saved set is a ceiling on automatic resume. A new explicit
        // profile selection can opt back into tools allowed by the host today.
        if change.profile.is_none()
            && let Some(saved) = saved
        {
            tool_ids.retain(|id| saved.tool_ids.contains(id));
        }
        Ok(SessionConfiguration {
            model,
            effort,
            tool_profile,
            tool_ids,
            goal,
            goal_owner,
            planning,
            goal_hand_off,
        })
    }

    pub fn config_options(&self, config: &SessionConfiguration) -> Value {
        let models: Vec<_> = self
            .models
            .iter()
            .map(|model| {
                let metadata = self.registry.lookup(&ModelRef::new(model.as_str()));
                let context = metadata.as_ref().and_then(|entry| entry.context_window);
                let images = metadata.as_ref().and_then(|entry| entry.vision);
                let reasoning = metadata.as_ref().and_then(|entry| entry.reasoning);
                json!({"value":model,"name":model, "_meta":{
                    "io.github.pigitdev.snout/imageInput": images == Some(true),
                    (snout_core::stream::MODEL_DETAILS_META):{"contextWindow":context,"images":images,"reasoning":reasoning}
                }})
            })
            .collect();
        let mut controls = vec![json!({
            "id":"model","name":"Model","type":"select","category":"model",
            "currentValue":config.model,"options":models
        })];
        let efforts = effort_levels(&self.registry, &config.model);
        if efforts.len() > 1 {
            controls.push(json!({
                "id":"effort", "name":"Reasoning effort", "type":"select", "category":"thought_level",
                "currentValue":config.effort, "options":effort_options(&self.registry, &config.model)
            }));
        }
        controls.push(json!({
            "id":"tools", "name":"Permission mode", "type":"select", "category":"mode",
            "currentValue":config.tool_profile,
            "options":[
                {"value":ToolProfile::Auto,"name":"Auto","description":"Allow ordinary workspace edits, commands in the sandbox, and web searches. Ask about git changes and higher-risk actions."},
                {"value":ToolProfile::Configured,"name":"Manual","description":"Review actions that require approval under workspace rules."},
                {"value":ToolProfile::ReadOnly,"name":"Read only","description":"Inspect the workspace with read-only tools."},
                {"value":ToolProfile::None,"name":"No tools"}
            ]
        }));
        json!(controls)
    }
}

pub(crate) fn profile_tools(
    ids: &[String],
    profile: ToolProfile,
    policy: &PolicyEvaluator,
) -> Vec<String> {
    ids.iter()
        .filter(|id| {
            policy.spec(id).is_some_and(|spec| {
                policy.effective_mode(spec) != ToolMode::Deny
                    && match profile {
                        ToolProfile::Auto | ToolProfile::Configured => true,
                        ToolProfile::ReadOnly => {
                            spec.class == snout_agent::ToolClass::Read
                                && spec.descriptor.side_effect == ToolSideEffectPolicy::ReadOnly
                        }
                        ToolProfile::None => false,
                    }
            })
        })
        .cloned()
        .collect()
}

pub(crate) fn session_tool_decision(
    policy: &PolicyEvaluator,
    profile: Option<ToolProfile>,
    workspace: Option<&Path>,
    call: &ToolCall,
) -> PolicyDecision {
    let decision = policy.evaluate_call(call);
    if profile == Some(ToolProfile::Auto)
        && matches!(decision, PolicyDecision::Ask { .. })
        && policy
            .spec(&call.tool_id)
            .is_some_and(|spec| policy.explicit_mode(spec).is_none())
    {
        if crate::tools::provider_web::is_auto_allowed(&call.tool_id) {
            return PolicyDecision::Allow;
        }
        let Some(workspace) = workspace else {
            return decision;
        };
        if crate::tools::fs::is_auto_edit(workspace, call)
            || crate::tools::patch::is_auto_patch(workspace, call)
        {
            return PolicyDecision::Allow;
        }
        #[cfg(unix)]
        {
            // A read-only command runs in the tighter read-only sandbox.
            if let Some(args) = crate::tools::process::auto_read_args(workspace, call) {
                return PolicyDecision::Rewrite { args };
            }
            if crate::tools::process::auto_runs(call) {
                return PolicyDecision::Allow;
            }
        }
    }
    decision
}

pub(crate) fn effort_levels(
    registry: &snout::server::ModelRegistry,
    model: &str,
) -> Vec<ThinkingLevel> {
    use ThinkingLevel::{High, Low, Medium, Off};
    let mut levels = vec![Off];
    if let Some(entry) = registry.lookup(&ModelRef::new(model))
        && entry.reasoning != Some(false)
    {
        if let Some(advertised) = &entry.effort_levels {
            levels.extend(
                advertised
                    .iter()
                    .filter_map(|level| parse_choice::<ThinkingLevel>(level).ok())
                    .filter(|level| *level != Off),
            );
            levels.sort_by_key(|level| match level {
                Off => 0,
                ThinkingLevel::Minimal => 1,
                Low => 2,
                Medium => 3,
                High => 4,
                ThinkingLevel::ExtraHigh => 5,
                ThinkingLevel::Max => 6,
            });
            levels.dedup();
        } else if entry.thinking_style == Some(snout::server::ThinkingStyle::Budget) {
            levels.extend([Low, Medium, High]);
        } else if entry.reasoning == Some(true) {
            levels.push(Medium);
        }
    }
    levels
}

pub(crate) fn effort_options(registry: &snout::server::ModelRegistry, model: &str) -> Vec<Value> {
    effort_levels(registry, model)
        .iter()
        .map(|level| {
            let name = match level {
                ThinkingLevel::Off => "Provider default",
                ThinkingLevel::Minimal => "Minimal",
                ThinkingLevel::Low => "Low",
                ThinkingLevel::Medium => "Medium",
                ThinkingLevel::High => "High",
                ThinkingLevel::ExtraHigh => "Extra High",
                ThinkingLevel::Max => "Maximum",
            };
            json!({"value":level,"name":name})
        })
        .collect()
}

pub(crate) fn parse_choice<T: DeserializeOwned>(value: &str) -> Result<T, String> {
    serde_json::from_value(json!(value)).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use snout_agent::config::PolicyConfigSection;

    #[test]
    fn auto_applies_ordinary_edits_but_keeps_workspace_approval_rules() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".agenkitty")).unwrap();
        let defaults = PolicyEvaluator::new(
            PolicyConfigSection::default(),
            crate::tools::builtin_tool_specs(),
        );
        let call = |id, args| ToolCall::new("fixture-call", id, args);
        let write = call("fs.write", json!({"path":"file.txt","content":"fixture"}));
        let evaluate = |policy: &PolicyEvaluator, profile, call: &ToolCall| {
            session_tool_decision(policy, Some(profile), Some(&root), call)
        };
        assert_eq!(ToolProfile::default(), ToolProfile::Auto);
        assert_eq!(
            evaluate(&defaults, ToolProfile::Auto, &write),
            PolicyDecision::Allow
        );
        let patch = call(
            "patch.apply",
            json!({"patch":
            "*** Begin Patch\n*** Add File: src/new.rs\n+fn fixture() {}\n*** End Patch"}),
        );
        assert_eq!(
            evaluate(&defaults, ToolProfile::Auto, &patch),
            PolicyDecision::Allow
        );
        // It can't run, so there is nothing to ask about.
        let unreadable = call(
            "patch.apply",
            json!({"patch": "--- a/.agenkitty/config.toml\n+++ b/.agenkitty/config.toml\n"}),
        );
        assert_eq!(
            evaluate(&defaults, ToolProfile::Auto, &unreadable),
            PolicyDecision::Allow
        );
        assert!(matches!(
            evaluate(&defaults, ToolProfile::Configured, &write),
            PolicyDecision::Ask { .. }
        ));
        for call in [
            call(
                "fs.write",
                json!({"path":"../outside.txt","content":"fixture"}),
            ),
            call(
                "fs.write",
                json!({"path":".agenkitty/config.toml","content":"fixture"}),
            ),
            call("fs.write", json!({"path":".mcp.json","content":"{}"})),
            call(
                "patch.apply",
                json!({"patch":
                "*** Begin Patch\n*** Add File: .cargo/config.toml\n+[build]\n*** End Patch"}),
            ),
            call(
                "patch.apply",
                json!({"patch":
                "*** Begin Patch\n*** Delete File: file.txt\n*** End Patch"}),
            ),
            call("fs.remove", json!({"path":"file.txt"})),
        ] {
            assert!(matches!(
                evaluate(&defaults, ToolProfile::Auto, &call),
                PolicyDecision::Ask { .. }
            ));
        }
        for mode in [ToolMode::Ask, ToolMode::Deny] {
            let policy = PolicyEvaluator::new(
                PolicyConfigSection {
                    write_mode: Some(mode),
                    ..Default::default()
                },
                crate::tools::builtin_tool_specs(),
            );
            assert_eq!(
                evaluate(&policy, ToolProfile::Auto, &write),
                policy.evaluate_call(&write)
            );
        }
    }

    #[test]
    fn auto_searches_the_web_without_asking_unless_network_policy_says_otherwise() {
        let call = |id| ToolCall::new("fixture-call", id, json!({"query":"rust"}));
        let decide = |network_mode, profile, id| {
            let policy = PolicyEvaluator::new(
                PolicyConfigSection {
                    network_mode,
                    ..Default::default()
                },
                crate::tools::builtin_tool_specs(),
            );
            session_tool_decision(&policy, Some(profile), None, &call(id))
        };
        let asks = |decision| matches!(decision, PolicyDecision::Ask { .. });
        for id in ["web.search", "research.status"] {
            assert_eq!(decide(None, ToolProfile::Auto, id), PolicyDecision::Allow);
            assert!(asks(decide(None, ToolProfile::Configured, id)));
            assert!(asks(decide(Some(ToolMode::Ask), ToolProfile::Auto, id)));
            assert!(matches!(
                decide(Some(ToolMode::Deny), ToolProfile::Auto, id),
                PolicyDecision::Deny { .. }
            ));
        }
        // Deep Research is a long job the provider charges for.
        assert!(asks(decide(None, ToolProfile::Auto, "research.start")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn auto_read_commands_respect_explicit_command_policy() {
        use crate::tools::process::auto_read_args;

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let call = ToolCall::new("fixture-read", "process.run", json!({"command":["pwd"]}));
        if auto_read_args(root, &call).is_none() {
            return;
        }
        for (mode, profile, expected) in [
            (None, ToolProfile::Auto, "read-only"),
            (None, ToolProfile::Configured, "ask"),
            (Some(ToolMode::Ask), ToolProfile::Auto, "ask"),
            (Some(ToolMode::Deny), ToolProfile::Auto, "deny"),
        ] {
            let policy = PolicyEvaluator::new(
                PolicyConfigSection {
                    command_mode: mode,
                    ..Default::default()
                },
                crate::tools::builtin_tool_specs(),
            );
            let actual = match session_tool_decision(&policy, Some(profile), Some(root), &call) {
                PolicyDecision::Rewrite { .. } => "read-only",
                PolicyDecision::Ask { .. } => "ask",
                PolicyDecision::Deny { .. } => "deny",
                PolicyDecision::Allow => "allow",
            };
            assert_eq!(actual, expected);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn auto_runs_sandboxed_commands_but_asks_about_git_changes_and_secrets() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let call = |id, args| ToolCall::new("fixture-call", id, args);
        let build = call("process.run", json!({"command":["cargo","build"]}));
        if !crate::tools::process::auto_runs(&build) {
            // No kernel sandbox here: Auto asks, as it must.
            return;
        }
        let decide = |mode, profile, call: &ToolCall| {
            let policy = PolicyEvaluator::new(
                PolicyConfigSection {
                    command_mode: mode,
                    ..Default::default()
                },
                crate::tools::builtin_tool_specs(),
            );
            session_tool_decision(&policy, Some(profile), Some(root), call)
        };
        let asks = |decision| matches!(decision, PolicyDecision::Ask { .. });
        for runs in [
            build.clone(),
            call(
                "process.run",
                json!({"command":["cargo fmt && cargo test"],"shell":true}),
            ),
            call("process.spawn", json!({"command":["npm","run","dev"]})),
            call("process.write", json!({"handle_id":"h1","data":"y"})),
        ] {
            assert_eq!(
                decide(None, ToolProfile::Auto, &runs),
                PolicyDecision::Allow,
                "{runs:?}"
            );
            assert!(asks(decide(None, ToolProfile::Configured, &runs)));
            assert!(asks(decide(Some(ToolMode::Ask), ToolProfile::Auto, &runs)));
        }
        for asked in [
            call("process.run", json!({"command":["git","push"]})),
            call(
                "process.run",
                json!({"command":["cargo fmt && git commit -am fmt"],"shell":true}),
            ),
            call("process.spawn", json!({"command":["git","fetch","--all"]})),
            call(
                "process.write",
                json!({"handle_id":"h1","data":"git reset --hard"}),
            ),
            call(
                "process.run",
                json!({"command":["cargo","publish"],"secret_env":{"TOKEN":"handle"}}),
            ),
        ] {
            assert!(asks(decide(None, ToolProfile::Auto, &asked)), "{asked:?}");
        }
    }
}
