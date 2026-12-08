use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph},
};

use crate::surface;

use super::commands::{edit_line, paste_line};

#[derive(Default)]
pub(super) struct Picker {
    pub query: String,
    pub selected: usize,
}

pub(super) enum Input {
    Close,
    Activate(usize),
    Changed,
    Ignored,
}

impl Picker {
    pub fn at(selected: usize) -> Self {
        Self {
            selected,
            ..Self::default()
        }
    }

    pub fn paste(&mut self, text: &str) {
        paste_line(&mut self.query, text);
        self.selected = 0;
    }

    pub fn key(&mut self, event: KeyEvent, count: usize, filter: bool) -> Input {
        match (event.code, event.modifiers) {
            (KeyCode::Esc, _) => return Input::Close,
            (KeyCode::Enter, _) if event.kind == KeyEventKind::Press && count > 0 => {
                return Input::Activate(self.selected.min(count - 1));
            }
            (KeyCode::Up, KeyModifiers::NONE) => self.selected = self.selected.saturating_sub(1),
            (KeyCode::Down, KeyModifiers::NONE) => {
                self.selected = (self.selected + 1).min(count.saturating_sub(1))
            }
            (KeyCode::Home, KeyModifiers::NONE) => self.selected = 0,
            (KeyCode::End, KeyModifiers::NONE) => self.selected = count.saturating_sub(1),
            _ if filter && edit_line(&mut self.query, event) => self.selected = 0,
            _ => return Input::Ignored,
        }
        Input::Changed
    }

    pub fn search_field(&self, frame: &mut Frame<'_>, area: Rect, placeholder: &str) {
        let line = if self.query.is_empty() {
            Line::styled(format!("  {placeholder}"), surface::quiet())
        } else {
            Line::raw(format!("  / {}", self.query))
        };
        frame.render_widget(Paragraph::new(line), area);
    }

    pub fn render(&self, frame: &mut Frame<'_>, area: Rect, items: Vec<ListItem<'_>>) -> ListRows {
        list(frame, area, items, self.selected)
    }
}

#[derive(Default)]
pub(super) struct ListRows {
    area: Rect,
    offset: usize,
    count: usize,
}

impl ListRows {
    pub fn hits<T>(self, target: impl Fn(usize) -> T) -> impl Iterator<Item = (Rect, T)> {
        (self.offset..self.count)
            .take(usize::from(self.area.height))
            .enumerate()
            .map(move |(row, index)| {
                let area = Rect::new(self.area.x, self.area.y + row as u16, self.area.width, 1);
                (area, target(index))
            })
    }
}

pub(super) fn list(
    frame: &mut Frame<'_>,
    area: Rect,
    items: Vec<ListItem<'_>>,
    index: usize,
) -> ListRows {
    let count = items.len();
    let mut state = ListState::default().with_selected(Some(index.min(count.saturating_sub(1))));
    render_list(frame, area, items, &mut state);
    ListRows {
        area,
        offset: state.offset(),
        count,
    }
}

pub(super) fn render_list(
    frame: &mut Frame<'_>,
    area: Rect,
    items: Vec<ListItem<'_>>,
    state: &mut ListState,
) {
    frame.render_stateful_widget(
        List::new(items)
            .highlight_symbol("› ")
            .highlight_style(surface::selected()),
        area,
        state,
    );
}
