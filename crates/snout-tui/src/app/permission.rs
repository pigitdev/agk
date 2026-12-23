use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use serde_json::Value;

use super::pointer::Pointer;
use crate::surface;
use crate::text::{
    lines::line_to_static, safe_text, width::display_width, wrapping::word_wrap_line,
};
use crate::transcript::{
    diff::FileDiff,
    fields::{self, DOCK_FOLD, DOCK_VALUE_COLUMN},
};
use crate::ui::section::pad_between;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Allow,
    AllowAlways,
    Deny,
    /// Esc: answer the request as cancelled and stop the turn.
    Cancel,
}

impl Decision {
    fn key_label(self) -> &'static str {
        match self {
            Self::Allow => "y",
            Self::AllowAlways => "a",
            Self::Deny => "n",
            Self::Cancel => "esc",
        }
    }
}

/// Cells between two buttons.
const BUTTON_GAP: u16 = 2;

pub(super) struct Permission {
    pub id: Value,
    pub call: String,
    pub tool: String,
    reason: String,
    input: Value,
    changes: Vec<FileDiff>,
    preview_unavailable: bool,
    allow: Option<String>,
    allow_always: Option<String>,
    deny: Option<String>,
    selected: Decision,
    scroll: usize,
    max_scroll: usize,
    /// PgDn once unfolds every value; after that PgDn scrolls.
    unfolded: bool,
    body: Rect,
    hits: Vec<(Rect, Decision)>,
    pointer: Pointer<Decision>,
}

