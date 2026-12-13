use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::attachments::{self, Attachment, Blocked, marks, renumber, restore_mark, take_mark};
use super::{App, Panel};
use crate::bindings::Action;
use crate::surface;
use crate::text::{safe_text, width::display_width};

/// The tray has focus: the draft dims and the chosen attachment is highlighted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TrayFocus {
    /// The chosen attachment, by tray index.
    pub selected: usize,
}

/// What the user did in the tray.
pub(super) enum TrayAction {
    /// Leave the tray for the draft.
    Leave,
    /// Remove the chosen attachment and its mark. The name is for the footer.
    Remove(String),
    /// Put back the last removal. The name is for the footer.
    Restore(String),
    /// Show the chosen attachment in the pager.
    Preview(usize),
    None,
}

impl App<'_> {
    /// ↑ from the draft's first line enters the tray, choosing the attachment
    /// whose mark is nearest the caret, or the last one.
    pub(super) fn tray_up_from_draft(&mut self) -> bool {
        if self.tray.items.is_empty()
            || self.composer.caret_row().0 > 0
            || self.composer.recall_is_active()
        {
            return false;
        }
        let caret = self.composer.cursor();
        let last = self.tray.items.len() - 1;
        let selected = marks(self.composer.text())
            .into_iter()
            .filter(|mark| mark.number >= 1)
            .min_by_key(|mark| mark.start.abs_diff(caret))
            .map_or(last, |mark| (mark.number - 1).min(last));
        self.tray_focus = Some(TrayFocus { selected });
        true
    }

    pub(super) fn tray_key(&mut self, key: KeyEvent) -> TrayAction {
        let Some(focus) = self.tray_focus.as_mut() else {
            return TrayAction::None;
        };
        let count = self.tray.items.len();
        if count == 0 {
            self.tray_focus = None;
            return TrayAction::Leave;
        }
        if key.kind != KeyEventKind::Press {
            return TrayAction::None;
        }
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Left if plain => focus.selected = focus.selected.saturating_sub(1),
            KeyCode::Right if plain => focus.selected = (focus.selected + 1).min(count - 1),
            KeyCode::Home if plain => focus.selected = 0,
            KeyCode::End if plain => focus.selected = count - 1,
            KeyCode::Up if plain && focus.selected == 0 => {
                self.tray_focus = None;
                return TrayAction::Leave;
            }
            KeyCode::Up if plain => focus.selected = focus.selected.saturating_sub(1),
            KeyCode::Down if plain => {
                if focus.selected + 1 == count {
                    self.tray_focus = None;
                    return TrayAction::Leave;
                }
                focus.selected += 1;
            }
            KeyCode::Esc if plain => {
                self.tray_focus = None;
                return TrayAction::Leave;
            }
            KeyCode::Backspace | KeyCode::Delete if plain => {
                let index = focus.selected;
                let name = safe_text(self.tray.items[index].name());
                self.remove_attachment(index);
                if self.tray.items.is_empty() {
                    self.tray_focus = None;
                } else {
                    let selected = index.min(self.tray.items.len() - 1);
                    self.tray_focus = Some(TrayFocus { selected });
                }
                return TrayAction::Remove(name);
            }
            _ if Action::Undo.matches(key) => {
                let focus = *focus;
                let Some(name) = self.restore_attachment(true) else {
                    return TrayAction::None;
                };
                let selected = self
                    .tray
                    .removed
                    .as_ref()
                    .map_or(focus.selected, |removed| removed.index);
                self.tray_focus = Some(TrayFocus { selected });
                return TrayAction::Restore(name);
            }
            KeyCode::Enter if plain => return TrayAction::Preview(focus.selected),
            _ => return TrayAction::None,
        }
        TrayAction::None
    }

    /// ⌫ removes an attachment and its `[image N]` mark together, and the marks
    /// above it renumber. Focus stays on the next attachment.
    pub(super) fn remove_attachment(&mut self, index: usize) {
        let Some(attachment) = self.tray.items.get(index).cloned() else {
            return;
        };
        let mut text = self.composer.text().to_owned();
        let mark = attachment
            .image()
            .and_then(|_| take_mark(&mut text, index + 1));
        renumber(&mut text, index);
        self.composer.replace_all(&text);
        self.tray.items.remove(index);
        self.tray.removed = Some(attachments::Removed {
            attachment,
            index,
            mark,
            undo_depth: self.composer.undo_depth(),
        });
        if let Some(focus) = self.tray_focus.as_mut() {
            focus.selected = focus.selected.min(self.tray.items.len().saturating_sub(1));
        }
    }

    /// ^Z puts back the last removal: the attachment at its tray index and,
    /// unless the composer's own undo will do it, its mark at its offset.
    pub(super) fn restore_attachment(&mut self, text_too: bool) -> Option<String> {
        let removed = self.tray.removed.clone()?;
        let index = removed.index.min(self.tray.items.len());
        if text_too {
            let mut text = self.composer.text().to_owned();
            shift_marks_up(&mut text, index);
            let offset = removed.mark.unwrap_or(text.len());
            if removed.attachment.image().is_some() {
                restore_mark(&mut text, index + 1, offset);
            }
            self.composer.replace_all(&text);
        }
        self.tray.items.insert(index, removed.attachment.clone());
        self.tray.removed = Some(removed);
        Some(safe_text(self.tray.items[index].name()))
    }

    /// Attach an image while typing: `[image N]` lands at the caret in amber,
    /// so the model reads it at that point. Returns the number it took.
    pub(super) fn attach_image_at_caret(&mut self, image: attachments::Image) -> Option<usize> {
        if self
            .tray
            .items
            .iter()
            .any(|existing| existing.image().is_some_and(|held| held.matches(&image)))
        {
            return None;
        }
        let number = self.tray.items.len() + 1;
        self.tray.items.push(Attachment::Image(image));
        let caret = self.composer.cursor();
        let text = self.composer.text();
        let before = text[..caret].chars().next_back();
        let after = text[caret..].chars().next();
        let mut insertion = format!("[image {number}]");
        if before.is_some_and(|ch| ch != ' ' && ch != '\n' && ch != '\t') {
            insertion.insert(0, ' ');
        }
        if after.is_some_and(|ch| ch != ' ' && ch != '\n' && ch != '\t') {
            insertion.push(' ');
        }
        self.composer.splice(caret, caret, &insertion);
        Some(number)
    }

    /// A file goes after the text, so it takes no mark.
    pub(super) fn attach_file(&mut self, file: attachments::FileMention) -> bool {
        if self
            .tray
            .items
            .iter()
            .any(|existing| matches!(existing, Attachment::File(held) if held == &file))
        {
            return false;
        }
        self.tray.items.push(Attachment::File(file));
        true
    }

    /// Every attachment that cannot go with the draft, with why.
    pub(super) fn blocked_attachments(&self) -> Vec<(usize, Blocked)> {
        attachments::blocked(&self.tray, self.accepts_images())
    }

    pub(super) fn accepts_images(&self) -> bool {
        self.client
            .as_ref()
            .is_some_and(crate::acp::Client::accepts_images)
    }
}

