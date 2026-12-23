use std::path::{Component, Path, PathBuf};

use agenkitty_core::recipes::RECIPES_FILE;
use agk_core::ToolCall;

use crate::tools::{
    FS_APPEND_TOOL_ID, FS_COPY_TOOL_ID, FS_MOVE_TOOL_ID, FS_REMOVE_TOOL_ID, FS_WRITE_TOOL_ID,
    PATCH_APPLY_TOOL_ID,
};

/// Whether `path`, as a tool was given it, names the recipes. Letter case
/// is ignored, as some file systems do.
pub(crate) fn is_recipes_path(root: &Path, path: &str) -> bool {
    let path = Path::new(path);
    let path = path.strip_prefix(root).unwrap_or(path);
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            part => plain.push(part),
        }
    }
    plain
        .to_str()
        .is_some_and(|path| path.eq_ignore_ascii_case(RECIPES_FILE))
}

/// For a call that changes the recipes: what they say after it, or `None`
/// inside when that can't be told beforehand.
pub(crate) fn recipes_after(root: &Path, call: &ToolCall) -> Option<Option<String>> {
    let named = |key: &str| {
        call.args[key]
            .as_str()
            .is_some_and(|path| is_recipes_path(root, path))
    };
    match call.tool_id.as_str() {
        FS_WRITE_TOOL_ID => named("path").then(|| call.args["content"].as_str().map(str::to_owned)),
        FS_APPEND_TOOL_ID => named("path").then(|| {
            let before = match std::fs::read_to_string(root.join(RECIPES_FILE)) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(_) => return None,
            };
            Some(before + call.args["content"].as_str()?)
        }),
        FS_COPY_TOOL_ID => named("destination").then_some(None),
        FS_MOVE_TOOL_ID => (named("source") || named("destination")).then_some(None),
        FS_REMOVE_TOOL_ID => named("path").then_some(None),
        PATCH_APPLY_TOOL_ID => {
            let patch = call.args["patch"].as_str()?;
            crate::tools::patch::new_text_of(root, patch, |path| is_recipes_path(root, path))
        }
        _ => None,
    }
}