impl Permission {
    pub fn from_frame(frame: &Value, workspace: &Path) -> Option<Self> {
        let params = &frame["params"];
        let tool = &params["toolCall"];
        let option = |kind: &str| {
            params["options"]
                .as_array()?
                .iter()
                .find(|option| option["kind"] == kind)?["optionId"]
                .as_str()
                .map(str::to_owned)
        };
        let title = tool["title"].as_str().unwrap_or("Tool request");
        let (tool_name, reason) = title.split_once(": ").unwrap_or((title, ""));
        let allow = option("allow_once");
        let deny = option("reject_once");
        // The first button is selected, as drawn. Enter can only press an
        // option the request offers.
        let selected = if allow.is_some() {
            Decision::Allow
        } else if deny.is_some() {
            Decision::Deny
        } else {
            Decision::Cancel
        };
        Some(Self {
            id: frame
                .get("id")
                .filter(|id| id.is_number() || id.is_string())?
                .clone(),
            call: tool["toolCallId"].as_str()?.to_owned(),
            tool: safe_text(tool_name),
            reason: safe_text(reason),
            input: tool["rawInput"].clone(),
            changes: tool["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| FileDiff::from_acp(part, workspace))
                .take(snout_core::ToolFileChange::MAX_FILES)
                .collect(),
            preview_unavailable: tool["_meta"]["io.github.pigitdev.snout/previewUnavailable"]
                == true,
            allow,
            allow_always: option("allow_always"),
            deny,
            selected,
            scroll: 0,
            max_scroll: 0,
            unfolded: false,
            body: Rect::ZERO,
            hits: Vec::new(),
            pointer: Pointer::default(),
        })
    }

    pub fn option(&self, decision: Decision) -> Option<String> {
        match decision {
            Decision::Allow => self.allow.clone(),
            Decision::AllowAlways => self.allow_always.clone(),
            Decision::Deny => self.deny.clone(),
            Decision::Cancel => None,
        }
    }

    fn choices(&self) -> impl Iterator<Item = Decision> + '_ {
        [
            self.allow.as_ref().map(|_| Decision::Allow),
            self.allow_always.as_ref().map(|_| Decision::AllowAlways),
            self.deny.as_ref().map(|_| Decision::Deny),
            Some(Decision::Cancel),
        ]
        .into_iter()
        .flatten()
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Decision> {
        if !key.modifiers.is_empty() {
            return None;
        }
        match key.code {
            KeyCode::Left | KeyCode::Up | KeyCode::Right | KeyCode::Down => {
                let index = self.choices().position(|choice| choice == self.selected)?;
                let index = if matches!(key.code, KeyCode::Left | KeyCode::Up) {
                    index.saturating_sub(1)
                } else {
                    index + 1
                };
                let next = self.choices().nth(index);
                if let Some(next) = next {
                    self.selected = next;
                }
            }
            KeyCode::PageUp => self.scroll(-(self.body.height.max(1) as isize)),
            KeyCode::PageDown if !self.unfolded => self.unfolded = true,
            KeyCode::PageDown => self.scroll(self.body.height.max(1) as isize),
            _ if key.kind != KeyEventKind::Press => {}
            KeyCode::Enter => return Some(self.selected),
            KeyCode::Char('y') if self.allow.is_some() => return Some(Decision::Allow),
            KeyCode::Char('a') if self.allow_always.is_some() => {
                return Some(Decision::AllowAlways);
            }
            KeyCode::Char('n') if self.deny.is_some() => return Some(Decision::Deny),
            KeyCode::Esc => return Some(Decision::Cancel),
            _ => {}
        }
        None
    }

    fn scroll(&mut self, rows: isize) {
        self.scroll = self.scroll.saturating_add_signed(rows).min(self.max_scroll);
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Option<Decision> {
        if self.body.contains(Position::new(event.column, event.row)) {
            match event.kind {
                MouseEventKind::ScrollUp => self.scroll(-3),
                MouseEventKind::ScrollDown => self.scroll(3),
                _ => {}
            }
        }
        self.pointer.click(event, &self.hits)
    }

    pub fn reset_pointer(&mut self) {
        self.pointer.reset();
    }

    fn title(&self) -> &str {
        match self.tool.as_str() {
            "process.run" => "Approve command",
            "ship" if self.input["action"] == "push" => "Push and open for review",
            "ship" => "Approve commit",
            tool if tool.starts_with("mcp.") => "Approve MCP tool",
            "web.search" | "research.start" | "research.status" => "Approve provider request",
            tool if tool.starts_with("net.") => "Approve network access",
            tool if tool.starts_with("fs.") || tool.starts_with("patch.") => "Approve file access",
            _ => "Request permission",
        }
    }

    /// What a standing choice covers: the same action, arguments included,
    /// for the rest of the session. The button names it.
    fn scope(&self) -> &'static str {
        match self.tool.as_str() {
            "process.run" => "command",
            "fs.write" | "fs.append" | "fs.mkdir" => "change",
            tool if tool.starts_with("patch.") => "change",
            tool if tool.starts_with("mcp.") => "call",
            "web.search" | "research.start" | "research.status" => "request",
            tool if tool.starts_with("net.") => "request",
            _ => "action",
        }
    }

    fn label(&self, decision: Decision) -> String {
        match decision {
            Decision::Allow => "Allow once".to_owned(),
            Decision::AllowAlways => format!("Always for this {}", self.scope()),
            Decision::Deny => "Deny".to_owned(),
            Decision::Cancel => "Stop the turn".to_owned(),
        }
    }

    /// Cells a button takes. The selected one is a filled block,
    /// ` y  Allow once `; the others are a key chip and a label, ` a  Always…`.
    fn button_width(&self, decision: Decision) -> u16 {
        let text = display_width(decision.key_label()) + display_width(&self.label(decision));
        (text + if decision == self.selected { 4 } else { 3 }) as u16
    }

    fn content(&mut self, workspace: &str, width: u16) -> Vec<Line<'static>> {
        let mut lines = if self.changes.is_empty() {
            let width = usize::from(width.max(1));
            let fields = fields::tool_fields(&self.tool, &self.input, workspace);
            let mut lines = fields::subject_line(&fields, width);
            lines.extend(fields::field_lines(
                &fields.fields,
                width,
                2,
                DOCK_VALUE_COLUMN,
                (!self.unfolded).then_some(DOCK_FOLD),
                "",
            ));
            lines
        } else {
            Vec::new()
        };
        if self.preview_unavailable {
            lines.insert(
                0,
                Line::styled(
                    "Complete text diff unavailable for this request",
                    surface::warning(),
                ),
            );
        }
        if let Some(reason) = self.reason() {
            lines.push(Line::default());
            for (index, line) in reason.lines().enumerate() {
                let label = if index == 0 { "Why  " } else { "     " };
                lines.push(Line::from(vec![
                    Span::styled(label, surface::quiet()),
                    Span::styled(line.to_owned(), surface::foreground()),
                ]));
            }
        }
        let mut wrapped: Vec<_> = lines
            .iter()
            .flat_map(|line| {
                word_wrap_line(line, usize::from(width.max(1)))
                    .iter()
                    .map(line_to_static)
                    .collect::<Vec<_>>()
            })
            .collect();
        for diff in &mut self.changes {
            wrapped.extend(diff.lines(usize::from(width.max(1))).iter().cloned());
        }
        wrapped
    }

