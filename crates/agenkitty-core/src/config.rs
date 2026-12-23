use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::policy::ToolMode;

/// Project-local Agenkitty config. Unknown keys are hard parse errors
/// (`deny_unknown_fields`): a misspelled policy key must never silently run
/// under the defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgenkittyConfig {
    #[serde(default)]
    pub agent: AgentConfigSection,
    #[serde(default)]
    pub workspace: WorkspaceConfigSection,
    #[serde(default)]
    pub policy: PolicyConfigSection,
    #[serde(default)]
    pub skills: SkillsConfigSection,
    #[serde(default)]
    pub sandbox: SandboxConfigSection,
    #[serde(default)]
    pub web: WebConfigSection,
    #[serde(default)]
    pub titles: TitlesConfigSection,
    #[serde(default)]
    pub goals: GoalsConfigSection,
    #[serde(default)]
    pub plan: PlanConfigSection,
    #[serde(default)]
    pub evals: EvalsConfigSection,
    #[serde(default)]
    pub ship: ShipConfigSection,
    #[serde(default)]
    pub tui: TuiConfigSection,
}

// `default`: a partial `[agent]` table (e.g. only `model`) fills its other
// fields from `Default` rather than failing on a missing `id`/`model`.
// `deny_unknown_fields` still rejects typos — the two compose.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfigSection {
    pub id: String,
    pub model: String,
    #[serde(default)]
    pub instructions: Vec<PathBuf>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default = "default_max_steps")]
    pub max_steps_per_turn: u32,
    /// When Snout's client goes away, how long it waits for a session's turns
    /// to stop and its tools to close. Unset, it waits until they have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shutdown_wait_seconds: Option<u64>,
    /// How long a model request may get nothing back from the provider
    /// before it fails, so a request the provider never answers doesn't hold
    /// its turn. Unset, Snout waits as long as the model takes. A model that
    /// thinks without streaming sends nothing while it thinks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_silence_seconds: Option<u64>,
}

impl Default for AgentConfigSection {
    fn default() -> Self {
        Self {
            id: "agenkitty".to_string(),
            model: "local/default".to_string(),
            instructions: vec![PathBuf::from("AGENTS.md")],
            tools: Vec::new(),
            max_steps_per_turn: default_max_steps(),
            shutdown_wait_seconds: None,
            model_silence_seconds: None,
        }
    }
}

// See `AgentConfigSection`: a partial `[workspace]` table fills the rest from
// `Default`; unknown keys are still rejected.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfigSection {
    pub root: PathBuf,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default = "default_excludes")]
    pub exclude: Vec<String>,
    /// Folders that commands run by the process tools may write to, besides
    /// the workspace and `/tmp`. Relative paths resolve against the project
    /// root; a folder that does not exist is not granted.
    #[serde(default)]
    pub writable_roots: Vec<PathBuf>,
}

impl Default for WorkspaceConfigSection {
    fn default() -> Self {
        Self {
            root: PathBuf::from("."),
            include: Vec::new(),
            exclude: default_excludes(),
            writable_roots: vec![PathBuf::from(".")],
        }
    }
}

/// How commands run by the process tools are confined.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxConfigSection {
    /// Let commands open network sockets (`AF_INET`/`AF_INET6`). Off by
    /// default. Turning it on also lets a command reach local servers that run
    /// outside the sandbox, such as a compiler cache.
    pub network: bool,
}

/// Settings for the provider web tools (`web.search`, `research.start`,
/// `research.status`). Each limit is unset by default, which means no limit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebConfigSection {
    /// The model `web.search` asks, from the session's provider. Unset, it
    /// asks the session's chat model, which must support the provider's web
    /// search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_model: Option<String>,
    /// The Gemini Deep Research agent `research.start` runs. Unset, the
    /// agent this release was tested with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub research_agent: Option<String>,
    /// The largest provider reply, in bytes, a web tool reads before it fails.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_reply_bytes: Option<u64>,
    /// Output tokens the provider may use for one search answer. Unset, the
    /// field is left out of the request; Anthropic requires one, so it gets
    /// the model's own output maximum from the model list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// Searches the provider may run for one `web.search` call. Only
    /// Anthropic offers this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_searches: Option<u32>,
}

/// How sessions are named.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TitlesConfigSection {
    /// The model that names sessions, from the session's provider. Unset, the
    /// session's own chat model names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// How goals set with `/goal`, and the goals of plan tasks, are checked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoalsConfigSection {
    /// The model that checks a goal when the agent is about to stop, from
    /// the session's provider. Unset, the session's own chat model checks it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Limits for plans that start on their own (RFC-123): a goal that
