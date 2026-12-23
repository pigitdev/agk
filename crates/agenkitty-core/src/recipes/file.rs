use std::collections::BTreeSet;
use std::fmt;

use globset::{GlobBuilder, GlobMatcher};
use serde::Deserialize;

/// A repository's recipes, as `.agenkitty/recipes.toml` has them.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipes {
    #[serde(default)]
    pub test: TestRecipes,
    pub ship: Option<ShipRecipes>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestRecipes {
    /// Runs when no scope covers what changed, and for `all`.
    #[serde(default)]
    pub default: Vec<String>,
    #[serde(default, rename = "scope")]
    pub scopes: Vec<TestScope>,
}

/// One part of the repository and the commands that test it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestScope {
    pub name: String,
    /// The files it covers, as globs from the repository's root. Without
    /// any it covers everything in `dir`.
    #[serde(default)]
    pub paths: Vec<String>,
    /// The folder its commands run in, such as a submodule's.
    pub dir: Option<String>,
    pub run: Vec<String>,
    #[serde(skip)]
    globs: Vec<GlobMatcher>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShipRecipes {
    /// Runs before the commit; nothing leaves the machine if one fails.
    #[serde(default)]
    pub before: Vec<String>,
    /// Only ever `ask`: a push always asks.
    push: Option<String>,
    #[serde(default)]
    pub pr: PullRequest,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequest {
    #[default]
    Draft,
    Ready,
    /// Push the branch and open nothing.
    None,
}

impl PullRequest {
    /// As the file writes it.
    pub fn word(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Ready => "ready",
            Self::None => "none",
        }
    }
}

/// What is wrong with the file, and where when that is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipeError {
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for RecipeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "recipes.toml line {line}: {}", self.message),
            None => write!(f, "recipes.toml: {}", self.message),
        }
    }
}

impl std::error::Error for RecipeError {}

/// Read `text` as recipes.
///
/// # Errors
///
/// It isn't TOML, has a key Snout doesn't know, or a scope can't work.
pub fn parse(text: &str) -> Result<Recipes, RecipeError> {
    let mut recipes: Recipes = toml::from_str(text).map_err(|error| RecipeError {
        line: error
            .span()
            .and_then(|span| text.get(..span.start))
            .map(|before| before.matches('\n').count() + 1),
        message: error.message().trim().replace('\n', " "),
    })?;
    let mut names = BTreeSet::new();
    for (index, scope) in recipes.test.scopes.iter_mut().enumerate() {
        let line = scope_line(text, index);
        scope
            .check(&mut names)
            .map_err(|message| RecipeError { line, message })?;
    }
    let ship_commands = recipes.ship.iter().flat_map(|ship| &ship.before);
    if recipes
        .test
        .default
        .iter()
        .chain(ship_commands)
        .any(|command| command.trim().is_empty())
    {
        return Err(RecipeError {
            line: None,
            message: "a command is empty".to_owned(),
        });
    }
    if let Some(push) = recipes.ship.as_ref().and_then(|ship| ship.push.as_deref())
        && push != "ask"
    {
        return Err(RecipeError {
            line: line_of(text, "push"),
            message: format!("push = \"{push}\" can't be: a push always asks"),
        });
    }
    Ok(recipes)
}

impl TestScope {
    /// Whether `path`, from the repository's root, is this scope's.
    pub fn covers(&self, path: &str) -> bool {
        // Git names a changed submodule by its folder alone.
        if self.dir.as_deref().map(|dir| dir.trim_end_matches('/')) == Some(path) {
            return true;
        }
        if self.globs.is_empty() {
            return self
                .dir
                .as_deref()
                .is_some_and(|dir| within(dir.trim_end_matches('/'), path));
        }
        self.globs.iter().any(|glob| glob.is_match(path))
    }

    fn check(&mut self, names: &mut BTreeSet<String>) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("a scope needs a name".to_owned());
        }
        if ["changed", "all", "failed"].contains(&name) {
            return Err(format!(
                "a scope can't be named \"{name}\": Snout uses that word"
            ));
        }
        if !names.insert(name.to_owned()) {
            return Err(format!("two scopes are named \"{name}\""));
        }
        if self.run.is_empty() || self.run.iter().any(|command| command.trim().is_empty()) {
            return Err(format!("scope \"{name}\" needs a command to run"));
        }
        if self.paths.is_empty() && self.dir.is_none() {
            return Err(format!("scope \"{name}\" needs paths or a dir"));
        }
        if let Some(dir) = &self.dir
            && !stays_inside(dir)
        {
            return Err(format!(
                "scope \"{name}\": dir has to be a folder in the repository"
            ));
        }
        self.globs = self
            .paths
            .iter()
            .map(|path| {
                GlobBuilder::new(path)
                    .literal_separator(true)
                    .build()
                    .map(|glob| glob.compile_matcher())
                    .map_err(|error| format!("scope \"{name}\": {error}"))
            })
            .collect::<Result<_, _>>()?;
        Ok(())
    }
}

/// Whether `path` is `dir` or in it.
pub(super) fn within(dir: &str, path: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn stays_inside(dir: &str) -> bool {
    !dir.trim().is_empty()
        && !dir.starts_with('/')
        && !dir.contains('\\')
        && dir.split('/').all(|part| part != "..")
}

/// The line the `index`th `[[test.scope]]` starts on.
fn scope_line(text: &str, index: usize) -> Option<usize> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| line.trim_start().starts_with("[[test.scope]]"))
        .nth(index)
        .map(|(at, _)| at + 1)
}

fn line_of(text: &str, key: &str) -> Option<usize> {
    text.lines()
        .position(|line| {
            line.trim_start()
                .strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        })
        .map(|at| at + 1)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
