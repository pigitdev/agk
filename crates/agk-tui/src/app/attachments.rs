use super::{
    App,
    picker::{Input as PickerInput, ListRows, Picker},
    text_panel,
    view::{dialog, panel_at_bottom},
};
use crate::surface;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    widgets::{ListItem, Paragraph},
};

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use pulldown_cmark::{Event, Parser, Tag};
use serde_json::{Value, json};

use crate::text::safe_text;

pub(crate) const NAME_META: &str = "io.github.pigitdev.agk/attachmentName";
pub(crate) const VISION_META: &str = "io.github.pigitdev.agk/imageInput";
pub(super) const MAX_IMAGES: usize = 4;
pub(super) const MAX_FILES: usize = 8;
const IMAGE_MARKER: &str = "[image]";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileMention {
    pub name: String,
    uri: url::Url,
}

impl FileMention {
    pub(super) fn new(workspace: &Path, input: &str) -> Result<Self> {
        let workspace = workspace.canonicalize()?;
        let path = workspace.join(input);
        let relative = path
            .strip_prefix(&workspace)
            .context("Choose a file inside this workspace")?;
        ensure!(
            !relative
                .components()
                .any(|segment| segment == std::path::Component::ParentDir),
            "Choose a path relative to this workspace"
        );
        let canonical = path
            .canonicalize()
            .context("File does not exist in this workspace")?;
        ensure!(
            canonical.starts_with(&workspace) && canonical.is_file(),
            "Choose a file inside this workspace"
        );
        let uri = url::Url::from_file_path(path.as_path())
            .map_err(|()| anyhow::anyhow!("Invalid workspace file path"))?;
        Ok(Self {
            name: relative.display().to_string(),
            uri,
        })
    }

    pub(crate) fn block(&self) -> Value {
        json!({"type":"resource_link","uri":self.uri.as_str(),"name":self.name})
    }
}

pub(crate) enum PromptPart<'a> {
    Text(&'a str),
    Image(&'a Image),
}

impl PromptPart<'_> {
    pub(crate) fn block(&self) -> Value {
        match self {
            Self::Text(text) => json!({"type":"text","text":text}),
            Self::Image(image) => image.block(),
        }
    }
}

pub(super) fn prompt_parts<'a>(text: &'a str, images: &'a [Image]) -> Result<Vec<PromptPart<'a>>> {
    let mut parts = Vec::with_capacity(images.len() + 1);
    let mut available = images.iter();
    let mut start = 0;
    if text.contains(IMAGE_MARKER) {
        let literal_ranges: Vec<_> = Parser::new(text)
            .into_offset_iter()
            .filter_map(|(event, range)| {
                matches!(
                    event,
                    Event::Code(_)
                        | Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. })
                )
                .then_some(range)
            })
            .collect();
        for (offset, _) in text.match_indices(IMAGE_MARKER) {
            let prefix = &text[..offset];
            if prefix.ends_with('!')
                || prefix
                    .bytes()
                    .rev()
                    .take_while(|&byte| byte == b'\\')
                    .count()
                    % 2
                    == 1
                || literal_ranges.iter().any(|range| range.contains(&offset))
            {
                continue;
            }
            let image = available
                .next()
                .context("[image] needs an attachment · Ctrl+P /attach")?;
            if start < offset {
                parts.push(PromptPart::Text(&text[start..offset]));
            }
            parts.push(PromptPart::Image(image));
            start = offset + IMAGE_MARKER.len();
        }
    }
    if start < text.len() {
        parts.push(PromptPart::Text(&text[start..]));
    }
    parts.extend(available.map(PromptPart::Image));
    Ok(parts)
}

pub(crate) fn image_label(name: &str, preceding: &str) -> String {
    let separator = if preceding.ends_with(char::is_whitespace) || preceding.is_empty() {
        ""
    } else {
        " "
    };
    format!("{separator}[Image: {}]", safe_text(name))
}

pub(super) fn prompt_label(parts: &[PromptPart<'_>]) -> String {
    let mut label = String::new();
    for part in parts {
        match part {
            PromptPart::Text(text) => label.push_str(text),
            PromptPart::Image(image) => label.push_str(&image_label(&image.name, &label)),
        }
    }
    label
}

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

#[derive(Default)]
pub(super) struct AttachmentPanel {
    pub picker: Picker,
    pub input: text_panel::TextPanel,
}

pub(super) enum AttachmentAction {
    Close,
    Add(String),
    Remove(usize),
    None,
}

impl AttachmentPanel {
    pub fn key(&mut self, event: KeyEvent, count: usize) -> AttachmentAction {
        match event.code {
            KeyCode::Delete if count > 0 && event.kind == KeyEventKind::Press => {
                let index = self.picker.selected.min(count - 1);
                self.picker.selected = index.min(count.saturating_sub(2));
                AttachmentAction::Remove(index)
            }
            _ => match self.picker.key(event, count, false) {
                PickerInput::Close => AttachmentAction::Close,
                PickerInput::Changed => AttachmentAction::None,
                _ => match self.input.key(event) {
                    text_panel::Input::Submit(path) => AttachmentAction::Add(path),
                    text_panel::Input::Close => AttachmentAction::Close,
                    _ => AttachmentAction::None,
                },
            },
        }
    }
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> ListRows {
        let path = self.input.draft();
        let area = panel_at_bottom(frame.area(), (app.images.len() + 7) as u16);
        let inner = dialog(
            frame,
            area,
            "Attach workspace image",
            "↑↓ Move · Enter Add · Del Remove · Esc Close",
        );
        let [editor, list_area, info] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(inner);
        let label = if path.is_empty() {
            "  Enter a workspace image path".to_owned()
        } else {
            format!("  › {path}")
        };
        frame.render_widget(
            Paragraph::new(surface::fit(&label, editor.width as usize)).style(surface::raised()),
            editor,
        );
        let items = app
            .images
            .iter()
            .map(|image| ListItem::new(safe_text(&image.name)))
            .collect();
        let rows = self.picker.render(frame, list_area, items);
        let text = if !app.status.is_empty() {
            &app.status
        } else if !app
            .client
            .as_ref()
            .is_some_and(crate::acp::Client::accepts_images)
        {
            "The active model cannot receive images · /model Choose"
        } else {
            "PNG, JPEG, GIF, WebP · Files are checked when you send"
        };
        frame.render_widget(
            Paragraph::new(surface::fit(text, info.width as usize)).style(surface::quiet()),
            info,
        );
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_markers_in_order_and_leaves_unreferenced_attachments_at_the_end() {
        let workspace = std::env::current_dir().unwrap();
        let images = [
            Image::new(&workspace, "one.png").unwrap(),
            Image::new(&workspace, "two.png").unwrap(),
        ];
        let parts = prompt_parts("Before [image] after", &images).unwrap();
        assert!(
            matches!(&parts[..], [PromptPart::Text("Before "), PromptPart::Image(first), PromptPart::Text(" after"), PromptPart::Image(last)]
            if first.name == "one.png" && last.name == "two.png")
        );
        assert_eq!(
            prompt_label(&parts),
            "Before [Image: one.png] after [Image: two.png]"
        );
        assert!(prompt_parts("[image] extra [image]", &images[..1]).is_err());
    }

    #[test]
    fn preserves_markers_in_code_escaped_text_and_markdown_links() {
        let text =
            "Use \\[image], `[image]`, and [image](https://example.test).\n\n```\n[image]\n```";
        assert!(
            matches!(&prompt_parts(text, &[]).unwrap()[..], [PromptPart::Text(value)] if *value == text)
        );
    }
}