impl App<'_> {
    /// ⏎ on a chosen attachment shows it in the pager: an image's name, size
    /// and path, or a file's text.
    pub(super) fn preview_attachment(&mut self, index: usize) {
        let Some(attachment) = self.tray.items.get(index) else {
            return;
        };
        let path = attachment.path(&self.options.workspace);
        let name = safe_text(attachment.name());
        let body = match attachment {
            Attachment::Image(_) => {
                format!(
                    "{name}\n{}\n{}",
                    attachments::detail(attachment).trim_end(),
                    safe_text(&path)
                )
            }
            Attachment::File(_) => attachment
                .uri()
                .to_file_path()
                .ok()
                .and_then(|path| std::fs::read_to_string(path).ok())
                .map(|text| safe_text(&text))
                .unwrap_or_else(|| format!("{name} is gone")),
        };
        self.panel = Panel::Preview {
            title: format!(
                "Attachment {} · {}",
                index + 1,
                if attachment.image().is_some() {
                    "image"
                } else {
                    "file"
                }
            ),
            body: body.lines().map(str::to_owned).collect(),
        };
    }

    /// Files dropped on the terminal arrive as a paste of their paths; they
    /// attach instead of being typed. Images take a mark at the caret, from
    /// anywhere; other files go after the text, from the workspace. If any
    /// part cannot attach, the paste stays text.
    pub(super) fn paste_attachment(&mut self, text: &str) -> bool {
        let workspace = self.options.workspace.clone();
        let Some(paths) = attachments::dropped_paths(text, &workspace) else {
            return false;
        };
        let mut dropped = Vec::new();
        for path in &paths {
            let Some(path) = path.to_str() else {
                return false;
            };
            if let Ok(image) = attachments::Image::new(&workspace, path) {
                dropped.push(Attachment::Image(image));
            } else if let Ok(file) = attachments::FileMention::new(&workspace, path) {
                dropped.push(Attachment::File(file));
            } else {
                return false;
            }
        }
        for attachment in dropped {
            match attachment {
                Attachment::Image(image) => {
                    self.attach_image_at_caret(image);
                }
                Attachment::File(file) => {
                    self.attach_file(file);
                }
            }
        }
        true
    }
}

/// ⇥ in the panel's Add row: the workspace path that begins with what was
/// typed, when the workspace holds exactly one such file.
pub(super) fn complete_path(workspace: &std::path::Path, typed: &str) -> Option<String> {
    if typed.is_empty() {
        return None;
    }
    let workspace = workspace.canonicalize().ok()?;
    let mut files: Vec<_> = ignore::WalkBuilder::new(&workspace)
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            entry
                .path()
                .strip_prefix(&workspace)
                .ok()?
                .to_str()
                .map(str::to_owned)
        })
        .filter(|path| path.starts_with(typed))
        .collect();
    files.sort();
    let mut files = files.into_iter();
    let first = files.next()?;
    files.next().is_none().then_some(first)
}

