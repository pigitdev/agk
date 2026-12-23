use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use snout_core::{Content, ContentPart, MediaPart, ModelRef};
use snout_primitives::{base64_decode, base64_encode};
use url::Url;

use crate::tools::fs::common::{
    checked_descendant_target_path, checked_existing_entry_path, open_workspace_file,
};

// Attachments have no count or size cap of their own: the provider refuses
// an image it cannot take, and a prompt too large for the model's context
// window ends the turn as full rather than being cut here.
const ATTACHMENT: &str = "prompt attachment";

#[derive(Debug)]
pub(crate) struct UnsupportedImageModel;

impl std::fmt::Display for UnsupportedImageModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the selected model does not support image attachments")
    }
}

impl std::error::Error for UnsupportedImageModel {}

pub(crate) fn model_accepts_images(
    registry: &snout::server::ModelRegistry,
    model: &str,
) -> Option<bool> {
    registry
        .lookup(&ModelRef::new(model))
        .and_then(|model| model.vision)
}

pub(crate) fn has_images(content: &Content) -> bool {
    content
        .parts
        .iter()
        .any(|part| matches!(part, ContentPart::Media(_)))
}

#[derive(Default)]
pub(crate) struct PromptContent {
    parts: Vec<ContentPart>,
}

impl PromptContent {
    pub fn text(&mut self, text: String) {
        if let Some(ContentPart::Text { text: previous }) = self.parts.last_mut() {
            previous.push('\n');
            previous.push_str(&text);
        } else {
            self.parts.push(ContentPart::text(text));
        }
    }

    pub fn file(&mut self, root: &Path, path: &Path) -> Result<()> {
        let relative = relative_path(root, path)?;
        let bytes = read_attachment(root, relative)?;
        let text = String::from_utf8(bytes).context("attachment must be UTF-8 text")?;
        self.add_attachment(relative, text)
    }

    pub fn image(&mut self, mime: &str, data: &str) -> Result<()> {
        self.add_image(mime, decode_image(mime, data)?)
    }

    /// Names the image just added, as the client called it, so a replayed
    /// session shows the name rather than a bare "attachment".
    pub fn name_last_image(&mut self, name: &str) {
        if let Some(ContentPart::Media(media)) = self.parts.last_mut() {
            media.name = Some(name.to_owned());
        }
    }

    pub fn image_file(&mut self, root: &Path, path: &Path) -> Result<()> {
        let relative = relative_path(root, path)?;
        let bytes = read_attachment(root, relative)?;
        let mime = image_mime(&bytes).context("unsupported image format")?;
        self.add_image(mime, bytes)?;
        if let Some(ContentPart::Media(media)) = self.parts.last_mut() {
            media.name = Path::new(relative)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
        }
        Ok(())
    }

    fn add_image(&mut self, mime: &str, bytes: Vec<u8>) -> Result<()> {
        self.parts.push(ContentPart::Media(MediaPart {
            media_type: mime.to_owned(),
            url: None,
            data_base64: Some(base64_encode(&bytes)),
            name: None,
        }));
        Ok(())
    }

    pub fn file_uri(&mut self, root: &Path, uri: &str, mime: Option<&str>) -> Result<()> {
        let path = workspace_file_uri(&Url::parse(uri).context("invalid attachment URI")?)?;
        if mime.is_some_and(|mime| mime.starts_with("image/")) {
            self.image_file(root, &path)
        } else {
            check_text_mime(mime)?;
            self.file(root, &path)
        }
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
            validate_inline_file_uri(root, uri)?
        } else {
            format!("embedded {} resource", uri.scheme())
        };
        self.add_attachment(&label, text)
    }

    pub fn embedded_blob(
        &mut self,
        uri: &Url,
        mime: Option<&str>,
        blob: &str,
        root: Option<&Path>,
    ) -> Result<()> {
        let bytes = base64_decode(blob).context("invalid embedded text base64")?;
        self.embedded(
            uri,
            mime,
            String::from_utf8(bytes).context("embedded resource must be UTF-8 text")?,
            root,
        )
    }

    pub fn finish(self) -> Content {
        Content::from_parts(self.parts)
    }

    fn add_attachment(&mut self, label: &str, text: String) -> Result<()> {
        ensure!(
            !text.contains('\0'),
            "attachment must be UTF-8 text without NUL bytes"
        );
        self.text(format!(
            "[Attached context {label:?}]\n{text}\n[/Attached context]"
        ));
        Ok(())
    }
}

fn read_attachment(root: &Path, relative: &str) -> Result<Vec<u8>> {
    let absolute = checked_existing_entry_path(root, relative, ATTACHMENT, false)?;
    ensure!(absolute.is_file(), "attachment must be a regular file");
    let file = open_workspace_file(root, &absolute).context("open workspace attachment")?;
    ensure!(
        file.metadata()?.is_file(),
        "attachment must be a regular file"
    );
    let mut bytes = Vec::new();
    let mut file = file;
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [
            0x89,
            b'P',
            b'N',
            b'G',
            13,
            10,
            26,
            10,
            _,
            _,
            _,
            _,
            b'I',
            b'H',
            b'D',
            b'R',
            ..,
        ] => Some("image/png"),
        [0xff, 0xd8, 0xff, .., 0xff, 0xd9] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', _, _, _, _, ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            b'V',
            b'P',
            b'8',
            _,
            ..,
        ] => Some("image/webp"),
        _ => None,
    }
}

pub(crate) fn decode_image(mime: &str, data: &str) -> Result<Vec<u8>> {
    let bytes = base64_decode(data).context("invalid image base64")?;
    ensure!(
        image_mime(&bytes) == Some(mime),
        "image attachment has an unsupported format or incorrect MIME type"
    );
    Ok(bytes)
}

pub(crate) fn validate_inline_file_uri(root: &Path, uri: &Url) -> Result<String> {
    let path = workspace_file_uri(uri)?;
    let relative = relative_path(root, &path)?;
    // Inline context can be an unsaved buffer. Check its path scope without
    // requiring the embedded bytes to exist on disk.
    let candidate = checked_descendant_target_path(root, relative, ATTACHMENT)?;
    if candidate.symlink_metadata().is_ok() {
        checked_existing_entry_path(root, relative, ATTACHMENT, false)?;
    }
    Ok(relative.to_owned())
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
