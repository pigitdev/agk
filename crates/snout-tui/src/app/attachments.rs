use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use pulldown_cmark::{Event, Parser, Tag};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{ListItem, Paragraph},
};
use serde_json::{Value, json};
use url::Url;

use super::text_panel;
use super::{
    App,
    picker::{Input as PickerInput, ListRows, Picker},
    view::{dialog, panel_at_bottom},
};
use crate::surface;
use crate::text::{safe_text, width::display_width};

pub(crate) const NAME_META: &str = "io.github.pigitdev.snout/attachmentName";
pub(crate) const VISION_META: &str = "io.github.pigitdev.snout/imageInput";

/// How a draft refers to an image in the tray: `[image N]`, where N is the
/// attachment's number in the tray.
pub(crate) const IMAGE_MARK: &str = "[image";

/// What an attached workspace file contributes to the prompt.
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
    pub(crate) fn block(&self) -> Result<Value> {
        match self {
            Self::Text(text) => Ok(json!({"type":"text","text":text})),
            Self::Image(image) => image.block(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Image {
    pub name: String,
    uri: url::Url,
    mime: &'static str,
    /// The image is outside the workspace, where the agent does not read
    /// files, so its bytes go with the prompt.
    inline: bool,
}

impl Image {
    /// An image anywhere on this machine: a screenshot dropped from
    /// Downloads attaches as well as one in the workspace. A relative path is
    /// read from the workspace.
    pub(super) fn new(workspace: &Path, input: &str) -> Result<Self> {
        let path = PathBuf::from(input.trim());
        let path = if path.is_absolute() {
            path
        } else {
            workspace.join(path)
        };
        let mime = image_mime(&path).context("Choose a PNG, JPEG, GIF, or WebP image")?;
        let path = path
            .canonicalize()
            .with_context(|| format!("No image at {}", safe_text(input.trim())))?;
        ensure!(path.is_file(), "Choose an image file, not a folder");
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("Choose an image whose name is text")?;
        let workspace = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf());
        let uri =
            url::Url::from_file_path(&path).map_err(|()| anyhow::anyhow!("Invalid image path"))?;
        Ok(Self {
            name: name.to_owned(),
            uri,
            mime,
            inline: !path.starts_with(&workspace),
        })
    }

    /// A workspace image goes as a link the agent reads; any other image
    /// goes as its bytes, read when the prompt is sent.
    pub(crate) fn block(&self) -> Result<Value> {
        if !self.inline {
            return Ok(
                json!({"type":"resource_link", "uri":self.uri.as_str(), "name":self.name, "mimeType":self.mime}),
            );
        }
        let path = self
            .uri
            .to_file_path()
            .map_err(|()| anyhow::anyhow!("Invalid image path"))?;
        let bytes = std::fs::read(&path)
            .with_context(|| format!("Could not read {}", safe_text(&self.name)))?;
        Ok(json!({
            "type": "image",
            "mimeType": self.mime,
            "data": snout_primitives::base64_encode(&bytes),
            "_meta": {(NAME_META): self.name},
        }))
    }

    pub(super) fn matches(&self, other: &Self) -> bool {
        self.uri == other.uri
    }
}

/// One entry of the tray: an image the model reads where its mark sits, or a
/// workspace file whose text follows the draft.
#[derive(Clone)]
pub(crate) enum Attachment {
    Image(Image),
    File(FileMention),
}

impl Attachment {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Image(image) => &image.name,
            Self::File(file) => &file.name,
        }
    }

    /// The path an attachment came from, relative to `workspace` when it is inside it.
    pub(crate) fn path(&self, workspace: &Path) -> String {
        let uri = match self {
            Self::Image(image) => &image.uri,
            Self::File(file) => &file.uri,
        };
        uri.to_file_path()
            .ok()
            .and_then(|path| {
                path.strip_prefix(workspace)
                    .ok()
                    .map(|relative| relative.display().to_string())
            })
            .unwrap_or_else(|| self.name().to_owned())
    }

    pub(crate) fn image(&self) -> Option<&Image> {
        match self {
            Self::Image(image) => Some(image),
            Self::File(_) => None,
        }
    }

    pub(crate) fn uri(&self) -> &Url {
        match self {
            Self::Image(image) => &image.uri,
            Self::File(file) => &file.uri,
        }
    }

    pub(crate) fn block(&self) -> Result<Value> {
        match self {
            Self::Image(image) => image.block(),
            Self::File(file) => Ok(file.block()),
        }
    }
}