/// Marks above `index` name one higher, so the restored attachment takes its
/// old number back.
fn shift_marks_up(text: &mut String, index: usize) {
    let edits: Vec<_> = marks(text)
        .into_iter()
        .filter(|mark| mark.number > index)
        .map(|mark| (mark, mark.number + 1))
        .collect();
    for (mark, number) in edits.into_iter().rev() {
        text.replace_range(mark.start..mark.end, &format!("[image {number}]"));
    }
}

/// The tray row: numbered chips for each attachment, and `↑ manage` at the
/// right. An attachment that cannot go says why in fault red; the chosen one
/// sits on a fill.
pub(super) fn tray_line(app: &App<'_>, width: usize) -> Line<'static> {
    let blocked = app.blocked_attachments();
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (index, attachment) in app.tray.items.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("   "));
        }
        spans.extend(chip(app, attachment, index, &blocked));
    }
    // The right edge names the chosen attachment's path while the tray has
    // focus, and otherwise offers the way in.
    let hint = tray_path(app).unwrap_or_else(|| "↑ manage".to_owned());
    let used: usize = spans.iter().map(|span| display_width(&span.content)).sum();
    if used + display_width(&hint) + 2 <= width {
        spans.push(Span::raw(" ".repeat(width - used - display_width(&hint))));
        spans.push(Span::styled(hint, surface::quiet()));
        Line::from(spans)
    } else {
        let line = Line::from(spans);
        let room = width.saturating_sub(display_width(&hint) + 2).max(1);
        let mut text = surface::fit(&line.to_string(), room);
        text.push_str(
            &" ".repeat(width.saturating_sub(display_width(&text) + display_width(&hint))),
        );
        text.push_str(&hint);
        Line::from(vec![Span::raw(text)])
    }
}

fn chip(
    app: &App<'_>,
    attachment: &Attachment,
    index: usize,
    blocked: &[(usize, Blocked)],
) -> Vec<Span<'static>> {
    let fault = blocked
        .iter()
        .find(|(blocked, _)| *blocked == index)
        .map(|(_, reason)| *reason);
    let chosen = app.tray_focus.is_some_and(|focus| focus.selected == index);
    let icon = match attachment {
        Attachment::Image(_) => "▣",
        Attachment::File(_) => "▤",
    };
    let note = match fault {
        Some(reason) => format!("  {}", reason.label()),
        None if matches!(attachment, Attachment::Image(_)) => {
            format!("  {}", attachments::detail(attachment).trim_end())
        }
        None => format!("  {}", attachments::detail(attachment)),
    };
    let style = match (chosen, fault) {
        (true, Some(_)) => surface::chip(surface::Tone::Fault),
        (true, None) => surface::chip(surface::Tone::Accent),
        (false, Some(_)) => surface::fault(),
        (false, None) if matches!(attachment, Attachment::Image(_)) => Style::default(),
        (false, None) => surface::quiet(),
    };
    let text_style = if chosen { style } else { Style::default() };
    let mut spans = vec![
        Span::styled(
            format!("{} ", index + 1),
            if chosen { style } else { surface::quiet() },
        ),
        Span::styled(
            format!("{icon} "),
            match fault {
                Some(_) => surface::fault(),
                None if matches!(attachment, Attachment::Image(_)) => surface::secondary(),
                None => surface::quiet(),
            },
        ),
        Span::styled(
            safe_text(attachment.name()),
            text_style.add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            note,
            if fault.is_some() {
                surface::fault()
            } else {
                surface::quiet()
            },
        ),
    ];
    if chosen {
        let last = spans.len() - 1;
        spans.insert(0, Span::raw(" "));
        spans.push(Span::raw(" "));
        for span in &mut spans[1..last] {
            span.style = style;
        }
    }
    spans
}

/// The right edge of the tray while it has focus: the chosen attachment's path.
pub(super) fn tray_path(app: &App<'_>) -> Option<String> {
    let focus = app.tray_focus.as_ref()?;
    let attachment = app.tray.items.get(focus.selected)?;
    Some(safe_text(&attachment.path(&app.options.workspace)))
}

