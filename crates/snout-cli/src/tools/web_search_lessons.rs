//! Which models at one endpoint were seen searching the web, learned from
//! `web.search` replies and kept, with a file, across processes.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Clone, Default)]
pub(crate) struct SearchLessons {
    file: Option<PathBuf>,
    models: Arc<Mutex<BTreeMap<String, bool>>>,
}

impl SearchLessons {
    /// Start from what `file` holds; later lessons are written back to it.
    pub(crate) fn from_file(file: PathBuf) -> Self {
        let models = read(&file).unwrap_or_default();
        Self {
            file: Some(file),
            models: Arc::new(Mutex::new(models)),
        }
    }

    /// Whether `model` searched when it was last asked to: `None` when it has
    /// not been asked.
    pub(crate) fn get(&self, model: &str) -> Option<bool> {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(model)
            .copied()
    }

    /// Record a reply. A model seen searching once stays a model that searches:
    /// a model may answer some questions without searching.
    pub(crate) fn remember(&self, model: &str, searched: bool) {
        let lesson = |models: &mut BTreeMap<String, bool>| {
            let known = models.entry(model.to_owned()).or_insert(searched);
            *known |= searched;
        };
        lesson(&mut self.models.lock().unwrap_or_else(PoisonError::into_inner));
        let Some(file) = &self.file else {
            return;
        };
        // Processes take turns, so none writes over a lesson another saved
        // between its read and its write.
        let _turn = lock_beside(file);
        let mut saved = read(file).unwrap_or_default();
        lesson(&mut saved);
        // A lesson that cannot be saved still holds for this process.
        let _ = write(file, &saved);
    }
}

fn read(file: &Path) -> Option<BTreeMap<String, bool>> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

/// Hold the lock file beside `file` until the returned handle is dropped.
fn lock_beside(file: &Path) -> Option<std::fs::File> {
    let mut path = file.as_os_str().to_owned();
    path.push(".lock");
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(PathBuf::from(path))
        .ok()?;
    handle.lock().ok()?;
    Some(handle)
}

fn write(file: &Path, models: &BTreeMap<String, bool>) -> std::io::Result<()> {
    let directory = file.parent().unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(&serde_json::to_vec_pretty(models).map_err(std::io::Error::other)?)?;
    temporary.persist(file).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_seen_searching_stays_one_and_lessons_reach_other_processes() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("web-search.json");
        let first = SearchLessons::from_file(file.clone());
        first.remember("glm-5.4", false);
        first.remember("qwen4-max", true);
        first.remember("qwen4-max", false);
        assert_eq!(first.get("glm-5.4"), Some(false));
        assert_eq!(first.get("qwen4-max"), Some(true));
        assert_eq!(first.get("qwen3.8-max"), None);

        // Another process learns about another model meanwhile.
        let second = SearchLessons::from_file(file.clone());
        second.remember("glm-5.4", true);
        let third = SearchLessons::from_file(file);
        assert_eq!(third.get("glm-5.4"), Some(true));
        assert_eq!(third.get("qwen4-max"), Some(true));
    }
}