    /// Why approval is required, when the reason adds something the title
    /// does not already say. The policy's boilerplate, `tool \`fs.remove\`
    /// (write class) requires approval`, only repeats the tool's name.
    fn reason(&self) -> Option<&str> {
        let reason = self.reason.as_str();
        let boilerplate = format!("tool `{}` (", self.tool);
        let mcp = self
            .tool
            .strip_prefix("mcp.")
            .and_then(|rest| rest.split_once('.'));
        if reason.starts_with(&boilerplate) || reason.starts_with("has no policy spec") {
            return None;
        }
        if let Some((server, name)) = mcp
            && reason == format!("mcp tool `{name}` on server `{server}` requires approval")
        {
            return None;
        }
        if self.tool == "secret.request"
            && reason.starts_with("secret request `")
            && reason.ends_with("requires host approval")
        {
            return None;
        }
        (!reason.is_empty()).then_some(reason)
    }

    pub fn height(&mut self, screen: Rect, workspace: &str, max: u16) -> u16 {
        let width = screen.width.saturating_sub(3);
        let rows = self
            .content(workspace, screen.width.saturating_sub(4))
            .len();
        let actions = self
            .buttons(width)
            .last()
            .map_or(1, |(_, rect)| rect.bottom());
        (rows + 3 + usize::from(actions))
            .clamp(4, if self.unfolded { usize::from(max) } else { 13 })
            .min(usize::from(max)) as u16
    }

    fn buttons(&self, width: u16) -> Vec<(Decision, Rect)> {
        let mut x = 0;
        let mut y = 0;
        self.choices()
            .map(|choice| {
                let button = self.button_width(choice).min(width);
                if x > 0 && x + button > width {
                    y += 1;
                    x = 0;
                }
                let rect = Rect::new(x, y, button, 1);
                x = x.saturating_add(button + BUTTON_GAP);
                (choice, rect)
            })
            .collect()
    }