/// An image's media type, from its extension.
pub(super) fn image_mime(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// The files a paste names when they were dropped on the terminal. Terminals
/// write each path plain, in quotes, with backslashes before spaces, or as a
/// `file://` address, one per line or separated by spaces. `None` unless
/// every part names a file that exists, so ordinary text stays text. A
/// relative path counts only for an image, so pasting a file's name stays
/// text.
pub(crate) fn dropped_paths(text: &str, workspace: &Path) -> Option<Vec<PathBuf>> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let resolve = |part: &str| -> Option<PathBuf> {
        let path = if part.starts_with("file://") {
            Url::parse(part).ok()?.to_file_path().ok()?
        } else {
            PathBuf::from(part)
        };
        let path = if path.is_absolute() {
            path
        } else if image_mime(&path).is_some() {
            workspace.join(path)
        } else {
            return None;
        };
        path.is_file().then_some(path)
    };
    // The whole paste as one path, so a plain path keeps its spaces.
    if let Some(path) = resolve(unquoted(text)) {
        return Some(vec![path]);
    }
    if text.contains('\n')
        && let Some(paths) = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| resolve(unquoted(line)))
            .collect::<Option<Vec<_>>>()
    {
        return Some(paths);
    }
    shell_words(text)?
        .iter()
        .map(|word| resolve(word))
        .collect::<Option<Vec<_>>>()
        .filter(|paths| !paths.is_empty())
}

/// `text` without one pair of quotes around all of it.
fn unquoted(text: &str) -> &str {
    for quote in ['\'', '"'] {
        if let Some(inner) = text
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    text
}

/// Words as a shell splits them: spaces separate words, and quotes or a
/// backslash keep a space inside one. `None` for an unclosed quote.
fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                started = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        inner => word.push(inner),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            escaped @ ('"' | '\\' | '$' | '`') => word.push(escaped),
                            other => {
                                word.push('\\');
                                word.push(other);
                            }
                        },
                        inner => word.push(inner),
                    }
                }
            }
            '\\' => {
                started = true;
                word.push(chars.next()?);
            }
            space if space.is_whitespace() => {
                if std::mem::take(&mut started) {
                    words.push(std::mem::take(&mut word));
                }
            }
            other => {
                started = true;
                word.push(other);
            }
        }
    }
    if started {
        words.push(word);
    }
    Some(words)
}

/// Why an attachment cannot go with the draft, as the tray chip says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    /// The current model reads text only.
    TextOnlyModel,
    /// The file has gone since it was attached.
    Gone,
}

impl Blocked {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::TextOnlyModel => "model reads text only",
            Self::Gone => "gone",
        }
    }
}

/// The tray of one draft: attachments in the order they were added.
#[derive(Clone, Default)]
pub(crate) struct Tray {
    pub items: Vec<Attachment>,
    /// The last attachment removed with its mark, so ^Z puts both back in place.
    pub(super) removed: Option<Removed>,
}

/// An attachment that left the tray, with where it and its mark sat.
#[derive(Clone)]
pub(crate) struct Removed {
    pub attachment: Attachment,
    /// Where the attachment sat in the tray before it left.
    pub index: usize,
    /// The byte offset of its `[image N]` in the draft before the removal, when it had one.
    pub mark: Option<usize>,
    /// The draft's undo depth after the removal's edit, so ^Z puts the
    /// attachment back exactly when that edit is the next to go.
    pub undo_depth: usize,
}

/// Splits the prompt into text and image parts in the order the model reads them.
/// `[image N]` refers to the Nth image of the tray; a literal `[image N]` in code,
/// escaped or inside a link stays text. Images without a mark follow the text.
pub(super) fn prompt_parts<'a>(text: &'a str, tray: &'a Tray) -> Result<Vec<PromptPart<'a>>> {
    let mut parts = Vec::with_capacity(tray.items.len() + 1);
    let mut placed = Vec::new();
    let mut start = 0;
    if text.contains(IMAGE_MARK) {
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
        for mark in marks(text) {
            let prefix = &text[..mark.start];
            if prefix.ends_with('!')
                || prefix
                    .bytes()
                    .rev()
                    .take_while(|&byte| byte == b'\\')
                    .count()
                    % 2
                    == 1
                || literal_ranges
                    .iter()
                    .any(|range| range.contains(&mark.start))
            {
                continue;
            }
            let index = mark
                .number
                .checked_sub(1)
                .context("[image N] needs an image N in the tray · /attach")?;
            let image = tray
                .items
                .get(index)
                .and_then(Attachment::image)
                .context("[image N] needs an image N in the tray · /attach")?;
            placed.push(index);
            if start < mark.start {
                parts.push(PromptPart::Text(&text[start..mark.start]));
            }
            parts.push(PromptPart::Image(image));
            start = mark.end;
        }
    }
    if start < text.len() {
        parts.push(PromptPart::Text(&text[start..]));
    }
    for (index, attachment) in tray.items.iter().enumerate() {
        if let Some(image) = attachment.image()
            && !placed.contains(&index)
        {
            parts.push(PromptPart::Image(image));
        }
    }
    Ok(parts)
}