/// outgrows its session becomes a plan, and the plan starts without asking
/// when every field here is set and its draft asks the person nothing.
/// While any is unset, the draft waits for Start. Snout sets none of its own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlanConfigSection {
    /// The coordinator's model and effort.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinator: Option<crate::plan::CoordinatorSpec>,
    /// The models workers may use, and their highest effort.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workers: Option<crate::plan::WorkersSpec>,
    /// How many tasks run at once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_once: Option<usize>,
    /// Which questions the coordinator may answer on its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<crate::plan::AnswersPolicy>,
    /// What a plan may spend, or `"none"` for no budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<PlanBudget>,
    /// The machines a plan may use; `[]` keeps it on this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machines: Option<Vec<String>>,
}

/// `[ship]`: how a pushed branch is reviewed and watched (RFC-131).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShipConfigSection {
    /// The model that reviews the change. Unset, the session's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// How often the pull request is read.
    #[serde(with = "span")]
    pub check_every: std::time::Duration,
    /// How long the watch goes on. Unset, until the pull request is merged
    /// or closed.
    #[serde(with = "optional_span", skip_serializing_if = "Option::is_none")]
    pub limit: Option<std::time::Duration>,
}

impl Default for ShipConfigSection {
    fn default() -> Self {
        Self {
            reviewer: None,
            check_every: std::time::Duration::from_secs(60),
            limit: None,
        }
    }
}

/// `[evals]`: how the commands that judge a plan's tasks run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EvalsConfigSection {
    /// How many evals that usually end within `fast_limit` run at once.
    pub fast_slots: usize,
    /// How many of the others run at once.
    pub build_slots: usize,
    /// How long an eval may take in a fast slot. One that takes longer
    /// starts again in a build slot.
    #[serde(with = "span")]
    pub fast_limit: std::time::Duration,
    /// Folders git doesn't track that a slot keeps from one eval to the
    /// next, such as a build's.
    pub keep: Vec<String>,
    /// How long an eval may take in a build slot. Unset, as long as it
    /// takes. A task whose eval runs out of time ends unchecked.
    #[serde(with = "optional_span", skip_serializing_if = "Option::is_none")]
    pub limit: Option<std::time::Duration>,
}

impl Default for EvalsConfigSection {
    fn default() -> Self {
        Self {
            fast_slots: 2,
            build_slots: 1,
            fast_limit: std::time::Duration::from_secs(10),
            keep: vec!["target".to_owned()],
            limit: None,
        }
    }
}

/// A length of time as a person writes it: `10s`, `30m`, `2h`.
mod span {
    use std::time::Duration;

    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub(super) fn write(span: Duration) -> String {
        match span.as_secs() {
            secs if secs > 0 && secs % 3600 == 0 => format!("{}h", secs / 3600),
            secs if secs > 0 && secs % 60 == 0 => format!("{}m", secs / 60),
            secs => format!("{secs}s"),
        }
    }

    pub(super) fn read(text: &str) -> Result<Duration, String> {
        let wrong = || format!("`{text}` isn't a length of time, such as `10s`, `30m` or `2h`");
        let text = text.trim();
        let unit = text.chars().last().ok_or_else(wrong)?;
        let seconds = match unit {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            _ => return Err(wrong()),
        };
        text[..text.len() - 1]
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|count| count.checked_mul(seconds))
            .filter(|seconds| *seconds > 0)
            .map(Duration::from_secs)
            .ok_or_else(wrong)
    }

    pub(super) fn serialize<S: Serializer>(span: &Duration, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&write(*span))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Duration, D::Error> {
        read(&String::deserialize(from)?).map_err(D::Error::custom)
    }
}

mod optional_span {
    use std::time::Duration;

    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub(super) fn serialize<S: Serializer>(
        span: &Option<Duration>,
        to: S,
    ) -> Result<S::Ok, S::Error> {
        match span {
            Some(span) => to.serialize_str(&super::span::write(*span)),
            None => to.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        from: D,
    ) -> Result<Option<Duration>, D::Error> {
        Option::<String>::deserialize(from)?
            .map(|text| super::span::read(&text).map_err(D::Error::custom))
            .transpose()
    }
}

/// A plan's budget in settings: an amount, or `"none"`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PlanBudget {
    Amount(f64),
    Word(NoBudget),
}

/// `"none"`: plans have no budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoBudget {
    None,
}

/// How the terminal interface looks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TuiConfigSection {
    /// `reduced` keeps spinners still, stops running squares blinking, and
    /// drops the light that runs across a working task's title. `NO_COLOR`
    /// does the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<Motion>,
}

/// How much the interface moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    #[default]
    Full,
    Reduced,
}

