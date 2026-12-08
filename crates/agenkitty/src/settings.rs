use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use agenkitty_core::{
    PolicyDecision, PolicyEvaluator, SessionConfiguration, SessionIdentity, ToolMode, ToolProfile,
};
use agk_core::{ModelRef, ThinkingLevel, ToolCall, ToolSideEffectPolicy};
use anyhow::{Result, ensure};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::supervisor::AgentRunOptions;

pub(crate) const CODE_MODE_READ_TOOLS: [&str; 3] = [
    crate::tools::FS_SEARCH_TOOL_ID,
    crate::tools::FS_READ_TOOL_ID,
    crate::tools::FS_LIST_TOOL_ID,
];

#[derive(Clone, Debug, Default)]
pub(crate) struct ConfigChange {
    pub model: Option<String>,
    pub effort: Option<ThinkingLevel>,
    pub profile: Option<ToolProfile>,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionSettings {
    pub workspace: PathBuf,
    pub models: Vec<String>,
    pub model_listing: BTreeMap<String, ModelListing>,
    pub default_effort: Option<ThinkingLevel>,
    pub thought_summaries: bool,
    pub default_profile: ToolProfile,
    pub overrides: ConfigChange,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ModelListing {
    pub context: Option<u64>,
    pub images: Option<bool>,
    pub reasoning: Option<bool>,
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

        let supported = effort_levels(&model);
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
        })
    }

    pub fn config_options(&self, config: &SessionConfiguration) -> Value {
        let models: Vec<_> = self
            .models
            .iter()
            .map(|model| {
                let id = ModelRef::new(model.as_str());
                let catalog = agk::server::catalog::lookup(&id).or_else(|| {
                    (id.provider() == Some("openrouter"))
                        .then(|| agk::server::catalog::lookup(&ModelRef::new(id.model())))
                        .flatten()
                });
                let listed = self.model_listing.get(model).cloned().unwrap_or_default();
                let context = listed.context.or_else(|| catalog.map(|entry| u64::from(entry.context_window)));
                let images = listed.images.or_else(|| catalog.map(|entry| entry.vision));
                let reasoning = listed.reasoning.or_else(|| catalog.map(|entry| entry.reasoning))
                    .or_else(|| (effort_levels(model).len() > 1).then_some(true));
                json!({"value":model,"name":model, "_meta":{
                    "io.github.pigitdev.agk/imageInput":crate::attachments::model_accepts_images(model),
                    (agk_core::stream::MODEL_DETAILS_META):{"contextWindow":context,"images":images,"reasoning":reasoning}
                }})
            })
            .collect();
        let mut controls = vec![json!({
            "id":"model","name":"Model","type":"select","category":"model",
            "currentValue":config.model,"options":models
        })];
        let efforts = effort_levels(&config.model);
        if efforts.len() > 1 {
            controls.push(json!({
                "id":"effort", "name":"Reasoning effort", "type":"select", "category":"thought_level",
                "currentValue":config.effort, "options":effort_options(&config.model)
            }));
        }
        controls.push(json!({
            "id":"tools", "name":"Permission mode", "type":"select", "category":"mode",
            "currentValue":config.tool_profile,
            "options":[
                {"value":ToolProfile::Auto,"name":"Auto","description":"Allow ordinary workspace edits and known read-only commands. Ask about higher-risk actions."},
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
                            spec.class == agenkitty_core::ToolClass::Read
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
        && let Some(workspace) = workspace
    {
        if crate::tools::fs::is_auto_edit(workspace, call)
            || crate::tools::patch::is_auto_patch(workspace, call)
        {
            return PolicyDecision::Allow;
        }
        #[cfg(unix)]
        if let Some(args) = crate::tools::process::auto_read_args(workspace, call) {
            return PolicyDecision::Rewrite { args };
        }
    }
    decision
}

pub(crate) fn effort_levels(model: &str) -> &'static [ThinkingLevel] {
    use ThinkingLevel::{High, Low, Medium, Off};
    let model = ModelRef::new(model);
    if let Some(capabilities) = agk::server::catalog::routed_model_capabilities(&model) {
        if !capabilities.efforts.is_empty() {
            return &capabilities.efforts;
        }
        return match model.provider() {
            Some("qwen") if capabilities.toggle || capabilities.budget => &[Off, Medium],
            Some("anthropic" | "gemini") if capabilities.budget => &[Off, Low, Medium, High],
            _ => &[Off],
        };
    }
    &[Off]
}

pub(crate) fn effort_options(model: &str) -> Vec<Value> {
    let capabilities = agk::server::catalog::model_capabilities(&ModelRef::new(model));
    effort_levels(model)
        .iter()
        .map(|level| {
            let name = match level {
                ThinkingLevel::Off => "Provider default",
                ThinkingLevel::Minimal => "Minimal",
                ThinkingLevel::Low => "Low",
                ThinkingLevel::Medium
                    if model.starts_with("qwen/")
                        && capabilities
                            .is_none_or(|capabilities| capabilities.efforts.is_empty()) =>
                {
                    "Thinking on"
                }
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
    use agenkitty_core::config::PolicyConfigSection;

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
}