/// An `[image N]` mark in a draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    pub start: usize,
    pub end: usize,
    pub number: usize,
}

/// Every `[image N]` in `text`, in order, literal or not.
pub(crate) fn marks(text: &str) -> Vec<Mark> {
    let mut found = Vec::new();
    let mut search = 0;
    while let Some(offset) = text[search..].find(IMAGE_MARK) {
        let start = search + offset;
        search = start + IMAGE_MARK.len();
        let digits = text[search..].strip_prefix(' ').unwrap_or("");
        let Some(len) = digits
            .find(']')
            .filter(|len| *len > 0 && digits[..*len].bytes().all(|byte| byte.is_ascii_digit()))
        else {
            continue;
        };
        let Ok(number) = digits[..len].parse() else {
            continue;
        };
        let end = search + 1 + len + 1;
        found.push(Mark { start, end, number });
        search = end;
    }
    found
}

/// Where an image goes in the draft: marked at a byte offset, or after the text.
pub(crate) fn image_placement(
    marks: &[Mark],
    items: &[Attachment],
    index: usize,
) -> Option<Placement> {
    if !matches!(items.get(index), Some(Attachment::Image(_))) {
        return None;
    }
    marks
        .iter()
        .find(|mark| mark.number == index + 1)
        .map(|mark| Placement::Marked(mark.start))
        .or(Some(Placement::AfterText))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    Marked(usize),
    AfterText,
}

/// Renumber the marks of a draft after the tray changed, so `[image N]` keeps
/// naming the image it named before: marks above `removed` shift down by one.
pub(crate) fn renumber(text: &mut String, removed: usize) {
    let mut edits: Vec<(Mark, usize)> = Vec::new();
    for mark in marks(text) {
        if mark.number > removed + 1 {
            edits.push((mark, mark.number - 1));
        }
    }
    for (mark, number) in edits.into_iter().rev() {
        text.replace_range(mark.start..mark.end, &format!("[image {number}]"));
    }
}

/// Remove `number`'s mark from the draft, returning its byte offset.
pub(crate) fn take_mark(text: &mut String, number: usize) -> Option<usize> {
    let mark = marks(text).into_iter().find(|mark| mark.number == number)?;
    let start = mark.start;
    text.replace_range(mark.start..mark.end, "");
    // Keep at most one space where the mark was: `run [image 1].` reads
    // `run.`, `run [image 1] why` reads `run why`, and `[image 1] then`
    // reads `then`.
    let before_space = text[..start].ends_with(' ');
    let after_space = text[start..].starts_with(' ');
    if before_space || after_space {
        // Drop the space on whichever side has one; with both, the left one.
        let at = if before_space { start - 1 } else { start };
        text.replace_range(at..at + 1, "");
        return Some(at);
    }
    Some(start)
}

/// Put a mark for `number` back at `offset`, keeping one space on each side.
pub(crate) fn restore_mark(text: &mut String, number: usize, offset: usize) {
    let mut insertion = format!("[image {number}]");
    let before = text[..offset].chars().next_back();
    let after = text[offset..].chars().next();
    if before.is_some_and(|ch| ch != ' ' && ch != '\n') {
        insertion.insert(0, ' ');
    }
    if after.is_some_and(|ch| ch.is_alphanumeric()) {
        insertion.push(' ');
    }
    text.insert_str(offset, &insertion);
}

/// The `[image N]` that ⌫ at the caret deletes as one unit. The image stays in
/// the tray and goes after the text.
pub(crate) fn mark_ending_at(text: &str, caret: usize) -> Option<Mark> {
    marks(text).into_iter().find(|mark| mark.end == caret)
}

