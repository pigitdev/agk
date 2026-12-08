use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::Frame;

use crate::{bindings::Action, text::safe_text};

use super::{
    commands::{BuiltIn, edit_line, paste_line},
    view::message,
};

#[derive(Default)]
pub(super) struct TextPanel {
    draft: String,
}

pub(super) enum Input {
    Close,
    Submit(String),
    None,
}

impl TextPanel {
    pub fn with_text(draft: String) -> Self {
        Self { draft }
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    pub fn key(&mut self, event: KeyEvent) -> Input {
        match event.code {
            KeyCode::Esc => Input::Close,
            KeyCode::Enter
                if event.kind == KeyEventKind::Press && !self.draft.trim().is_empty() =>
            {
                Input::Submit(self.draft.trim().to_owned())
            }
            _ if Action::KillStart.matches(event) => {
                self.draft.clear();
                Input::None
            }
            _ => {
                edit_line(&mut self.draft, event);
                Input::None
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        paste_line(&mut self.draft, text);
    }

    pub fn render_session_id(&self, frame: &mut Frame<'_>) {
        let text = format!("Session ID\n\n› {}", safe_text(&self.draft));
        message(frame, "Resume session", &text, "Enter Open · Esc Cancel", 7);
    }
}

pub(super) struct TextCommand {
    pub command: BuiltIn,
    pub input: TextPanel,
}

impl TextCommand {
    pub fn new(command: BuiltIn, draft: String) -> Self {
        Self {
            command,
            input: TextPanel { draft },
        }
    }

    pub fn render(&self, frame: &mut Frame<'_>) {
        let title = match self.command {
            BuiltIn::Export => "Export Markdown to a workspace file",
            BuiltIn::Mention => "Mention a workspace file",
            _ => "Rename session",
        };
        message(
            frame,
            title,
            &format!("› {}", safe_text(&self.input.draft)),
            "Enter Confirm · Ctrl+U Clear · Esc Cancel",
            6,
        );
    }
}