/// Per-class [`ToolMode`] overrides. `None` (the field absent from the config
/// file) defers to each tool's own spec-declared default mode; `Some(mode)`
/// overrides the whole class — tightening (`deny`) or loosening (`allow`).
/// Tools classed `Other` (secrets, MCP verbs) are never affected by these —
/// their spec mode / subsystem gate always rules.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfigSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_mode: Option<ToolMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_mode: Option<ToolMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_mode: Option<ToolMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_mode: Option<ToolMode>,
}

/// Agent Skills discovery + budget knobs (RFC-121). The host layer's skill
/// loader consumes these; this crate only carries the shape (wasm-safe serde
/// data, like every section here).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsConfigSection {
    pub enabled: bool,
    /// Ordered discovery roots; earlier roots win name collisions. Relative
    /// paths resolve against the project root.
    pub roots: Vec<PathBuf>,
    /// Byte budget for the always-on skill index in the system prompt.
    pub index_byte_budget: usize,
    /// Per-skill cap on the index entry (description + when_to_use).
    pub entry_byte_cap: usize,
    /// Cap on a `skill.use` body; excess is truncated loudly.
    pub body_byte_limit: usize,
}

impl Default for SkillsConfigSection {
    fn default() -> Self {
        Self {
            enabled: true,
            roots: vec![
                PathBuf::from(".agents/skills"),
                PathBuf::from(".claude/skills"),
            ],
            index_byte_budget: 16 * 1024,
            entry_byte_cap: 1536,
            body_byte_limit: 64 * 1024,
        }
    }
}

fn default_max_steps() -> u32 {
    8
}

