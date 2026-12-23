use std::path::{Path, PathBuf};

use anyhow::Result;

use super::gate::recipes_hash;
use crate::trust_file::{TrustFile, workspace_key};

/// The recipes this user lets Snout run, by repository: ones they allowed an
/// agent to write, saved in their own editor, or allowed when asked. A file
/// that changed some other way asks again.
#[derive(Clone, Debug)]
pub struct RecipeTrust {
    file: TrustFile,
}

impl RecipeTrust {
    pub fn new(path: PathBuf) -> Self {
        Self {
            file: TrustFile::new(path),
        }
    }

    pub fn is_trusted(&self, workspace: &Path, text: &str) -> Result<bool> {
        Ok(self.file.read()?.get(&workspace_key(workspace)) == Some(&recipes_hash(text)))
    }

    pub fn trust(&self, workspace: &Path, text: &str) -> Result<()> {
        self.file.change(|trusted| {
            trusted.insert(workspace_key(workspace), recipes_hash(text));
        })
    }
}