/// The `[image N]` that Delete at the caret removes as one unit.
pub(crate) fn mark_starting_at(text: &str, caret: usize) -> Option<Mark> {
    marks(text).into_iter().find(|mark| mark.start == caret)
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

/// Checks every attachment before a send. An image cannot go to a model that
/// reads text only; an attachment cannot go once its file has left the
/// workspace. Each blocked attachment is reported with its tray index.
pub(super) fn blocked(tray: &Tray, accepts_images: bool) -> Vec<(usize, Blocked)> {
    tray.items
        .iter()
        .enumerate()
        .filter_map(|(index, attachment)| {
            let reason = match attachment {
                Attachment::Image(image) if !accepts_images => {
                    return Some((index, Blocked::TextOnlyModel));
                }
                Attachment::Image(image) => (!exists(&image.uri)).then_some(Blocked::Gone),
                Attachment::File(file) => (!exists(&file.uri)).then_some(Blocked::Gone),
            };
            reason.map(|reason| (index, reason))
        })
        .collect()
}

fn exists(uri: &Url) -> bool {
    uri.to_file_path().is_ok_and(|path| path.is_file())
}

/// A draft mark that names no image in the tray, with its number.
pub(crate) fn dangling_mark(items: &[Attachment], text: &str) -> Option<usize> {
    marks(text).into_iter().find_map(|mark| {
        (!matches!(
            items.get(mark.number.checked_sub(1)?),
            Some(Attachment::Image(_))
        ))
        .then_some(mark.number)
    })
}

/// What a chip says after the name: an image's size, a file's length.
pub(crate) fn detail(attachment: &Attachment) -> String {
    let path = match attachment {
        Attachment::Image(image) => &image.uri,
        Attachment::File(file) => &file.uri,
    };
    let Ok(path) = path.to_file_path() else {
        return String::new();
    };
    match attachment {
        Attachment::Image(_) => std::fs::metadata(&path)
            .map(|meta| byte_size(meta.len()))
            .unwrap_or_default(),
        Attachment::File(_) => line_count(&path)
            .map(|lines| format!("{lines} lines"))
            .unwrap_or_default(),
    }
}

/// A text file's line count, or `None` for a binary file or one that cannot
/// be read. Chips draw on every frame, so a count is kept until the file's
/// size or modified time changes, and a frame costs one `stat`.
fn line_count(path: &Path) -> Option<usize> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io::Read;
    use std::time::SystemTime;

    type Counts = HashMap<PathBuf, (Option<SystemTime>, u64, Option<usize>)>;
    thread_local! {
        static COUNTS: RefCell<Counts> = RefCell::new(HashMap::new());
    }
    let meta = std::fs::metadata(path).ok()?;
    let stamp = (meta.modified().ok(), meta.len());
    if let Some(count) = COUNTS.with_borrow(|counts| {
        counts
            .get(path)
            .filter(|(modified, len, _)| (*modified, *len) == stamp)
            .map(|(_, _, count)| *count)
    }) {
        return count;
    }
    // Read in pieces, so a large file is counted without holding it whole.
    // A NUL byte marks a binary file, which has no line count.
    let count = (|| {
        let mut file = std::fs::File::open(path).ok()?;
        let mut buffer = vec![0; 64 * 1024];
        let (mut newlines, mut last) = (0, None);
        loop {
            let read = file.read(&mut buffer).ok()?;
            if read == 0 {
                break;
            }
            let piece = &buffer[..read];
            if piece.contains(&0) {
                return None;
            }
            newlines += piece.iter().filter(|&&byte| byte == b'\n').count();
            last = piece.last().copied();
        }
        Some(match last {
            None => 0,
            Some(b'\n') => newlines,
            Some(_) => newlines + 1,
        })
    })();
    COUNTS.with_borrow_mut(|counts| {
        counts.insert(path.to_path_buf(), (stamp.0, stamp.1, count));
    });
    count
}

/// A file size as the tray says it: `8 B`, `1.2 MB`.
pub(crate) fn byte_size(bytes: u64) -> String {
    const UNIT: u64 = 1024;
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut divisor = 1;
    let mut unit = 0;
    while unit + 1 < units.len() && bytes >= divisor * UNIT {
        divisor *= UNIT;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{:.1} {}", bytes as f64 / divisor as f64, units[unit])
    }
}