fn default_excludes() -> Vec<String> {
    vec![
        "target/**".to_string(),
        ".git/**".to_string(),
        ".env*".to_string(),
        ".agenkitty/sessions/**".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_are_conservative() {
        let config = AgenkittyConfig::default();
        assert_eq!(config.agent.model, "local/default");
        assert!(config.workspace.exclude.iter().any(|p| p == ".env*"));
        // No class overrides by default: each tool's spec-declared mode rules.
        assert_eq!(config.policy, PolicyConfigSection::default());
        assert_eq!(config.policy.read_mode, None);
        assert_eq!(config.policy.command_mode, None);
    }

    #[test]
    fn policy_overrides_parse_from_toml() {
        let section: PolicyConfigSection =
            toml::from_str("write_mode = \"deny\"\nnetwork_mode = \"allow\"").unwrap();
        assert_eq!(section.write_mode, Some(ToolMode::Deny));
        assert_eq!(section.network_mode, Some(ToolMode::Allow));
        assert_eq!(section.read_mode, None);
        assert_eq!(section.command_mode, None);
    }

    #[test]
    fn evals_take_their_times_as_a_person_writes_them() {
        let read = |text: &str| toml::from_str::<AgenkittyConfig>(text).map(|config| config.evals);
        let defaults = read("").unwrap();
        assert_eq!(defaults.limit, None, "no limit until the person sets one");
        let set = read("[evals]\nfast_limit = \"2m\"\nlimit = \"1h\"\nkeep = []\n").unwrap();
        assert_eq!(set.fast_limit.as_secs(), 120);
        assert_eq!(set.limit.map(|limit| limit.as_secs()), Some(3600));
        let written = toml::to_string(&set).unwrap();
        assert!(written.contains("fast_limit = \"2m\""), "{written}");
        assert_eq!(toml::from_str::<EvalsConfigSection>(&written).unwrap(), set);
        for wrong in ["10", "0s", "ten s", "", "5 é"] {
            let error = read(&format!("[evals]\nlimit = \"{wrong}\"\n")).unwrap_err();
            assert!(error.to_string().contains("length of time"), "{error}");
        }
    }

    #[test]
    fn agk_waits_on_shutdown_until_a_wait_is_set() {
        assert_eq!(AgenkittyConfig::default().agent.shutdown_wait_seconds, None);
        let config: AgenkittyConfig =
            toml::from_str("[agent]\nshutdown_wait_seconds = 30\n[tui]\nmotion = \"reduced\"")
                .unwrap();
        assert_eq!(config.agent.shutdown_wait_seconds, Some(30));
        assert_eq!(config.tui.motion, Some(Motion::Reduced));
    }

    #[test]
    fn agk_waits_on_a_silent_model_until_a_limit_is_set() {
        assert_eq!(AgenkittyConfig::default().agent.model_silence_seconds, None);
        let config: AgenkittyConfig =
            toml::from_str("[agent]\nmodel_silence_seconds = 300\n").unwrap();
        assert_eq!(config.agent.model_silence_seconds, Some(300));
    }

    #[test]
    fn plans_start_on_their_own_only_within_limits_the_person_set() {
        assert_eq!(
            AgenkittyConfig::default().plan,
            PlanConfigSection::default()
        );
        let config: AgenkittyConfig = toml::from_str(
            "[plan]\n\
             coordinator = { model = \"anthropic/claude-opus-5-5\", effort = \"high\" }\n\
             workers = { models = [\"anthropic/*\"], effort = \"medium\" }\n\
             at_once = 3\n\
             answers = \"not-critical\"\n\
             budget = \"none\"\n\
             machines = []\n",
        )
        .unwrap();
        let plan = config.plan;
        assert_eq!(
            plan.coordinator.map(|spec| (spec.model, spec.effort)),
            Some((
                "anthropic/claude-opus-5-5".to_owned(),
                crate::plan::PlanEffort::High
            ))
        );
        assert_eq!(plan.at_once, Some(3));
        assert_eq!(plan.budget, Some(PlanBudget::Word(NoBudget::None)));
        assert_eq!(plan.machines, Some(Vec::new()));
        let spend: AgenkittyConfig = toml::from_str("[plan]\nbudget = 5\n").unwrap();
        assert_eq!(spend.plan.budget, Some(PlanBudget::Amount(5.0)));
        assert!(toml::from_str::<AgenkittyConfig>("[plan]\nbudget = \"lots\"\n").is_err());
    }

    #[test]
    fn misspelled_config_keys_are_hard_errors() {
        // A typo must never silently fail open to the default policy.
        assert!(toml::from_str::<PolicyConfigSection>("write_mdoe = \"deny\"").is_err());
        assert!(toml::from_str::<AgenkittyConfig>("[polciy]\nwrite_mode = \"deny\"").is_err());
    }

    #[test]
    fn skills_section_defaults_and_overrides() {
        let config = AgenkittyConfig::default();
        assert!(config.skills.enabled);
        assert_eq!(
            config.skills.roots,
            vec![
                PathBuf::from(".agents/skills"),
                PathBuf::from(".claude/skills")
            ]
        );

        let config: AgenkittyConfig =
            toml::from_str("[skills]\nenabled = false\nroots = [\"vendor/skills\"]\n").unwrap();
        assert!(!config.skills.enabled);
        assert_eq!(config.skills.roots, vec![PathBuf::from("vendor/skills")]);
        assert_eq!(config.skills.index_byte_budget, 16 * 1024); // defaulted

        // Typos in the section are hard errors like everywhere else.
        assert!(toml::from_str::<AgenkittyConfig>("[skills]\nenbaled = false\n").is_err());
    }

    #[test]
    fn partial_sections_fill_the_rest_from_defaults() {
        // A partial [agent]/[workspace] table must not fail on the fields it
        // omits — they fall back to Default while unknown keys still error.
        let config: AgenkittyConfig = toml::from_str(
            "[agent]\nmodel = \"anthropic/claude\"\n\n[workspace]\nwritable_roots = [\"src\"]\n",
        )
        .unwrap();
        assert_eq!(config.agent.model, "anthropic/claude");
        assert_eq!(config.agent.id, "agenkitty"); // defaulted
        assert_eq!(config.workspace.writable_roots, vec![PathBuf::from("src")]);
        assert_eq!(config.workspace.root, PathBuf::from(".")); // defaulted

        // Unknown keys inside a partial section still hard-error.
        assert!(toml::from_str::<AgenkittyConfig>("[agent]\nmdoel = \"x\"\n").is_err());
    }

    #[test]
    fn commands_stay_off_the_network_unless_the_sandbox_section_says_so() {
        assert!(!AgenkittyConfig::default().sandbox.network);
        let config: AgenkittyConfig = toml::from_str("[sandbox]\nnetwork = true\n").unwrap();
        assert!(config.sandbox.network);
        assert!(toml::from_str::<AgenkittyConfig>("[sandbox]\nnetwrok = true\n").is_err());
    }

    #[test]
    fn web_tools_have_no_limits_unless_the_web_section_sets_them() {
        assert_eq!(AgenkittyConfig::default().web, WebConfigSection::default());
        assert_eq!(AgenkittyConfig::default().web.max_reply_bytes, None);
        let config: AgenkittyConfig =
            toml::from_str("[web]\nmax_output_tokens = 4000\nmax_searches = 5\n").unwrap();
        assert_eq!(config.web.max_output_tokens, Some(4000));
        assert_eq!(config.web.max_searches, Some(5));
        assert_eq!(config.web.max_reply_bytes, None);
        assert!(toml::from_str::<AgenkittyConfig>("[web]\nmax_serches = 5\n").is_err());
    }
}
