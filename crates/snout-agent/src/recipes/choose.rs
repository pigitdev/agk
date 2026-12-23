use super::file::{Recipes, TestScope, within};

/// The commands one call of `test` runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chosen {
    pub scopes: Vec<ChosenScope>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenScope {
    /// The scope's name, or `default` for the commands no scope has.
    pub name: String,
    /// The folder its commands run in, from the root.
    pub dir: Option<String>,
    pub run: Vec<String>,
}

impl Chosen {
    pub fn commands(&self) -> impl Iterator<Item = &str> {
        self.scopes
            .iter()
            .flat_map(|scope| scope.run.iter().map(String::as_str))
    }

    /// `tui, core`
    pub fn names(&self) -> String {
        let names: Vec<_> = self
            .scopes
            .iter()
            .map(|scope| scope.name.as_str())
            .collect();
        names.join(", ")
    }
}

impl Recipes {
    /// Every default command: the whole repository's tests.
    pub fn all(&self) -> Chosen {
        Chosen {
            scopes: self.default_scope().into_iter().collect(),
        }
    }

    pub fn scope(&self, name: &str) -> Option<Chosen> {
        self.test
            .scopes
            .iter()
            .find(|scope| scope.name == name)
            .map(|scope| Chosen {
                scopes: vec![scope.into()],
            })
    }

    /// Every scope that covers one of `files`, in the file's order, and the
    /// default commands when a file is no scope's.
    pub fn covering<'a>(&self, files: impl IntoIterator<Item = &'a str>) -> Chosen {
        let mut hit = vec![false; self.test.scopes.len()];
        let mut left = false;
        for file in files {
            let mut covered = false;
            for (hit, scope) in hit.iter_mut().zip(&self.test.scopes) {
                if scope.covers(file) {
                    *hit = true;
                    covered = true;
                }
            }
            left |= !covered;
        }
        let mut scopes: Vec<ChosenScope> = self
            .test
            .scopes
            .iter()
            .zip(hit)
            .filter(|(_, hit)| *hit)
            .map(|(scope, _)| scope.into())
            .collect();
        if left {
            scopes.extend(self.default_scope());
        }
        Chosen { scopes }
    }

    /// The scopes a file or folder of the repository belongs to. A folder
    /// also picks the scopes whose own folder is inside it.
    pub fn covering_path(&self, path: &str) -> Chosen {
        let path = path.trim_start_matches("./").trim_end_matches('/');
        let mut chosen = Chosen {
            scopes: self
                .test
                .scopes
                .iter()
                .filter(|scope| {
                    scope.covers(path)
                        // A folder's own files stand for it.
                        || scope.covers(&format!("{path}/_"))
                        || scope.dir.as_deref().is_some_and(|dir| within(path, dir))
                        || scope.paths.iter().any(|glob| {
                            let fixed = glob.split(['*', '?', '[', '{']).next().unwrap_or_default();
                            within(path, fixed.trim_end_matches('/'))
                        })
                })
                .map(Into::into)
                .collect(),
        };
        if chosen.scopes.is_empty() {
            chosen = self.all();
        }
        chosen
    }

    fn default_scope(&self) -> Option<ChosenScope> {
        (!self.test.default.is_empty()).then(|| ChosenScope {
            name: "default".to_owned(),
            dir: None,
            run: self.test.default.clone(),
        })
    }
}

impl From<&TestScope> for ChosenScope {
    fn from(scope: &TestScope) -> Self {
        Self {
            name: scope.name.clone(),
            dir: scope.dir.clone(),
            run: scope.run.clone(),
        }
    }
}