pub(super) fn render_tray(frame: &mut Frame<'_>, app: &App<'_>, area: Rect) {
    if app.tray.items.is_empty() || area.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(tray_line(app, usize::from(area.width))).style(surface::raised()),
        area,
    );
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    use super::super::view;
    use super::{
        super::attachments::{Attachment, PromptPart},
        App, Panel,
    };
    use crate::accounts::{Account, AccountAccess};
    use crate::app::attachments::IMAGE_MARK;
    use crate::app::tests::test_app_with;
    use crate::{acp::Client, surface};

    const CONTROL: KeyModifiers = KeyModifiers::CONTROL;

    fn account() -> Account {
        Account {
            name: "Mock".to_owned(),
            kind: "mock".to_owned(),
            provider: "Mock".to_owned(),
            access: AccountAccess::NoKeyRequired,
            key_variable: None,
            models: vec!["local/default".to_owned()],
            base_url: None,
            endpoint: None,
            listed: true,
            key_help: None,
            saved: false,
        }
    }

    /// A workspace with an image, a text file, and a second image.
    struct Workspace {
        dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl Workspace {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            for folder in ["src", "target", "tests"] {
                std::fs::create_dir(root.join(folder)).unwrap();
            }
            std::fs::write(
                root.join("target/flaky-run.png"),
                vec![0x89, b'P', b'N', b'G', 0, 0, 0, 0],
            )
            .unwrap();
            std::fs::write(root.join("src/retry.rs"), "fn main() {\n    retry();\n}\n").unwrap();
            std::fs::write(
                root.join("target/flaky-run-2.png"),
                vec![0x89, b'P', b'N', b'G', 0, 0, 0, 0],
            )
            .unwrap();
            std::fs::write(root.join("tests/retry.rs"), "fn a() {}\nfn b() {}\n").unwrap();
            Self { dir, root }
        }

        fn app(&self, vision: bool) -> App<'static> {
            // The temporary directory outlives the app through `self`.
            let _ = &self.dir;
            let mut app = test_app_with(vec![account()]);
            app.options.workspace = self.root.clone();
            app.client = Some(Client::detached_with_vision("local/default", vision));
            app.status.clear();
            app
        }
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn control(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), CONTROL)
    }

    fn render(app: &mut App<'_>, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| view::draw(frame, app, &mut crate::terminal::links::Links::default()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn rows_with<'a>(rows: &'a [String], needle: &str) -> Vec<&'a str> {
        rows.iter()
            .filter(|row| row.contains(needle))
            .map(String::as_str)
            .collect()
    }

    /// The style of the first cell whose symbol starts `needle` in a rendered row.
    fn style_at(
        app: &mut App<'_>,
        width: u16,
        height: u16,
        needle: &str,
    ) -> Option<ratatui::style::Style> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| view::draw(frame, app, &mut crate::terminal::links::Links::default()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        for y in 0..height {
            let row: Vec<(u16, &str)> = (0..width).map(|x| (x, buffer[(x, y)].symbol())).collect();
            let text: String = row.iter().map(|(_, symbol)| *symbol).collect();
            if let Some(column) = text.find(needle) {
                let x = row[column].0;
                return Some(buffer[(x, y)].style());
            }
        }
        None
    }

    #[tokio::test]
    async fn the_tray_numbers_images_and_files_and_the_footer_names_the_way_in() {
        let space = Workspace::new();
        let mut app = space.app(true);
        assert!(app.add_attachment("target/flaky-run.png"));
        assert!(app.add_attachment("src/retry.rs"));
        assert!(app.add_attachment("tests/retry.rs"));
        // An image attached while typing leaves its mark at the caret; files follow the text.
        assert_eq!(app.composer.text(), "[image 1]");
        assert_eq!(app.tray.items.len(), 3);
        assert!(app.has_attachments());
        app.composer
            .replace("Here is the run [image 1]. Why does attempt 2 fire?");
        let rows = render(&mut app, 120, 12);
        let tray = rows_with(&rows, "flaky-run.png");
        assert_eq!(tray.len(), 1, "{rows:?}");
        let tray = tray[0];
        assert!(
            tray.starts_with(
                "1 ▣ flaky-run.png  8 B   2 ▤ src/retry.rs  3 lines   3 ▤ tests/retry.rs  2 lines"
            ),
            "{tray}"
        );
        assert!(tray.ends_with("↑ manage"), "{tray}");
        // The footer says ↑ attachments while the tray holds anything.
        let footer = rows.last().unwrap();
        assert!(
            footer.contains("⏎ send   ↑ attachments   @ file   /attach image"),
            "{footer}"
        );
        // The mark is amber; the rest of the draft is not.
        let mark = style_at(&mut app, 120, 12, IMAGE_MARK).unwrap();
        let amber = surface::accent_plain();
        assert_eq!(mark.fg, amber.fg);
        assert_eq!(
            style_at(&mut app, 120, 12, "Here is").unwrap().fg,
            surface::foreground().fg
        );
        // Adding the same image again is refused, and so is an image that
        // does not exist.
        assert!(!app.add_attachment("target/flaky-run.png"));
        assert!(!app.add_attachment("../missing.png"));
    }

    #[tokio::test]
    async fn a_screenshot_dropped_from_outside_the_workspace_attaches_with_a_mark() {
        let space = Workspace::new();
        let downloads = tempfile::tempdir().unwrap();
        let shot = downloads
            .path()
            .canonicalize()
            .unwrap()
            .join("08 · Add a machine · connect yours (before 03).png");
        std::fs::write(&shot, [0x89, b'P', b'N', b'G']).unwrap();
        let mut app = space.app(true);
        app.composer.replace("See ");
        // Terminals drop a path plain, quoted with a trailing space, or as an
        // address; each attaches, and the draft holds the mark, not the path.
        for paste in [
            shot.display().to_string(),
            format!("'{}' ", shot.display()),
            url::Url::from_file_path(&shot).unwrap().to_string(),
        ] {
            app.tray.items.clear();
            app.composer.replace("See ");
            assert!(app.paste_attachment(&paste), "{paste}");
            assert_eq!(app.composer.text(), "See [image 1]");
            assert_eq!(app.tray.items.len(), 1);
        }
        // An image outside the workspace goes with its bytes.
        let block = app.tray.items[0].image().unwrap().block().unwrap();
        assert_eq!(block["type"], "image");
        assert_eq!(block["mimeType"], "image/png");
        assert_eq!(block["data"], "iVBORw==");
        // Two dropped files at once: the image marks, the workspace file follows.
        app.tray.items.clear();
        app.composer.replace("");
        let file = space.root.join("src/retry.rs");
        assert!(app.paste_attachment(&format!("'{}' '{}'", shot.display(), file.display())));
        assert_eq!(app.tray.items.len(), 2);
        // Ordinary text, and a file outside the workspace that is no image,
        // stay text.
        assert!(!app.paste_attachment("look at the retry loop"));
        let notes = downloads.path().join("notes.txt");
        std::fs::write(&notes, "x").unwrap();
        assert!(!app.paste_attachment(&notes.display().to_string()));
    }

    #[tokio::test]
    async fn up_from_the_first_line_enters_the_tray_and_backspace_removes_the_mark_with_its_image()
    {
        let space = Workspace::new();
        let mut app = space.app(true);
        app.add_attachment("target/flaky-run.png");
        app.add_attachment("src/retry.rs");
        app.add_attachment("tests/retry.rs");
        app.composer.replace("Here is the run [image 1]. Why?");
        // ↑ from the draft's first line moves into the tray; the draft dims and the
        // chosen mark is underlined, with the path at the right edge.
        app.key(press(KeyCode::Up)).await.unwrap();
        assert_eq!(app.tray_focus.map(|focus| focus.selected), Some(0));
        let rows = render(&mut app, 120, 10);
        let tray = rows_with(&rows, "flaky-run.png")[0];
        assert!(tray.ends_with("target/flaky-run.png"), "{tray}");
        let footer = rows.last().unwrap();
        assert!(
            footer.contains("←→ choose   ⌫ remove   ⏎ preview   ↓ esc back to the draft"),
            "{footer}"
        );
        let mark = style_at(&mut app, 120, 10, IMAGE_MARK).unwrap();
        assert!(
            mark.add_modifier
                .contains(ratatui::style::Modifier::UNDERLINED)
        );
        assert!(
            render(&mut app, 120, 10)
                .iter()
                .any(|row| row.contains("Here is"))
        );
        let draft_cell = style_at(&mut app, 120, 10, "Here is").unwrap();
        assert!(
            draft_cell.fg != surface::foreground().fg,
            "the draft is dimmed: {draft_cell:?}"
        );

        // ←→ choose; ↓ or esc goes back to the draft.
        app.key(press(KeyCode::Right)).await.unwrap();
        assert_eq!(app.tray_focus.map(|focus| focus.selected), Some(1));
        app.key(press(KeyCode::Left)).await.unwrap();
        app.key(press(KeyCode::Left)).await.unwrap();
        assert_eq!(app.tray_focus.map(|focus| focus.selected), Some(0));
        app.key(press(KeyCode::Esc)).await.unwrap();
        assert!(app.tray_focus.is_none());
        assert_eq!(
            style_at(&mut app, 120, 10, "Here is").unwrap().add_modifier,
            ratatui::style::Modifier::empty()
        );

        // ⌫ removes the image and its mark together, and the rest renumber.
        app.key(press(KeyCode::Up)).await.unwrap();
        app.key(press(KeyCode::Backspace)).await.unwrap();
        assert_eq!(app.composer.text(), "Here is the run. Why?");
        assert_eq!(app.tray.items.len(), 2);
        assert_eq!(app.tray_focus.map(|focus| focus.selected), Some(0));
        assert_eq!(app.tray.items[0].name(), "src/retry.rs");
        let flash = app.flash.as_ref().unwrap().text.clone();
        assert!(
            flash.starts_with("Removed flaky-run.png and its mark in the draft"),
            "{flash}"
        );
        assert!(flash.ends_with("^Z put back"), "{flash}");
        // Clearing several is ⌫ ⌫ ⌫: focus stays on the next one.
        app.key(press(KeyCode::Backspace)).await.unwrap();
        app.key(press(KeyCode::Backspace)).await.unwrap();
        assert!(app.tray.items.is_empty());
        assert!(app.tray_focus.is_none());

        // ^Z puts the last removal back, in place: the attachment, and its mark
        // through the draft's own undo. The board promises one level, until the
        // draft is sent.
        app.key(control('_')).await.unwrap();
        assert_eq!(app.tray.items.len(), 1);
        assert_eq!(app.tray.items[0].name(), "tests/retry.rs");
    }

    #[tokio::test]
    async fn undo_in_the_draft_puts_the_attachment_back_once_its_edit_is_next() {
        let space = Workspace::new();
        let mut app = space.app(true);
        app.add_attachment("target/flaky-run.png");
        app.add_attachment("src/retry.rs");
        app.composer.replace("Here is the run [image 1]. Why?");
        app.remove_attachment(0);
        assert_eq!(app.composer.text(), "Here is the run. Why?");
        assert_eq!(app.tray.items.len(), 1);
        // Typing after a removal is undone first; the removal comes back after it.
        app.key(press(KeyCode::Char('!'))).await.unwrap();
        app.composer.finish_paste();
        assert_eq!(app.composer.text(), "Here is the run. Why?!");
        app.key(control('_')).await.unwrap();
        assert_eq!(app.composer.text(), "Here is the run. Why?");
        assert_eq!(
            app.tray.items.len(),
            1,
            "the typed edit was undone, not the removal"
        );
        app.key(control('_')).await.unwrap();
        assert_eq!(app.composer.text(), "Here is the run [image 1]. Why?");
        assert_eq!(app.tray.items.len(), 2);
        assert!(matches!(app.tray.items[0], Attachment::Image(_)));
        // Two images: removing the first renumbers the second's mark.
        app.composer.key(press(KeyCode::End), false);
        app.add_attachment("target/flaky-run-2.png");
        assert!(
            app.composer.text().ends_with("[image 3]"),
            "{}",
            app.composer.text()
        );
        app.remove_attachment(0);
        // The first image's mark leaves with it; the second image keeps its own
        // mark, renumbered to the place it now holds.
        assert_eq!(app.composer.text(), "Here is the run. Why? [image 2]");
        assert!(matches!(&app.tray.items[0], Attachment::File(_)));
        assert!(
            matches!(&app.tray.items[1], Attachment::Image(image) if image.name == "flaky-run-2.png")
        );
        let parts = super::attachments::prompt_parts(app.composer.text(), &app.tray).unwrap();
        assert!(
            matches!(&parts[..], [PromptPart::Text(_), PromptPart::Image(image), ..] if image.name == "flaky-run-2.png")
        );
    }

    #[tokio::test]
    async fn backspace_over_a_mark_in_the_draft_deletes_the_mark_and_keeps_the_image() {
        let space = Workspace::new();
        let mut app = space.app(true);
        app.composer.replace("Here is the run ");
        app.add_attachment("target/flaky-run.png");
        app.add_attachment("src/retry.rs");
        assert_eq!(app.composer.text(), "Here is the run [image 1]");
        app.key(press(KeyCode::End)).await.unwrap();
        // The caret sits after the mark; ⌫ takes the whole mark as one unit.
        app.key(press(KeyCode::Backspace)).await.unwrap();
        assert_eq!(app.composer.text(), "Here is the run ");
        assert_eq!(app.tray.items.len(), 2, "the image stays in the tray");
        // The image now goes after the text, and the send is not blocked by it.
        assert!(app.blocked_attachments().is_empty());
        let parts = super::attachments::prompt_parts(app.composer.text(), &app.tray).unwrap();
        assert!(matches!(
            &parts[..],
            [PromptPart::Text(_), PromptPart::Image(_)]
        ));
    }

    #[tokio::test]
    async fn the_attach_panel_lists_images_and_files_with_where_they_go_and_adds_a_path() {
        let space = Workspace::new();
        let mut app = space.app(true);
        app.add_attachment("target/flaky-run.png");
        app.composer.replace("Here is the run [image 1]. Why?");
        app.add_attachment("src/retry.rs");
        app.run_command(super::super::BuiltIn::Attach, "")
            .await
            .unwrap();
        assert!(matches!(app.panel, Panel::Attach(_)));
        let rows = render(&mut app, 120, 14);
        let title = rows_with(&rows, "Attachments")[0];
        assert!(
            title.ends_with("2 in this draft · type a path to add"),
            "{title}"
        );
        let selected = rows_with(&rows, "flaky-run.png")
            .first()
            .map(|row| row.to_string())
            .unwrap_or_else(|| panic!("{rows:?}"));
        assert!(selected.contains("1 ▣ flaky-run.png"), "{selected}");
        assert!(selected.contains("target/flaky-run.png"), "{selected}");
        assert!(selected.ends_with("marked in the draft"), "{selected}");
        let file = rows_with(&rows, "src/retry.rs")[0].to_owned();
        assert!(file.contains("2 ▤ src/retry.rs"), "{file}");
        assert!(file.contains("3 lines"), "{file}");
        assert!(file.ends_with("after the text"), "{file}");
        let footer = rows.last().unwrap();
        assert!(
            footer.contains("↑↓ move   ⏎ add   ⌫ remove   ^Z put back   esc close"),
            "{footer}"
        );
        assert!(
            rows_with(&rows, "checked again on send").len() == 1,
            "{rows:?}"
        );

        // Type a path and add it: ⇥ completes it from the workspace first.
        let Panel::Attach(panel) = &mut app.panel else {
            panic!("panel")
        };
        panel.input.paste("tests/re");
        let Panel::Attach(panel) = &app.panel else {
            panic!("panel")
        };
        // The rest of the one matching path is offered as a ghost while typing.
        assert_eq!(panel.completion.as_deref(), None);
        app.key(press(KeyCode::Char('t'))).await.unwrap();
        let Panel::Attach(panel) = &app.panel else {
            panic!("panel")
        };
        assert_eq!(panel.completion.as_deref(), Some("tests/retry.rs"));
        assert_eq!(panel.input.draft(), "tests/ret");
        let rows = render(&mut app, 120, 14);
        let add = rows_with(&rows, "Add  tests/ret")[0].to_owned();
        assert!(add.contains("ry.rs"), "{add}");
        assert!(add.ends_with("⇥ complete"), "{add}");
        // ⇥ completes it.
        app.key(press(KeyCode::Tab)).await.unwrap();
        let Panel::Attach(panel) = &app.panel else {
            panic!("panel")
        };
        assert_eq!(panel.input.draft(), "tests/retry.rs");
        app.key(press(KeyCode::Enter)).await.unwrap();
        assert!(matches!(app.panel, Panel::Compose));
        assert_eq!(app.tray.items.len(), 3);
        assert_eq!(app.tray.items[2].name(), "tests/retry.rs");

        // ⌫ in the panel removes the chosen row and keeps the choice on the next one.
        app.run_command(super::super::BuiltIn::Attach, "")
            .await
            .unwrap();
        app.key(press(KeyCode::Down)).await.unwrap();
        app.key(press(KeyCode::Down)).await.unwrap();
        app.key(press(KeyCode::Delete)).await.unwrap();
        assert_eq!(app.tray.items.len(), 2);
        let Panel::Attach(panel) = &app.panel else {
            panic!("panel")
        };
        assert_eq!(
            panel.picker.selected, 1,
            "the last row is chosen when the removed one was last"
        );
        assert_eq!(app.tray.items[1].name(), "src/retry.rs");
        app.key(press(KeyCode::Esc)).await.unwrap();
        assert!(matches!(app.panel, Panel::Compose));
        assert_eq!(app.tray.items[0].name(), "flaky-run.png");
        assert_eq!(app.tray.items[1].name(), "src/retry.rs");
    }

    #[tokio::test]
    async fn a_send_is_blocked_when_the_model_reads_text_only_or_a_file_is_gone() {
        let space = Workspace::new();
        let mut app = space.app(false);
        app.add_attachment("target/flaky-run.png");
        app.add_attachment("src/retry.rs");
        assert_eq!(app.composer.text(), "[image 1]");
        app.composer.replace("Here is the run [image 1]. Why?");
        let blocked = app.blocked_attachments();
        assert_eq!(blocked.len(), 1);
        let rows = render(&mut app, 120, 10);
        let tray = rows_with(&rows, "flaky-run.png")[0];
        assert!(
            tray.contains("1 ▣ flaky-run.png  model reads text only"),
            "{tray}"
        );
        assert!(tray.contains("2 ▤ src/retry.rs  3 lines"), "{tray}");
        // Before a send the footer warns; it says nothing was sent only once
        // a send is refused.
        let footer = rows.last().unwrap();
        assert!(footer.contains("× 1 attachment can’t go"), "{footer}");
        assert!(!footer.contains("Nothing sent"), "{footer}");
        app.key(press(KeyCode::Enter)).await.unwrap();
        assert_eq!(app.composer.text(), "Here is the run [image 1]. Why?");
        let rows = render(&mut app, 120, 10);
        let footer = rows.last().unwrap();
        assert!(
            footer.contains("× Nothing sent: 1 attachment can’t go"),
            "{footer}"
        );
        assert!(
            footer.contains("/model one that reads images   ↑ remove them"),
            "{footer}"
        );
        let mark = style_at(&mut app, 120, 10, IMAGE_MARK).unwrap();
        assert_eq!(mark.fg, surface::fault().fg);
        // The chosen blocked chip sits on the fault tint.
        app.key(press(KeyCode::Up)).await.unwrap();
        let chip = style_at(&mut app, 120, 10, "flaky-run.png").unwrap();
        assert_eq!(chip.bg, Some(Color::Rgb(0x38, 0x19, 0x16)));

        // ⏎ sends nothing and keeps the draft as it was: the check comes before any
        // request, so nothing reaches the transport and the transcript stays empty.
        app.key(press(KeyCode::Esc)).await.unwrap();
        let draft = super::super::followups::PromptDraft {
            text: app.composer.take_text(),
            tray: std::mem::take(&mut app.tray),
        };
        assert_eq!(draft.tray.items.len(), 2, "the tray travels with the draft");
        assert!(!app.accepts_images(), "text-only model");
        let (draft, error) = app
            .send_prompt(draft, super::super::PromptSource::Composer)
            .await
            .unwrap_err();
        assert!(
            error.is::<super::super::BlockedSend>(),
            "{error} {:?}",
            error.root_cause()
        );
        assert_eq!(error.to_string(), "Nothing sent: 1 attachment can’t go");
        assert!(app.request.is_none());
        assert!(app.transcript.is_empty());
        assert!(app.notice.is_none());
        // ⏎ on the restored draft does the same, and leaves the tray.
        app.composer.replace("Here is the run [image 1]. Why?");
        app.tray = draft.tray;
        app.key(press(KeyCode::Enter)).await.unwrap();
        assert!(app.request.is_none());
        assert!(
            app.notice.is_none(),
            "a blocked send is said in the footer, not the transcript"
        );
        assert!(app.transcript.is_empty());
        assert_eq!(app.composer.text(), "Here is the run [image 1]. Why?");
        assert_eq!(app.tray.items.len(), 2);

        // With a model that reads images, a file that has gone blocks the send the same way.
        let mut app = space.app(true);
        app.add_attachment("target/flaky-run.png");
        app.composer.replace("Here is the run [image 1]. Why?");
        app.attach_file(super::attachments::FileMention::new(&space.root, "src/retry.rs").unwrap());
        std::fs::remove_file(space.root.join("src/retry.rs")).unwrap();
        let retry = super::attachments::FileMention::new(&space.root, "src/retry.rs");
        assert!(retry.is_err(), "a gone file cannot be attached");
        let rows = render(&mut app, 120, 10);
        let tray = rows_with(&rows, "src/retry.rs")[0];
        assert!(tray.contains("2 ▤ src/retry.rs  gone"), "{tray}");
        assert!(rows.last().unwrap().contains("× 1 attachment can’t go"));
    }

    #[tokio::test]
    async fn a_mark_for_an_image_that_is_not_in_the_tray_blocks_the_send() {
        let space = Workspace::new();
        let mut app = space.app(true);
        app.composer.replace("See [image 3] here");
        assert!(super::attachments::dangling_mark(&app.tray.items, app.composer.text()).is_some());
        let draft = super::super::followups::PromptDraft {
            text: app.composer.take_text(),
            tray: std::mem::take(&mut app.tray),
        };
        let result = app
            .send_prompt(draft, super::super::PromptSource::Composer)
            .await;
        let (_, error) = result.unwrap_err();
        assert!(error.to_string().contains("[image 3]"), "{error}");
        assert!(app.request.is_none());
    }

    #[tokio::test]
    async fn a_sent_message_keeps_its_attachments_and_the_prompt_carries_them_in_order() {
        let space = Workspace::new();
        let mut app = space.app(true);
        app.add_attachment("target/flaky-run.png");
        app.composer.replace("Here is the run [image 1]. Why?");
        app.attach_file(super::attachments::FileMention::new(&space.root, "src/retry.rs").unwrap());
        let draft = super::super::followups::PromptDraft {
            text: app.composer.take_text(),
            tray: std::mem::take(&mut app.tray),
        };
        // A detached client cannot answer, so the send fails after the checks; the
        // parts it would have sent can still be laid out.
        let parts = super::attachments::prompt_parts(&draft.text, &draft.tray).unwrap();
        assert!(matches!(
            &parts[..],
            [
                PromptPart::Text("Here is the run "),
                PromptPart::Image(_),
                PromptPart::Text(". Why?")
            ]
        ));
        assert_eq!(
            super::super::attachment_names(&draft),
            ["flaky-run.png", "src/retry.rs"]
        );

        app.transcript.submit_with(
            "Here is the run [image 1]. Why?",
            &super::super::attachment_names(&draft),
        );
        let rows = app.transcript.viewport(80, false).lines.clone();
        let text: Vec<String> = rows.iter().map(|row| row.to_string()).collect();
        let text: Vec<String> = text.iter().map(|row| row.trim_end().to_owned()).collect();
        let attachments = rows_with(&text, "▣ flaky-run.png");
        assert_eq!(attachments, ["  ▣ flaky-run.png   ▤ src/retry.rs"]);
        assert!(
            text.iter()
                .any(|row| row.contains("Here is the run [image 1]. Why?"))
        );

        // The wire blocks keep the text first, images where marked, and files after.
        let blocks: Vec<_> = parts
            .iter()
            .map(PromptPart::block)
            .chain(
                draft
                    .tray
                    .items
                    .iter()
                    .filter(|a| matches!(a, Attachment::File(_)))
                    .map(Attachment::block),
            )
            .collect::<anyhow::Result<_>>()
            .unwrap();
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[1]["type"], "resource_link");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert_eq!(blocks[2]["type"], "text");
        assert_eq!(blocks[3]["name"], "src/retry.rs");
        assert!(blocks[3].get("mimeType").is_none());
    }
}
