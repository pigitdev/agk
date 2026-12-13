use super::{
    picker::{Input, Picker},
    view::{dialog, panel_at_bottom},
};
use ratatui::{Frame, widgets::ListItem};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};

use super::{App, BuiltIn, Notice, Panel, attachments::FileMention};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusField {
    Provider,
    Model,
    Effort,
    Permissions,
    Usage,
    Session,
    Workspace,
}

impl StatusField {
    pub(super) const ALL: [Self; 7] = [
        Self::Provider,
        Self::Model,
        Self::Effort,
        Self::Permissions,
        Self::Usage,
        Self::Session,
        Self::Workspace,
    ];
    pub(super) const DEFAULT: [Self; 5] = [
        Self::Provider,
        Self::Model,
        Self::Effort,
        Self::Permissions,
        Self::Usage,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Model => "model",
            Self::Effort => "effort",
            Self::Permissions => "permissions",
            Self::Usage => "usage",
            Self::Session => "session",
            Self::Workspace => "workspace",
        }
    }
}

pub type StatusLineStore<'a> = dyn Fn(&[StatusField]) -> Result<()> + 'a;

#[derive(Default)]
pub struct StatusLinePreferences<'a> {
    pub fields: Option<Vec<StatusField>>,
    pub save: Option<&'a StatusLineStore<'a>>,
}

impl App<'_> {
    pub(super) fn mention_file(&mut self, args: &str) {
        match args {
            "" => {
                self.panel = Panel::TextCommand(super::text_panel::TextCommand::new(
                    BuiltIn::Mention,
                    String::new(),
                ));
            }
            "--clear" => self.tray.items.retain(|attachment| attachment.image().is_some()),
            path => match FileMention::new(&self.options.workspace, path) {
                Ok(file) if self.tray.items.iter().any(|held| matches!(held, super::attachments::Attachment::File(existing) if existing == &file)) => {}
                Ok(file) => {
                    self.attach_file(file);
                }
                Err(error) => self.show_notice(Notice::error(&error.to_string())),
            },
        }
    }

    pub(super) fn configure_status_line(&mut self, args: &str) {
        if args.is_empty() {
            let mut enabled = self
                .status_line
                .fields
                .clone()
                .unwrap_or_else(|| StatusField::DEFAULT.to_vec());
            enabled.dedup();
            let mut fields = enabled
                .iter()
                .map(|&field| (field, true))
                .collect::<Vec<_>>();
            fields.extend(
                StatusField::ALL
                    .into_iter()
                    .filter(|field| !enabled.contains(field))
                    .map(|field| (field, false)),
            );
            self.panel = Panel::Statusline(StatusLinePanel {
                picker: super::Picker::default(),
                fields,
            });
            return;
        }
        let mut fields = Vec::new();
        if args != "--clear" {
            for name in args
                .split(|ch: char| ch.is_whitespace() || ch == ',')
                .filter(|name| !name.is_empty())
            {
                let Some(field) = StatusField::ALL
                    .into_iter()
                    .find(|field| field.name() == name)
                else {
                    self.show_notice(Notice::error(&format!("Unknown status line field: {name}")));
                    return;
                };
                if !fields.contains(&field) {
                    fields.push(field);
                }
            }
        }
        self.save_status_line(fields);
    }

    pub(super) fn save_status_line(&mut self, fields: Vec<StatusField>) {
        if let Some(save) = self.status_line.save
            && let Err(error) = save(&fields)
        {
            self.show_notice(Notice::error(&error.to_string()));
            return;
        }
        self.notice = None;
        self.status_line.fields = Some(fields);
    }

    pub(super) fn open_copy_menu(&mut self) {
        let Some(text) = self.transcript.latest_response() else {
            self.copy_text(None);
            return;
        };
        let mut items = vec![("Latest response".to_owned(), text.to_owned())];
        let mut code = None;
        for event in Parser::new(text) {
            match event {
                Event::Start(Tag::CodeBlock(_)) => code = Some(String::new()),
                Event::Text(text) if code.is_some() => {
                    if let Some(code) = &mut code {
                        code.push_str(&text);
                    }
                }
                Event::End(TagEnd::CodeBlock) => {
                    if let Some(code) = code.take() {
                        items.push((format!("Code block {}", items.len()), code));
                    }
                }
                _ => {}
            }
        }
        self.panel = Panel::Copy(super::CopyReply {
            picker: super::Picker::default(),
            items,
        });
    }

    pub(super) fn copy_text(&mut self, text: Option<&str>) {
        if let Some(text) = text {
            match crate::terminal::copy_transcript_selection(text) {
                Ok(()) => self.flash("Copied to clipboard"),
                Err(error) => self.show_notice(Notice::error(&error.to_string())),
            }
        } else {
            self.flash("No completed response to copy");
        }
    }

    pub(super) async fn session_command(&mut self, command: BuiltIn, args: &str) {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session first");
            return;
        };
        if args.is_empty() && matches!(command, BuiltIn::Export | BuiltIn::Rename) {
            let draft = if command == BuiltIn::Export {
                format!("agk-{}.md", client.session)
            } else {
                client.title.clone().unwrap_or_default()
            };
            self.panel = Panel::TextCommand(super::text_panel::TextCommand::new(command, draft));
            return;
        }
        let argument = (!args.is_empty()).then_some((
            if command == BuiltIn::Export {
                "path"
            } else {
                "title"
            },
            args,
        ));
        let result = client.session_action(&command.name()[1..], argument).await;
        match result {
            Ok(result) if command == BuiltIn::Fork => {
                if let Some(id) = result["sessionId"].as_str() {
                    self.open(self.active, Some(id), None).await;
                }
            }
            Ok(result) if command == BuiltIn::Rename => {
                client.title = result["title"].as_str().map(str::to_owned);
                self.notice = None;
            }
            Ok(result) => {
                self.notice = None;
                let path = result["path"].as_str().unwrap_or(args);
                self.flash(format!("Exported to {path}"));
            }
            Err(error) => self.show_notice(Notice::error(&error.to_string())),
        }
    }
}

