/// Where a repository keeps its recipes, from its root.
pub const RECIPES_FILE: &str = ".agenkitty/recipes.toml";
/// The tool that runs a repository's test commands.
pub const TEST_TOOL: &str = "test";
/// The `_meta` key of a finished `test` call's [`TestReport`](super::TestReport).
pub const TEST_REPORT_META: &str = "_snout/testReport";
/// ACP: the person saved the recipes in their own editor, so Snout runs them
/// as they stand. Params: `sessionId`, `text` (what they saved).
pub const RECIPES_TRUST_REQUEST: &str = "_snout/recipes/trust";
