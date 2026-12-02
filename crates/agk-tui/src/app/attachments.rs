use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub(crate) const NAME_META: &str = "io.github.pigitdev.agk/attachmentName";
pub(crate) const VISION_META: &str = "io.github.pigitdev.agk/imageInput";
pub(super) const MAX_IMAGES: usize = 4;

#[derive(Clone)]
pub(crate) struct Image {
    pub name: String,
    uri: url::Url,
    mime: &'static str,
}

impl Image {
    pub(super) fn new(workspace: &Path, input: &str) -> Result<Self> {
        let path = PathBuf::from(input.trim());
        let path = if path.is_absolute() {
            path
        } else {
            workspace.join(path)
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("Enter a workspace image path")?;
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mime = match extension.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => anyhow::bail!("Choose a PNG, JPEG, GIF, or WebP image"),
        };
        ensure!(
            path.starts_with(workspace),
            "Choose an image inside this workspace"
        );
        let uri = url::Url::from_file_path(&path)
            .map_err(|()| anyhow::anyhow!("Invalid workspace image path"))?;
        Ok(Self {
            name: name.to_owned(),
            uri,
            mime,
        })
    }

    pub(crate) fn block(&self) -> Value {
        json!({"type":"resource_link", "uri":self.uri.as_str(), "name":self.name,"mimeType":self.mime})
    }

    pub(super) fn matches(&self, other: &Self) -> bool {
        self.uri == other.uri
    }
}
