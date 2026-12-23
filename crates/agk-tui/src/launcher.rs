use anyhow::{Result, ensure};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
};

use crate::{
    surface,
    terminal::Screen,
    theme::{self, Theme},
};

/// A launcher's label and short description.
pub struct Interface<'a> {
    pub label: &'a str,
    pub description: &'a str,
}

/// Show the keyboard-driven interface picker. Return the selected row and
/// whether the user opted to remember it.
pub fn choose_interface(
    interfaces: &[Interface<'_>],
    saved: Option<usize>,
    can_remember: bool,
) -> Result<Option<(usize, bool)>> {
    choose_interface_with_theme(interfaces, saved, can_remember, Theme::Auto)
}

/// Show the interface picker using the saved terminal theme.
pub fn choose_interface_with_theme(
    interfaces: &[Interface<'_>],
    saved: Option<usize>,
    can_remember: bool,
    theme: Theme,
) -> Result<Option<(usize, bool)>> {
    ensure!(!interfaces.is_empty(), "No launch interfaces are available");
    let mut screen = Screen::open(false)?;
    let mut selected = saved.filter(|&row| row < interfaces.len()).unwrap_or(0);
    let mut remember = false;
    loop {
        screen.draw(|frame| {
            theme::with_theme(theme, || {
                draw(frame, interfaces, selected, saved, can_remember, remember)
            });
        })?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(None),
            KeyCode::Esc => return Ok(None),
            KeyCode::Up => selected = (selected + interfaces.len() - 1) % interfaces.len(),
            KeyCode::Down => selected = (selected + 1) % interfaces.len(),
            KeyCode::Home => selected = 0,
            KeyCode::End => selected = interfaces.len() - 1,
            KeyCode::Char(' ') if can_remember && key.kind == KeyEventKind::Press => {
                remember = !remember;
            }
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                return Ok(Some((selected, remember)));
            }
            _ => {}
        }
    }
}

fn draw(
    frame: &mut Frame<'_>,
    interfaces: &[Interface<'_>],
    selected: usize,
    saved: Option<usize>,
    can_remember: bool,
    remember: bool,
) {
    let screen = frame.area();
    frame
        .buffer_mut()
        .set_style(screen, surface::screen_style());
    let area = surface::centered(screen, screen.width, interfaces.len() as u16 + 7);
    let [title, items, choice, shortcuts] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(if can_remember { 2 } else { 0 }),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(Line::styled(" Open Snout", surface::accent())),
        title,
    );
    let rows: Vec<_> = interfaces
        .iter()
        .enumerate()
        .map(|(index, interface)| {
            let default = if saved == Some(index) {
                "  · saved"
            } else {
                ""
            };
            let detail = if area.width >= 49 {
                interface.description
            } else {
                ""
            };
            ListItem::new(Line::from(vec![
                Span::raw(format!("{:<15}", interface.label)),
                Span::styled(detail, surface::quiet()),
                Span::raw(default),
            ]))
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(selected));
    frame.render_stateful_widget(
        List::new(rows)
            .highlight_symbol("› ")
            .highlight_style(surface::selected()),
        items,
        &mut state,
    );
    if can_remember {
        let check = if remember { "[x]" } else { "[ ]" };
        frame.render_widget(
            Paragraph::new(format!(" {check} Remember this choice")),
            choice,
        );
    }
    let hint = if can_remember {
        " ↑↓ Move   Enter Open   Space Remember   Esc Exit"
    } else {
        " ↑↓ Move   Enter Open   Esc Exit"
    };
    frame.render_widget(Paragraph::new(hint).style(surface::quiet()), shortcuts);
}
