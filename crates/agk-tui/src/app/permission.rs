use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use serde_json::Value;

use super::footer_hint::first_fitting_line;
use super::pointer::Pointer;
use crate::surface;
use crate::text::{
    lines::line_to_static, safe_text, width::display_width, wrapping::word_wrap_line,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    Allow,
    Deny,
    Cancel,
}

impl Decision {
    fn label(self) -> &'static str {
        match self {
            Self::Allow => "Allow once",
            Self::Deny => "Deny",
            Self::Cancel => "Cancel",
        }
    }
}

pub(super) struct Permission {
    pub id: Value,
    pub call: String,
    pub tool: String,
    reason: String,
    input: Value,
    allow: Option<String>,
    deny: Option<String>,
    selected: Decision,
    scroll: usize,
    max_scroll: usize,
    body: Rect,
    hits: Vec<(Rect, Decision)>,
    pointer: Pointer<Decision>,
}

impl Permission {
    pub fn from_frame(frame: &Value) -> Option<Self> {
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
        let deny = option("reject_once");
        let selected = if deny.is_some() {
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
            allow: option("allow_once"),
            deny,
            selected,
            scroll: 0,
            max_scroll: 0,
            body: Rect::ZERO,
            hits: Vec::new(),
            pointer: Pointer::default(),
        })
    }

    pub fn option(&self, decision: Decision) -> Option<String> {
        match decision {
            Decision::Allow => self.allow.clone(),
            Decision::Deny => self.deny.clone(),
            Decision::Cancel => None,
        }
    }

    fn choices(&self) -> [Option<Decision>; 2] {
        [
            Some(if self.deny.is_some() {
                Decision::Deny
            } else {
                Decision::Cancel
            }),
            self.allow.as_ref().map(|_| Decision::Allow),
        ]
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Decision> {
        if !key.modifiers.is_empty() {
            return None;
        }
        match key.code {
            KeyCode::Left | KeyCode::Up => self.selected = self.choices()[0]?,
            KeyCode::Right | KeyCode::Down => self.selected = self.choices()[1]?,
            KeyCode::PageUp => self.scroll(-(self.body.height.max(1) as isize)),
            KeyCode::PageDown => self.scroll(self.body.height.max(1) as isize),
            _ if key.kind != KeyEventKind::Press => {}
            KeyCode::Enter => return Some(self.selected),
            KeyCode::Char('y') if self.allow.is_some() => return Some(Decision::Allow),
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
            tool if tool.starts_with("mcp.") => "Approve MCP tool",
            "web.search" | "research.start" | "research.status" => "Approve provider request",
            tool if tool.starts_with("net.") => "Approve network access",
            tool if tool.starts_with("fs.") || tool.starts_with("patch.") => "Approve file access",
            _ => "Request permission",
        }
    }

    fn content(&self, workspace: &str, width: u16) -> Vec<Line<'static>> {
        let mut lines = invocation(&self.tool, &self.input, workspace);
        if !self.reason.is_empty() {
            lines.extend(
                self.reason
                    .lines()
                    .map(|line| Line::styled(line.to_owned(), surface::quiet())),
            );
        }
        lines
            .iter()
            .flat_map(|line| {
                word_wrap_line(line, usize::from(width.max(1)))
                    .iter()
                    .map(line_to_static)
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    pub fn height(&self, screen: Rect, workspace: &str, max: u16) -> u16 {
        let rows = self
            .content(workspace, screen.width.saturating_sub(4))
            .len();
        (rows + 3).clamp(4, 12).min(usize::from(max)) as u16
    }

    pub fn render(&mut self, frame: &mut Frame<'_>, area: Rect, workspace: &str, queue: usize) {
        self.hits.clear();
        self.body = Rect::ZERO;
        if area.is_empty() {
            return;
        }
        frame.render_widget(Block::default().style(surface::raised()), area);
        for y in area.y..area.bottom() {
            frame
                .buffer_mut()
                .set_span(area.x, y, &Span::styled("▏", surface::warning()), 1);
        }
        let x = area.x + 2;
        let width = area.width.saturating_sub(3);
        let hint = area.height >= 4;
        let action_y = area.bottom() - 1 - u16::from(hint);
        if area.height >= 2 {
            let summary = if queue > 1 && width >= 44 {
                format!("{}  ·  {queue} queued", self.title())
            } else {
                self.title().to_owned()
            };
            let title = surface::fit(&format!("△ {summary}"), usize::from(width));
            frame.render_widget(
                Paragraph::new(title).style(surface::warning()),
                Rect::new(x, area.y, width, 1),
            );
        }
        self.body = Rect::new(x, area.y + 1, width, action_y.saturating_sub(area.y + 1));
        let all = self.content(workspace, width);
        self.max_scroll = all.len().saturating_sub(usize::from(self.body.height));
        self.scroll = self.scroll.min(self.max_scroll);
        frame.render_widget(
            Paragraph::new(all.into_iter().skip(self.scroll).collect::<Vec<_>>()),
            self.body,
        );
        let mut button_x = x;
        for choice in self.choices().into_iter().flatten() {
            if width < 24 && choice != self.selected {
                continue;
            }
            let selected = choice == self.selected;
            let label = format!("{} {} ", if selected { "›" } else { " " }, choice.label());
            let button_width =
                display_width(&label).min(usize::from(area.right() - button_x)) as u16;
            let rect = Rect::new(button_x, action_y, button_width, 1);
            let style = if selected {
                surface::selected()
            } else if self.pointer.hovers(rect) {
                surface::activity_hover()
            } else {
                surface::raised()
            };
            frame.render_widget(Paragraph::new(label).style(style), rect);
            self.hits.push((rect, choice));
            button_x = (button_x + button_width + 1).min(area.right());
        }
        if hint {
            let rows = [
                "←→ Choose · Enter Confirm · Esc Cancel · PgUp/PgDn Details",
                "←→ Choose · Enter Confirm · Esc Cancel",
                "←→ Enter Esc",
            ];
            let hints = rows
                .into_iter()
                .map(|label| Line::styled(label, surface::quiet()));
            let line = first_fitting_line(hints, width);
            frame.render_widget(
                Paragraph::new(line),
                Rect::new(x, area.bottom() - 1, width, 1),
            );
        }
    }
}

fn invocation(tool: &str, input: &Value, workspace: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(argv) = input["command"].as_array() {
        let command = argv
            .iter()
            .map(|arg| {
                arg.as_str()
                    .filter(|text| {
                        !text.is_empty()
                            && text
                                .chars()
                                .all(|ch| ch.is_ascii_alphanumeric() || "-_/.:=@".contains(ch))
                    })
                    .map_or_else(|| arg.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(Line::raw(format!("$ {command}")));
        let cwd = input["cwd"].as_str().unwrap_or(workspace);
        lines.push(Line::styled(
            format!("Directory  {}", safe_text(cwd)),
            surface::quiet(),
        ));
        if input["shell"] == true {
            lines.push(Line::styled("Runs through the shell", surface::warning()));
        }
    } else if let Some(patch) = input["patch"].as_str() {
        lines.extend(
            patch
                .lines()
                .map(|line| Line::styled(safe_text(line), surface::diff_line(line))),
        );
        return lines;
    } else {
        lines.push(Line::styled(tool.to_owned(), surface::accent()));
    }
    if !input.is_null() {
        let mut rest = input.clone();
        if let Some(obj) = rest.as_object_mut()
            && input["command"].is_array()
        {
            obj.remove("command");
            obj.remove("cwd");
            obj.remove("shell");
        }
        if !rest.as_object().is_some_and(serde_json::Map::is_empty) {
            let json = serde_json::to_string_pretty(&rest).unwrap_or_else(|_| rest.to_string());
            lines.extend(json.lines().map(|line| Line::raw(safe_text(line))));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn approval_focus_is_reset_and_enter_cannot_grant_an_unoffered_option() {
        let make = |options| {
            json!({"id":"approval-1", "params":{"toolCall":{
            "toolCallId":"tool-1", "title":"process.run: commands ask",
            "rawInput":{"command":["cargo", "test -p agk-tui"], "cwd":"crates"}},"options":options}})
        };
        let mut dock = Permission::from_frame(&make(json!([
            {"kind":"allow_once", "optionId":"allow"}, {"kind":"reject_once", "optionId":"deny"}
        ])))
        .unwrap();
        assert!(matches!(
            dock.key(KeyCode::Enter.into()),
            Some(Decision::Deny)
        ));
        dock.key(KeyCode::Right.into());
        assert!(matches!(
            dock.key(KeyCode::Enter.into()),
            Some(Decision::Allow)
        ));
        assert!(
            dock.content("workspace", 70)[0]
                .to_string()
                .contains("\"test -p agk-tui\"")
        );
        let mut only =
            Permission::from_frame(&make(json!([{"kind":"reject_once", "optionId":"deny"}])))
                .unwrap();
        only.key(KeyCode::Right.into());
        assert!(only.key(KeyCode::Char('y').into()).is_none());
        assert!(matches!(
            only.key(KeyCode::Enter.into()),
            Some(Decision::Deny)
        ));
    }
}
