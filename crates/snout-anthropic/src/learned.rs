//! What each model was found to refuse, kept across requests and, with a
//! file, across processes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::wire::Refused;

#[derive(Clone, Default)]
pub(crate) struct Learned {
    file: Option<PathBuf>,
    models: Arc<Mutex<BTreeMap<String, Refused>>>,
}

impl Learned {
    /// Start from what `file` holds; later lessons are written back to it.
    pub(crate) fn from_file(file: PathBuf) -> Self {
        let models = read(&file).unwrap_or_default();
        Self {
            file: Some(file),
            models: Arc::new(Mutex::new(models)),
        }
    }

    pub(crate) fn get(&self, model: &str) -> Refused {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(model)
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn remember(&self, model: &str, refused: Refused) {
        let snapshot = {
            let mut models = self.models.lock().unwrap_or_else(PoisonError::into_inner);
            models.insert(model.to_owned(), refused);
            models.clone()
        };
        if let Some(file) = &self.file {
            // Processes take turns, so none writes over a lesson another
            // saved between its read and its write. A file system that cannot
            // lock still gets the merge.
            let _turn = lock_beside(file);
            // Another process may have learned about other models meanwhile.
            let mut merged = read(file).unwrap_or_default();
            merged.extend(snapshot);
            // A lesson that cannot be saved still holds for this process.
            let _ = write(file, &merged);
        }
    }
}

fn read(file: &Path) -> Option<BTreeMap<String, Refused>> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

/// Hold the lock file beside `file` until the returned handle is dropped.
fn lock_beside(file: &Path) -> Option<std::fs::File> {
    let mut path = file.as_os_str().to_owned();
    path.push(".lock");
    let path = PathBuf::from(path);
    std::fs::create_dir_all(path.parent()?).ok()?;
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .ok()?;
    handle.lock().ok()?;
    Some(handle)
}

fn write(file: &Path, models: &BTreeMap<String, Refused>) -> std::io::Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec_pretty(models).map_err(std::io::Error::other)?;
    let directory = file.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(directory)?;
    let mut temporary = file.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(temporary);
    let result = (|| {
        let mut handle = std::fs::File::create(&temporary)?;
        handle.write_all(&bytes)?;
        handle.sync_all()?;
        std::fs::rename(&temporary, file)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lessons_survive_a_new_provider_and_merge_with_other_processes() {
        let directory = std::env::temp_dir().join(format!(
            "snout-anthropic-learned-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        let file = directory.join("learned.json");
        let first = Learned::from_file(file.clone());
        let refused = Refused {
            adaptive: true,
            ..Refused::default()
        };
        first.remember("anthropic/claude-a", refused);
        let other = Learned::from_file(file.clone());
        other.remember(
            "anthropic/claude-b",
            Refused {
                display: true,
                ..Refused::default()
            },
        );
        let later = Learned::from_file(file);
        assert_eq!(later.get("anthropic/claude-a"), refused);
        assert!(later.get("anthropic/claude-b").display);
        assert_eq!(later.get("anthropic/unknown"), Refused::default());
        let _ = std::fs::remove_dir_all(&directory);
    }
}
