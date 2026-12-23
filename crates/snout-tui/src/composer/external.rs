use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};

use super::DRAFT_LIMIT;

fn resolve_editor() -> Result<(String, Vec<String>)> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.trim().is_empty())
        .unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "vi" }.to_owned());
    let argv = shlex::split(&editor).context("Invalid $VISUAL or $EDITOR command")?;
    let (program, arguments) = argv
        .split_first()
        .context("Choose an editor with $VISUAL or $EDITOR")?;
    Ok((program.clone(), arguments.to_vec()))
}

pub(crate) fn edit_file(path: &Path, workspace: &Path) -> Result<()> {
    let (program, arguments) = resolve_editor()?;
    let status = Command::new(&program)
        .args(&arguments)
        .arg(path)
        .current_dir(workspace)
        .status()
        .context("Could not launch the editor")?;
    ensure!(status.success(), "The editor exited with {status}");
    Ok(())
}

pub(crate) fn edit(draft: &str, workspace: &Path) -> Result<String> {
    let (program, arguments) = resolve_editor()?;
    let mut draft_file = tempfile::Builder::new()
        .prefix("snout-draft-")
        .suffix(".md")
        .tempfile()?;
    draft_file.write_all(draft.as_bytes())?;
    let path = draft_file.into_temp_path();
    let status = Command::new(&program)
        .args(&arguments)
        .arg(&path)
        .current_dir(workspace)
        .status()
        .context("Could not launch the editor")?;
    ensure!(status.success(), "The editor exited with {status}");
    let mut edited = String::new();
    std::fs::File::open(&path)?
        .take((DRAFT_LIMIT + 1) as u64)
        .read_to_string(&mut edited)
        .context("Could not read the edited draft as UTF-8")?;
    ensure!(
        edited.len() <= DRAFT_LIMIT,
        "The edited draft exceeds 64 KiB"
    );
    Ok(edited
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        .collect())
}