/// `/attach`: one list of the draft's images and files, a path to add one,
/// and where each goes in the prompt.
#[derive(Default)]
pub(super) struct AttachmentPanel {
    pub picker: Picker,
    pub input: text_panel::TextPanel,
    /// The rest of the workspace path that matches what was typed.
    pub completion: Option<String>,
}

pub(super) enum AttachmentAction {
    Close,
    Add(String),
    /// Remove the selected row, keeping the choice on the next one.
    Remove(usize),
    /// Complete the typed path from the workspace.
    Complete,
    None,
}

impl AttachmentPanel {
    pub fn key(&mut self, event: KeyEvent, count: usize) -> AttachmentAction {
        if event.kind == KeyEventKind::Press && event.code == KeyCode::Tab {
            return AttachmentAction::Complete;
        }
        match event.code {
            KeyCode::Delete | KeyCode::Backspace
                if count > 0
                    && self.input.draft().is_empty()
                    && event.kind == KeyEventKind::Press =>
            {
                let index = self.picker.selected.min(count - 1);
                // Focus stays on the next attachment, which now sits at `index`.
                self.picker.selected = index.min(count.saturating_sub(2));
                AttachmentAction::Remove(index)
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End
                if event.modifiers == KeyModifiers::NONE =>
            {
                match self.picker.key(event, count, false) {
                    PickerInput::Close => AttachmentAction::Close,
                    _ => AttachmentAction::None,
                }
            }
            // ⏎ adds a typed path; with none typed it does nothing.
            KeyCode::Enter
                if event.kind == KeyEventKind::Press && self.input.draft().trim().is_empty() =>
            {
                AttachmentAction::None
            }
            KeyCode::Esc => AttachmentAction::Close,
            _ => match self.input.key(event) {
                text_panel::Input::Submit(path) => AttachmentAction::Add(path),
                text_panel::Input::Close => AttachmentAction::Close,
                text_panel::Input::None => AttachmentAction::None,
            },
        }
    }

    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> ListRows {
        let area = panel_at_bottom(frame.area(), (app.tray.items.len() + 7) as u16);
        let inner = dialog(
            frame,
            area,
            "Attachments",
            "↑↓ Move · Enter Add · Backspace Remove · Ctrl+Z Put back · Esc Close",
        );
        let [_, editor, list_area, info] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(inner);
        let title_area = Rect::new(inner.x, inner.y.saturating_sub(2), inner.width, 1);
        let count = app.tray.items.len();
        let meta = format!("{count} in this draft · type a path to add");
        frame.render_widget(title_line(title_area.width, &meta), title_area);
        let typed = self.input.draft();
        let ghost = self
            .completion
            .as_deref()
            .filter(|completion| completion.starts_with(typed) && completion.len() > typed.len())
            .map(|completion| safe_text(&completion[typed.len()..]))
            .unwrap_or_default();
        let hint = "⇥ complete";
        let hint_width = display_width(hint) as u16;
        let room = usize::from(editor.width.saturating_sub(hint_width + 4));
        let shown = safe_text(typed);
        let shown = if display_width(&shown) + display_width(&ghost) <= room {
            shown
        } else {
            surface::fit(&shown, room)
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" Add  ", surface::quiet()),
                Span::styled(shown.clone(), surface::foreground()),
                Span::styled(ghost, surface::dim()),
            ]))
            .style(surface::raised()),
            editor,
        );
        frame.render_widget(
            Paragraph::new(hint).style(surface::quiet()),
            Rect::new(
                editor.right().saturating_sub(hint_width),
                editor.y,
                hint_width,
                1,
            ),
        );
        if !typed.is_empty() {
            frame.set_cursor_position(ratatui::layout::Position::new(
                editor.x + 6 + display_width(&shown) as u16,
                editor.y,
            ));
        }
        let draft = app.composer.text();
        let draft_marks = marks(draft);
        let items = app
            .tray
            .items
            .iter()
            .enumerate()
            .map(|(index, attachment)| {
                let placement = image_placement(&draft_marks, &app.tray.items, index)
                    .map(|_| "marked in the draft")
                    .unwrap_or("after the text");
                let number = format!("{:>2} ", index + 1);
                let icon = match attachment {
                    Attachment::Image(_) => "▣",
                    Attachment::File(_) => "▤",
                };
                let name = surface::fit(&safe_text(attachment.name()), NAME_WIDTH);
                let detail = surface::fit(&detail(attachment), SIZE_WIDTH);
                let status_width = display_width(placement) + 1;
                let path_room = usize::from(list_area.width).saturating_sub(
                    NUMBER_WIDTH + ICON_WIDTH + NAME_WIDTH + SIZE_WIDTH + status_width + 8,
                );
                let path = attachment.path(&app.options.workspace);
                let path = surface::fit_start(&safe_text(&path), path_room);
                ListItem::new(Line::from(vec![
                    Span::raw(number),
                    Span::styled(format!("{icon} "), icon_style(attachment)),
                    Span::styled(format!("{name}   "), Style::default()),
                    Span::styled(format!("{detail}   "), surface::quiet()),
                    Span::styled(path, surface::quiet()),
                    Span::raw("   "),
                    Span::styled(placement, surface::quiet()),
                ]))
            })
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
            "Images: PNG, JPEG, GIF, WebP · files: any text file in this workspace · checked again on send"
        };
        frame.render_widget(
            Paragraph::new(surface::fit(text, info.width as usize)).style(surface::quiet()),
            info,
        );
        rows
    }
}