    pub fn render(&mut self, frame: &mut Frame<'_>, area: Rect, workspace: &str, queue: usize) {
        self.hits.clear();
        self.body = Rect::ZERO;
        if area.is_empty() {
            return;
        }
        frame.render_widget(Block::default().style(surface::raised()), area);
        // The amber rail marks the one panel that is waiting on the user.
        for y in area.y..area.bottom() {
            frame
                .buffer_mut()
                .set_span(area.x, y, &Span::styled("▎", surface::accent_plain()), 1);
        }
        let x = area.x + 2;
        let width = area.width.saturating_sub(4);
        let mut buttons = self.buttons(width);
        let mut action_rows = buttons.last().map_or(1, |(_, rect)| rect.bottom());
        if action_rows > area.height.saturating_sub(2).max(1) {
            let button = self.button_width(self.selected).min(width);
            buttons = vec![(self.selected, Rect::new(0, 0, button, 1))];
            action_rows = 1;
        }
        let bottom_gap = u16::from(area.height > action_rows + 3);
        let action_y = area.bottom() - action_rows - bottom_gap;
        if area.height >= 2 {
            let mut title = vec![Span::styled(
                surface::fit(self.title(), usize::from(width)),
                surface::accent(),
            )];
            if queue > 1 {
                pad_between(
                    &mut title,
                    vec![Span::styled(format!("1 of {queue}"), surface::quiet())],
                    width,
                );
            }
            frame.render_widget(
                Paragraph::new(Line::from(title)),
                Rect::new(x, area.y + u16::from(area.height > 4), width, 1),
            );
        }
        let top = area.y + 1 + 2 * u16::from(area.height > 4);
        self.body = Rect::new(
            x,
            top.min(action_y),
            width,
            action_y.saturating_sub(top + u16::from(area.height > action_rows + 3)),
        );
        let all = self.content(workspace, width);
        self.max_scroll = all.len().saturating_sub(usize::from(self.body.height));
        self.scroll = self.scroll.min(self.max_scroll);
        frame.render_widget(
            Paragraph::new(all.into_iter().skip(self.scroll).collect::<Vec<_>>()),
            self.body,
        );
        let palette = surface::palette();
        for (choice, rect) in buttons {
            let selected = choice == self.selected;
            let rect = Rect::new(x + rect.x, action_y + rect.y, rect.width, 1);
            let hovered = self.pointer.hovers(rect);
            let label = self.label(choice);
            let line = if !surface::color_enabled() {
                let marker = if selected { "›" } else { " " };
                Line::raw(format!("{marker}{} {label}", choice.key_label()))
            } else if selected {
                let style = Style::new()
                    .fg(surface::rgb(palette.background))
                    .bg(surface::rgb(palette.accent))
                    .add_modifier(Modifier::BOLD);
                Line::styled(format!(" {}  {label} ", choice.key_label()), style)
            } else {
                let key = Style::new()
                    .fg(surface::rgb(palette.foreground))
                    .bg(surface::rgb(palette.line))
                    .add_modifier(Modifier::BOLD);
                let text = if hovered {
                    surface::foreground().add_modifier(Modifier::UNDERLINED)
                } else if choice == Decision::Cancel {
                    surface::quiet()
                } else {
                    surface::foreground()
                };
                Line::from(vec![
                    Span::styled(format!(" {} ", choice.key_label()), key),
                    Span::styled(format!(" {label}"), text),
                ])
            };
            frame.render_widget(Paragraph::new(line), rect);
            self.hits.push((rect, choice));
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
    use serde_json::json;

    use super::*;

    #[test]
    fn the_dock_has_a_rail_a_title_the_command_and_key_buttons() {
        let frame = json!({"id":"approval-1", "params":{"toolCall":{
            "toolCallId":"tool-1", "title":"process.run: commands ask",
            "rawInput":{"command":["cargo", "test", "-p", "snout-oai"], "cwd":"crates", "shell": true}},
            "options":[{"kind":"allow_once", "optionId":"allow"},
                {"kind":"allow_always", "optionId":"always"},
                {"kind":"reject_once", "optionId":"deny"}]}});
        let mut dock = Permission::from_frame(&frame, Path::new("workspace")).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(90, 9)).unwrap();
        terminal
            .draw(|frame| dock.render(frame, frame.area(), "workspace", 2))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y: u16| {
            (0..90)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        assert!((0..9).all(|y| buffer[(0, y)].symbol() == "▎"));
        assert!(row(1).contains("Approve command"));
        assert!(row(1).ends_with("1 of 2"));
        assert!(row(3).contains("$ cargo test -p snout-oai"));
        // The directory and the shell note line up as fields under the command.
        assert!(row(4).contains("in      crates  ·  runs through the shell"));
        assert!(row(4).starts_with("▎   in"));
        // Allow once leads and is selected; "Always" names its scope.
        let buttons = row(7);
        assert_eq!(
            buttons.trim_start_matches(['▎', ' ']),
            "y  Allow once    a  Always for this command   n  Deny   esc  Stop the turn",
        );
        assert!(!(0..9).any(|y| row(y).contains("Always means")));
    }

    fn screen(
        dock: &mut Permission,
        width: u16,
        height: u16,
        queued: usize,
    ) -> (Buffer, Vec<String>) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| dock.render(frame, frame.area(), "workspace", queued))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rows = (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        (buffer, rows)
    }

    #[test]
    fn an_mcp_request_names_the_server_the_tool_what_it_does_and_the_route() {
        let frame = json!({"id":"approval-1", "params":{"toolCall":{
            "toolCallId":"tool-1",
            "title":"mcp.github.create_issue: mcp tool `create_issue` on server `github` requires approval",
            "rawInput":{"server":"github", "tool":"create_issue",
                "description":"Open an issue in a repository",
                "params_schema":{"type":"object", "properties":{"repo":{"type":"string"}}},
                "transport":"stdio: github-mcp (1 arg(s)) (cwd: repo)",
                "arguments":{"repo":"pigitdev/snout", "title":"Retry test is flaky under load",
                    "labels":["bug", "tests"],
                    "body":"The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early. Under load the jitter rounds to zero and the first retry fires before the mock server is listening."}}},
            "options":[{"kind":"allow_once", "optionId":"allow"},
                {"kind":"allow_always", "optionId":"always"},
                {"kind":"reject_once", "optionId":"deny"}]}});
        let mut dock = Permission::from_frame(&frame, Path::new("workspace")).unwrap();
        assert_eq!(dock.title(), "Approve MCP tool");
        // The policy's reason only repeated the title, so the dock leaves it out.
        assert_eq!(dock.reason(), None);
        let (buffer, screen) = screen(&mut dock, 110, 13, 1);
        assert!(screen[1].contains("Approve MCP tool"), "{screen:?}");
        let line = screen
            .iter()
            .position(|row| row.contains("github › create_issue   Open an issue in a repository"))
            .unwrap_or_else(|| panic!("{screen:?}"));
        // Only the tool name is bold on that line.
        let bold = |text: &str| {
            let start = screen[line]
                .split_once(text)
                .map_or(0, |(before, _)| display_width(before));
            (0..display_width(text)).all(|offset| {
                buffer[(
                    u16::try_from(start + offset).unwrap(),
                    u16::try_from(line).unwrap(),
                )]
                    .style()
                    .add_modifier
                    .contains(Modifier::BOLD)
            })
        };
        assert!(bold("create_issue"));
        assert!(!bold("github › "));
        assert!(!bold("Open an issue"));
        assert!(
            screen
                .iter()
                .any(|row| row.contains("repo    pigitdev/snout")),
            "{screen:?}"
        );
        assert!(
            screen.iter().any(|row| row.contains("labels  bug, tests")),
            "{screen:?}"
        );
        assert!(
            screen
                .iter()
                .any(|row| row.contains("via     stdio  ·  github-mcp  ·  1 arg  ·  in repo")),
            "{screen:?}"
        );
        // No braces, quotes or schema reach the dock, and the body folds.
        assert!(
            screen
                .iter()
                .all(|row| !row.contains('{') && !row.contains('"') && !row.contains("params")),
            "{screen:?}"
        );
        assert!(
            screen
                .iter()
                .any(|row| row.contains("… ") && row.contains("more line")),
            "{screen:?}"
        );
        // Button row: board 02's order is kept.
        assert!(
            screen[11].contains(
                "y  Allow once    a  Always for this call   n  Deny   esc  Stop the turn"
            ),
            "{screen:?}"
        );
    }

    #[test]
    fn pgdn_unfolds_every_value_and_lets_the_dock_grow_before_it_scrolls() {
        let frame = json!({"id":"approval-1", "params":{"toolCall":{
            "toolCallId":"tool-1", "title":"mcp.notes.append: mcp tool `append` on server `notes` requires approval",
            "rawInput":{"server":"notes", "tool":"append", "transport":"stdio: notes (cwd: repo)",
                "arguments":{"body":"one\ntwo\nthree\nfour\nfive\nsix\nseven"}}},
            "options":[{"kind":"allow_once", "optionId":"allow"}, {"kind":"reject_once", "optionId":"deny"}]}});
        let mut dock = Permission::from_frame(&frame, Path::new("workspace")).unwrap();
        let text = |dock: &mut Permission| {
            dock.content("workspace", 80)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        let folded = text(&mut dock);
        assert!(
            folded.iter().any(|row| row.contains("… 5 more lines")),
            "{folded:?}"
        );
        assert!(
            folded.iter().all(|row| !row.contains("seven")),
            "{folded:?}"
        );
        let short = dock.height(Rect::new(0, 0, 80, 40), "workspace", 30);
        assert!(short <= 13);
        // The first PgDn unfolds; the dock may now grow to the screen.
        assert_eq!(dock.key(KeyCode::PageDown.into()), None);
        let unfolded = text(&mut dock);
        assert!(
            unfolded.iter().any(|row| row.contains("seven")),
            "{unfolded:?}"
        );
        assert!(
            unfolded.iter().all(|row| !row.contains("more lines")),
            "{unfolded:?}"
        );
        let tall = dock.height(Rect::new(0, 0, 80, 40), "workspace", 30);
        assert!(tall > short, "{tall} vs {short}");
        assert!(tall <= 30);
        // After that, PgDn scrolls instead.
        dock.body = Rect::new(0, 0, 80, 3);
        dock.max_scroll = 4;
        dock.key(KeyCode::PageDown.into());
        assert_eq!(dock.scroll, 3);
    }

    #[test]
    fn a_reason_that_adds_something_still_shows() {
        let make = |title: &str| {
            json!({"id":"approval-1", "params":{"toolCall":{
                "toolCallId":"tool-1", "title": title, "rawInput":{"path":"src/main.rs", "content":"x"},
                "options":[{"kind":"allow_once", "optionId":"allow"}, {"kind":"reject_once", "optionId":"deny"}]}}})
        };
        let mut boilerplate = Permission::from_frame(
            &make("fs.write: tool `fs.write` (write class) requires approval"),
            Path::new("workspace"),
        )
        .unwrap();
        assert_eq!(boilerplate.reason(), None);
        let text: Vec<_> = boilerplate
            .content("workspace", 80)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(text.iter().all(|row| !row.contains("Why")), "{text:?}");
        // Field names come from the arguments, with underscores read as spaces.
        assert!(
            text.iter().any(|row| row.contains("Write  src/main.rs")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|row| row.contains("  content  x")),
            "{text:?}"
        );
        let mut scoped = Permission::from_frame(
            &make("fs.write: fs.write to project scope requires approval"),
            Path::new("workspace"),
        )
        .unwrap();
        assert_eq!(
            scoped.reason(),
            Some("fs.write to project scope requires approval")
        );
        assert!(
            scoped
                .content("workspace", 80)
                .iter()
                .any(|line| line.to_string().contains("Why  fs.write to project scope"))
        );
    }

    #[test]
    fn enter_presses_the_first_offered_button_and_never_an_unoffered_one() {
        let make = |options| {
            json!({"id":"approval-1", "params":{"toolCall":{
            "toolCallId":"tool-1", "title":"process.run: commands ask",
            "rawInput":{"command":["cargo", "test -p snout-tui"], "cwd":"crates"}},"options":options}})
        };
        let mut dock = Permission::from_frame(
            &make(json!([
                {"kind":"allow_once", "optionId":"allow"}, {"kind":"reject_once", "optionId":"deny"}
            ])),
            Path::new("workspace"),
        )
        .unwrap();
        assert_eq!(dock.key(KeyCode::Enter.into()), Some(Decision::Allow));
        dock.key(KeyCode::Right.into());
        assert_eq!(dock.key(KeyCode::Enter.into()), Some(Decision::Deny));
        assert_eq!(dock.key(KeyCode::Char('d').into()), None);
        assert_eq!(dock.key(KeyCode::Esc.into()), Some(Decision::Cancel));
        assert!(
            dock.content("workspace", 70)[0]
                .to_string()
                .contains("\"test -p snout-tui\"")
        );
        let mut only = Permission::from_frame(
            &make(json!([{"kind":"reject_once", "optionId":"deny"}])),
            Path::new("workspace"),
        )
        .unwrap();
        only.key(KeyCode::Right.into());
        assert!(only.key(KeyCode::Char('y').into()).is_none());
        assert!(matches!(
            only.key(KeyCode::Enter.into()),
            Some(Decision::Cancel)
        ));
    }
}