pub(super) struct StatusLinePanel {
    picker: Picker,
    fields: Vec<(StatusField, bool)>,
}

pub(super) enum StatusLineAction {
    Close,
    Save(Vec<StatusField>),
    None,
}

impl StatusLinePanel {
    pub fn key(&mut self, event: KeyEvent) -> StatusLineAction {
        if event.modifiers == KeyModifiers::SHIFT
            && matches!(event.code, KeyCode::Up | KeyCode::Down)
        {
            let current = self.picker.selected;
            let next = if event.code == KeyCode::Up {
                current.saturating_sub(1)
            } else {
                (current + 1).min(self.fields.len().saturating_sub(1))
            };
            if current != next {
                self.fields.swap(current, next);
                self.picker.selected = next;
            }
            return StatusLineAction::None;
        }
        if event.code == KeyCode::Char(' ')
            && event.kind == KeyEventKind::Press
            && let Some((_, enabled)) = self.fields.get_mut(self.picker.selected)
        {
            *enabled = !*enabled;
            return StatusLineAction::None;
        }
        match self.picker.key(event, self.fields.len(), false) {
            Input::Close => StatusLineAction::Close,
            Input::Activate(_) => StatusLineAction::Save(
                self.fields
                    .iter()
                    .filter_map(|&(field, enabled)| enabled.then_some(field))
                    .collect(),
            ),
            _ => StatusLineAction::None,
        }
    }

    pub fn render(&self, frame: &mut Frame<'_>) {
        let area = panel_at_bottom(frame.area(), (self.fields.len() + 4) as u16);
        let inner = dialog(
            frame,
            area,
            "Status line",
            "↑↓ Move · Space Toggle · Shift+↑↓ Reorder · Enter Save · Esc Cancel",
        );
        let rows = self
            .fields
            .iter()
            .map(|(field, enabled)| {
                let mark = if *enabled { "[x]" } else { "[ ]" };
                ListItem::new(format!("{mark} {}", field.name()))
            })
            .collect();
        self.picker.render(frame, inner, rows);
    }
}
