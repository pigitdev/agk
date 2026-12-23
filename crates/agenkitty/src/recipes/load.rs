use std::path::Path;

use agenkitty_core::recipes::{Chosen, RECIPES_FILE, Recipes, parse};
use anyhow::{Context as _, Result, bail};

pub(crate) struct Loaded {
    pub text: String,
    pub recipes: Recipes,
}

/// The repository's recipes, or `None` when it has none.
pub(crate) fn load(workspace: &Path) -> Result<Option<Loaded>> {
    let path = workspace.join(RECIPES_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("Could not read {RECIPES_FILE}")),
    };
    let recipes = parse(&text)?;
    Ok(Some(Loaded { text, recipes }))
}

/// What `scope` picks: `changed` files' scopes, `all` for the default
/// commands, or scopes, files and folders by name, with commas between. Also
/// how to say what was asked.
pub(crate) async fn choose(
    workspace: &Path,
    recipes: &Recipes,
    scope: Option<&str>,
) -> Result<(String, Chosen)> {
    let scope = scope.map(str::trim).filter(|scope| !scope.is_empty());
    let (asked, chosen) = match scope {
        None | Some("changed") => {
            let files = agenkitty_run::git::uncommitted(workspace).await.context(
                "Could not find the changed files. Name a scope or a path, or use `all`",
            )?;
            if files.is_empty() {
                bail!(
                    "No file has uncommitted changes. Name a scope or a path, or use `all`{}",
                    names(recipes)
                );
            }
            (
                "changed files".to_owned(),
                recipes.covering(files.iter().map(String::as_str)),
            )
        }
        Some("all") => ("all".to_owned(), recipes.all()),
        Some(scope) => {
            let mut chosen = Chosen::default();
            // A name that has a comma in it is still that scope's.
            let parts: Vec<&str> = match recipes.scope(scope) {
                Some(_) => vec![scope],
                None => scope.split(',').map(str::trim).collect(),
            };
            for part in parts {
                for scope in one(workspace, recipes, part)?.scopes {
                    if !chosen.scopes.contains(&scope) {
                        chosen.scopes.push(scope);
                    }
                }
            }
            (scope.to_owned(), chosen)
        }
    };
    if chosen.scopes.is_empty() {
        bail!(
            "{RECIPES_FILE} has no commands for {asked}: no scope covers it and `[test] default` is empty"
        );
    }
    Ok((asked, chosen))
}

/// A scope by its name, or the scopes of a file or folder.
fn one(workspace: &Path, recipes: &Recipes, part: &str) -> Result<Chosen> {
    if part == "all" {
        return Ok(recipes.all());
    }
    if let Some(chosen) = recipes.scope(part) {
        return Ok(chosen);
    }
    let path = Path::new(part);
    let path = path.strip_prefix(workspace).unwrap_or(path);
    if part.is_empty() || path.is_absolute() || !workspace.join(path).exists() {
        bail!("No scope or path is called `{part}`{}", names(recipes));
    }
    Ok(recipes.covering_path(&path.to_string_lossy()))
}

fn names(recipes: &Recipes) -> String {
    let names: Vec<_> = recipes
        .test
        .scopes
        .iter()
        .map(|scope| format!("`{}`", scope.name))
        .collect();
    if names.is_empty() {
        String::new()
    } else {
        format!(". Scopes: {}", names.join(", "))
    }
}

#[cfg(test)]
#[path = "load_tests.rs"]
mod tests;
