//! `.agenkitty/recipes.toml`: how a repository tests and ships itself
//! (RFC-130). People and agents write the file; Snout only reads it.

mod choose;
mod file;
mod names;
mod result;

pub use choose::{Chosen, ChosenScope};
pub use file::{PullRequest, RecipeError, Recipes, ShipRecipes, TestRecipes, TestScope, parse};
pub use names::{RECIPES_FILE, RECIPES_TRUST_REQUEST, TEST_REPORT_META, TEST_TOOL};
pub use result::{TestOutcome, TestReport, TestRun};
