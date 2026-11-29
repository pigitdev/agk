use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use url::Url;

use crate::tools::fs::common::{
    checked_descendant_target_path, checked_existing_entry_path, open_workspace_file,
};

const MAX_FILE_BYTES: usize = 64 * 1024;
const MAX_CONTEXT_BYTES: usize = 256 * 1024;
const MAX_ATTACHMENTS: usize = 16;
const ATTACHMENT: &str = "prompt attachment";

#[derive(Default)]
pub(crate) struct PromptText {
    chunks: Vec<String>,
    attachment_bytes: usize,
    attachments: usize,
}

impl PromptText {
    pub fn text(&mut self, text: String) {
        self.chunks.push(text);
    }

    pub fn file(&mut self, root: &Path, path: &Path) -> Result<()> {
        self.check_budget(0)?;
        let relative = relative_path(root, path)?;
        let path = checked_existing_entry_path(root, relative, ATTACHMENT, false)?;
        ensure!(path.is_file(), "attachment must be a regular file");
        let file = open_workspace_file(root, &path).context("open workspace attachment")?;
        ensure!(
            file.metadata()?.is_file(),
            "attachment must be a regular file"
        );
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        self.check_budget(bytes.len())?;
        let text = String::from_utf8(bytes).context("attachment must be UTF-8 text")?;
        self.add_attachment(relative, text)
    }

    pub fn file_uri(&mut self, root: &Path, uri: &str, mime: Option<&str>) -> Result<()> {
        check_text_mime(mime)?;
        let path = workspace_file_uri(&Url::parse(uri).context("invalid attachment URI")?)?;
        self.file(root, &path)
    }

    pub fn embedded(
        &mut self,
        uri: &Url,
        mime: Option<&str>,
        text: String,
        root: Option<&Path>,
    ) -> Result<()> {
        check_text_mime(mime)?;
        let label = if uri.scheme() == "file" {
            let root = root.context("workspace read access is required for a file URI")?;
            let path = workspace_file_uri(uri)?;
            let relative = relative_path(root, &path)?;
            // Inline context can be an unsaved buffer. Check its path scope
            // without requiring the embedded bytes to exist on disk.
            let candidate = checked_descendant_target_path(root, relative, ATTACHMENT)?;
            if candidate.symlink_metadata().is_ok() {
                checked_existing_entry_path(root, relative, ATTACHMENT, false)?;
            }
            relative.to_owned()
        } else {
            format!("embedded {} resource", uri.scheme())
        };
        self.add_attachment(&label, text)
    }

    pub fn finish(self) -> String {
        self.chunks.join("\n")
    }

    fn check_budget(&self, bytes: usize) -> Result<()> {
        ensure!(
            self.attachments < MAX_ATTACHMENTS,
            "too many prompt attachments"
        );
        ensure!(
            bytes <= MAX_FILE_BYTES
                && self.attachment_bytes.saturating_add(bytes) <= MAX_CONTEXT_BYTES,
            "prompt attachment exceeds the byte limit"
        );
        Ok(())
    }

    fn add_attachment(&mut self, label: &str, text: String) -> Result<()> {
        self.check_budget(text.len())?;
        ensure!(
            !text.contains('\0'),
            "attachment must be UTF-8 text without NUL bytes"
        );
        self.attachments += 1;
        self.attachment_bytes += text.len();
        self.chunks.push(format!(
            "[Attached context {label:?}]\n{text}\n[/Attached context]"
        ));
        Ok(())
    }
}

fn workspace_file_uri(uri: &Url) -> Result<PathBuf> {
    ensure!(
        uri.scheme() == "file" && uri.query().is_none() && uri.fragment().is_none(),
        "expected a local file URI"
    );
    uri.to_file_path()
        .map_err(|_| anyhow::anyhow!("expected a local file URI"))
}

fn relative_path<'a>(root: &Path, path: &'a Path) -> Result<&'a str> {
    let relative = if path.is_absolute() {
        path.strip_prefix(root)
            .context("attachment path is outside the workspace")?
    } else {
        path
    };
    relative.to_str().context("attachment path must be UTF-8")
}

fn check_text_mime(mime: Option<&str>) -> Result<()> {
    if let Some(mime) = mime {
        let media_type = mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        ensure!(
            media_type.starts_with("text/")
                || matches!(
                    media_type.as_str(),
                    "application/json"
                        | "application/xml"
                        | "application/toml"
                        | "application/yaml"
                        | "application/x-yaml"
                ),
            "attachment media type is unsupported"
        );
    }
    Ok(())
}