/// The list's fixed slots, in cells.
const NUMBER_WIDTH: usize = 3;
const ICON_WIDTH: usize = 2;
const NAME_WIDTH: usize = 24;
const SIZE_WIDTH: usize = 9;

fn icon_style(attachment: &Attachment) -> Style {
    match attachment {
        Attachment::Image(_) => surface::secondary(),
        Attachment::File(_) => surface::quiet(),
    }
}

fn title_line(width: u16, meta: &str) -> Line<'static> {
    let title = "Attachments";
    let gap = usize::from(width).saturating_sub(display_width(title) + display_width(meta) + 2);
    Line::from(vec![
        Span::styled(
            title.to_owned(),
            surface::foreground().add_modifier(ratatui::style::Modifier::BOLD),
        ),
        Span::raw(" ".repeat(gap)),
        Span::styled(meta.to_owned(), surface::quiet()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tray of `paths`; an image the workspace lacks is made first, since
    /// only an image that exists attaches.
    fn tray(paths: &[&str], workspace: &Path) -> Tray {
        let mut tray = Tray::default();
        for path in paths {
            let file = workspace.join(path);
            if image_mime(&file).is_some() && !file.exists() {
                std::fs::write(&file, [0x89, b'P', b'N', b'G']).unwrap();
            }
            match Image::new(workspace, path) {
                Ok(image) => tray.items.push(Attachment::Image(image)),
                Err(_) => tray
                    .items
                    .push(Attachment::File(FileMention::new(workspace, path).unwrap())),
            }
        }
        tray
    }

    #[test]
    fn marks_number_from_the_tray_and_unmarked_images_follow_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        std::fs::write(dir.path().join("one.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(dir.path().join("two.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        let tray = tray(&["one.png", "two.png"], &workspace);
        let parts = prompt_parts("Before [image 1] after", &tray).unwrap();
        assert!(
            matches!(&parts[..], [PromptPart::Text("Before "), PromptPart::Image(first), PromptPart::Text(" after"), PromptPart::Image(last)]
                if first.name == "one.png" && last.name == "two.png")
        );
        assert_eq!(
            prompt_label(&parts),
            "Before [Image: one.png] after [Image: two.png]"
        );
        // A mark that names no image in the tray is refused.
        let single = self::tray(&["one.png"], &workspace);
        assert!(prompt_parts("[image 2] alone", &single).is_err());
        assert!(dangling_mark(&single.items, "[image 1] and [image 1]").is_none());
        assert_eq!(
            dangling_mark(&single.items, "[image 1] and [image 3]"),
            Some(3)
        );
    }

    #[test]
    fn preserves_markers_in_code_escaped_text_and_markdown_links() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let tray = tray(&["one.png"], &workspace);
        let text = "Use \\[image 1], `[image 1]`, and [image 1](https://example.test).\n\n```\n[image 1]\n```";
        let parts = prompt_parts(text, &tray).unwrap();
        assert!(
            matches!(&parts[..], [PromptPart::Text(value), PromptPart::Image(_)] if *value == text)
        );
    }

    #[test]
    fn marks_are_found_and_renumbered_as_the_tray_changes() {
        assert_eq!(
            marks("a [image 2] b [image 12] c [image] d [image x] e [image 0]"),
            vec![
                Mark {
                    start: 2,
                    end: 11,
                    number: 2
                },
                Mark {
                    start: 14,
                    end: 24,
                    number: 12
                },
                Mark {
                    start: 49,
                    end: 58,
                    number: 0
                },
            ]
        );
        let mut text = "See [image 3] and [image 1]".to_owned();
        renumber(&mut text, 0);
        assert_eq!(text, "See [image 2] and [image 1]");

        let mut text = "Here is the run [image 1]. Why?".to_owned();
        assert_eq!(take_mark(&mut text, 1), Some(15));
        assert_eq!(text, "Here is the run. Why?");
        restore_mark(&mut text, 1, 15);
        assert_eq!(text, "Here is the run [image 1]. Why?");

        let mut text = "[image 1] then text".to_owned();
        assert_eq!(take_mark(&mut text, 1), Some(0));
        assert_eq!(text, "then text");
        restore_mark(&mut text, 1, 0);
        assert_eq!(text, "[image 1] then text");

        let mut text = "run [image 1] why".to_owned();
        assert_eq!(take_mark(&mut text, 1), Some(3));
        assert_eq!(text, "run why");
        restore_mark(&mut text, 1, 3);
        assert_eq!(text, "run [image 1] why");
        assert_eq!(
            mark_ending_at("See [image 2] here", 13).map(|mark| mark.number),
            Some(2)
        );
        assert!(mark_ending_at("See [image 2] here", 8).is_none());
        assert_eq!(
            mark_starting_at("See [image 2] here", 4).map(|mark| mark.number),
            Some(2)
        );
    }

    #[test]
    fn a_mark_names_its_image_after_a_removal_renumbers_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        std::fs::write(dir.path().join("one.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(dir.path().join("two.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "notes").unwrap();
        let mut tray = tray(&["one.png", "notes.txt", "two.png"], &workspace);
        let text = "Run [image 3] with notes";
        let draft_marks = marks(text);
        assert_eq!(
            image_placement(&draft_marks, &tray.items, 2),
            Some(Placement::Marked(4))
        );
        assert_eq!(
            image_placement(&draft_marks, &tray.items, 0),
            Some(Placement::AfterText)
        );
        assert_eq!(image_placement(&draft_marks, &tray.items, 1), None);

        tray.items.remove(0);
        let mut draft = text.to_owned();
        renumber(&mut draft, 0);
        assert_eq!(draft, "Run [image 2] with notes");
        let parts = prompt_parts(&draft, &tray).unwrap();
        assert!(
            matches!(&parts[..], [PromptPart::Text("Run "), PromptPart::Image(image), PromptPart::Text(" with notes")] if image.name == "two.png")
        );
    }

    #[test]
    fn a_send_is_blocked_for_a_text_only_model_or_a_gone_file() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        std::fs::write(dir.path().join("shot.png"), vec![0u8; 2048]).unwrap();
        std::fs::write(dir.path().join("notes.txt"), "one\ntwo\nthree\n").unwrap();
        let tray = tray(&["shot.png", "notes.txt"], &workspace);
        assert!(blocked(&tray, true).is_empty());
        assert_eq!(blocked(&tray, false), vec![(0, Blocked::TextOnlyModel)]);
        assert_eq!(detail(&tray.items[0]), "2.0 KB");
        assert_eq!(detail(&tray.items[1]), "3 lines");

        std::fs::remove_file(dir.path().join("notes.txt")).unwrap();
        assert_eq!(blocked(&tray, true), vec![(1, Blocked::Gone)]);
        assert_eq!(detail(&tray.items[1]), "");
    }

    #[test]
    fn dropped_paths_read_every_way_terminals_write_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let spaced = root.join("my shot (1).png");
        let other = root.join("it's.png");
        std::fs::write(&spaced, "x").unwrap();
        std::fs::write(&other, "x").unwrap();
        std::fs::write(root.join("notes.txt"), "x").unwrap();
        let s = spaced.display().to_string();
        let o = other.display().to_string();
        let one = Some(vec![spaced.clone()]);
        assert_eq!(dropped_paths(&s, &root), one);
        assert_eq!(dropped_paths(&format!("'{s}' "), &root), one);
        assert_eq!(dropped_paths(&format!("\"{s}\""), &root), one);
        assert_eq!(dropped_paths(&s.replace(' ', "\\ "), &root), one);
        assert_eq!(
            dropped_paths(url::Url::from_file_path(&spaced).unwrap().as_str(), &root),
            one
        );
        let both = Some(vec![spaced.clone(), other.clone()]);
        assert_eq!(dropped_paths(&format!("{s}\n{o}\n"), &root), both);
        assert_eq!(
            dropped_paths(&format!("'{s}' '{}'", o.replace('\'', "'\\''")), &root),
            both
        );
        // A relative image counts; a relative file name stays text.
        assert_eq!(
            dropped_paths("my\\ shot\\ (1).png", &root),
            Some(vec![spaced])
        );
        assert_eq!(dropped_paths("notes.txt", &root), None);
        assert_eq!(dropped_paths("fix the bug", &root), None);
        assert_eq!(dropped_paths(&format!("'{s}"), &root), None);
        assert_eq!(
            dropped_paths(&root.join("gone.png").display().to_string(), &root),
            None
        );
        assert_eq!(dropped_paths("  ", &root), None);
    }

    #[test]
    fn a_workspace_image_goes_as_a_link_and_any_other_as_its_bytes() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("in.png"), [1, 2, 3]).unwrap();
        std::fs::write(outside.path().join("out.JPG"), [1, 2, 3]).unwrap();
        let inside = Image::new(workspace.path(), "in.png").unwrap();
        assert_eq!(inside.block().unwrap()["type"], "resource_link");
        let away = outside.path().join("out.JPG");
        let away = Image::new(workspace.path(), away.to_str().unwrap()).unwrap();
        let block = away.block().unwrap();
        assert_eq!(block["type"], "image");
        assert_eq!(block["mimeType"], "image/jpeg");
        assert_eq!(block["data"], "AQID");
        assert_eq!(block["_meta"][NAME_META], "out.JPG");
        // Not an image, and not there, are refused.
        assert!(Image::new(workspace.path(), "in.txt").is_err());
        assert!(Image::new(workspace.path(), "gone.png").is_err());
    }

    #[test]
    fn a_line_count_follows_the_file_and_a_binary_file_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "one\ntwo").unwrap();
        assert_eq!(line_count(&path), Some(2));
        // A new length is a new count, even within the same second.
        std::fs::write(&path, "one\ntwo\nthree\nfour\n").unwrap();
        assert_eq!(line_count(&path), Some(4));
        std::fs::write(&path, "").unwrap();
        assert_eq!(line_count(&path), Some(0));

        let binary = dir.path().join("data.bin");
        std::fs::write(&binary, [b'a', 0, b'\n']).unwrap();
        assert_eq!(line_count(&binary), None);
    }

    #[test]
    fn sizes_read_as_bytes_then_binary_units() {
        assert_eq!(byte_size(8), "8 B");
        assert_eq!(byte_size(212 * 1024), "212.0 KB");
        assert_eq!(byte_size(1_258_291), "1.2 MB");
    }

    #[test]
    fn the_attach_panel_adds_completes_removes_and_closes() {
        let mut panel = AttachmentPanel::default();
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(
            panel.key(press(KeyCode::Tab), 0),
            AttachmentAction::Complete
        ));
        assert!(matches!(
            panel.key(press(KeyCode::Esc), 0),
            AttachmentAction::Close
        ));
        panel.input.paste("src/retry.rs");
        assert!(
            matches!(panel.key(press(KeyCode::Enter), 0), AttachmentAction::Add(path) if path == "src/retry.rs")
        );
        assert!(matches!(
            panel.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), 0),
            AttachmentAction::None
        ));
        assert_eq!(panel.input.draft(), "src/retry.rsx");
        // ⌫ edits the path while one is typed, and removes a row otherwise.
        assert!(matches!(
            panel.key(press(KeyCode::Backspace), 3),
            AttachmentAction::None
        ));
        assert_eq!(panel.input.draft(), "src/retry.rs");
        while !panel.input.draft().is_empty() {
            panel.input.key(press(KeyCode::Backspace));
        }
        // Removing the first of three leaves the choice on the one that took its place.
        assert!(matches!(
            panel.key(press(KeyCode::Delete), 3),
            AttachmentAction::Remove(0)
        ));
        assert_eq!(panel.picker.selected, 0);
        panel.picker.selected = 2;
        assert!(matches!(
            panel.key(press(KeyCode::Delete), 3),
            AttachmentAction::Remove(2)
        ));
        assert_eq!(panel.picker.selected, 1);
        // ⏎ with nothing typed does nothing; it adds only a typed path.
        assert!(matches!(
            panel.key(press(KeyCode::Enter), 1),
            AttachmentAction::None
        ));
    }
}
