use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use super::{App, Panel, account_rows};
use crate::accounts::AccountAccess;
use crate::transcript::safe_text;

pub(super) fn draw(frame: &mut Frame<'_>, app: &App<'_>) {
    let area = frame.area();
    if area.width < 4 || area.height < 5 {
        return;
    }
    let (rows, (caret_row, caret_col)) = app.composer.rows(usize::from(area.width - 2));
    let visible_rows = rows.len().clamp(1, 5).min(usize::from(area.height - 3));
    let [top, history, composer, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(2 + visible_rows as u16),
        Constraint::Length(1),
    ])
    .areas(area);
    let (caption, session) = match &app.client {
        Some(client) => (client.model.as_str(), client.session.as_str()),
        None => ("Select an account", ""),
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " AGK ",
                Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
            ),
            Span::raw(safe_text(caption)),
            Span::styled(format!("  {session}"), Style::new().fg(Color::DarkGray)),
        ])),
        top,
    );

    let transcript = Paragraph::new(app.transcript.lines()).wrap(Wrap { trim: false });
    let bottom = transcript
        .line_count(history.width)
        .saturating_sub(usize::from(history.height))
        .min(usize::from(u16::MAX)) as u16;
    frame.render_widget(
        transcript.scroll((bottom.saturating_sub(app.scroll), 0)),
        history,
    );

    let first = caret_row.saturating_sub(visible_rows - 1);
    let draft: Vec<_> = rows
        .into_iter()
        .skip(first)
        .take(visible_rows)
        .map(Line::from)
        .collect();
    let border = Block::bordered()
        .title(if app.is_turn() {
            " Working "
        } else {
            " Prompt "
        })
        .border_style(Style::new().fg(Color::DarkGray));
    frame.render_widget(Paragraph::new(draft).block(border), composer);
    if matches!(app.panel, Panel::Compose) && app.permissions.is_empty() && composer.height > 2 {
        frame.set_cursor_position((
            composer.x + 1 + caret_col.min(usize::from(composer.width - 3)) as u16,
            composer.y + 1 + (caret_row - first).min(usize::from(composer.height - 3)) as u16,
        ));
    }

    let caption = if app.status.is_empty() {
        " /accounts    /help    Esc cancel"
    } else {
        app.status.as_str()
    };
    frame.render_widget(Paragraph::new(caption), footer);
    if let Some(permission) = app.permissions.front() {
        let details = if permission.detail.is_empty() {
            permission.title.clone()
        } else {
            format!("{}\n\n{}", permission.title, permission.detail)
        };
        let actions = if permission.allow.is_some() {
            "y Allow once · n Deny · Esc Cancel"
        } else {
            "n Deny · Esc Cancel"
        };
        message(frame, "Permission request", &details, actions, 12);
        return;
    }
    match &app.panel {
        Panel::Compose => {}
        Panel::Accounts(index) => accounts(frame, app, *index),
        Panel::Key(input) => {
            let account = &app.options.accounts[input.account];
            let input_label = account.key_variable.as_deref().unwrap_or("API key");
            let text = format!(
                "{input_label}\n{}\n\nThis key is held for this AGK process.",
                input.mask()
            );
            message(
                frame,
                "Enter API key",
                &text,
                "Enter Connect · Esc Cancel",
                10,
            );
        }
        Panel::Modes(index) => {
            if let Some(client) = &app.client {
                let current = client.selected("tools");
                let items = client
                    .choices("tools")
                    .into_iter()
                    .map(|(value, name)| {
                        let selected = if Some(&value) == current {
                            " (active)"
                        } else {
                            ""
                        };
                        ListItem::new(format!("{name}{selected}"))
                    })
                    .collect();
                menu(
                    frame,
                    "Tool profile",
                    items,
                    *index,
                    "↑↓ Select · Enter Apply · Esc Close",
                );
            }
        }
        Panel::Help => message(
            frame,
            "Keyboard and commands",
            "Enter  Send prompt\nAlt+Enter  Insert a newline\n↑↓  Prompt history\nPgUp/PgDn  Scroll transcript\n/accounts  Accounts and models\n/mode  Tool profile\n/new  Start a session\n/resume THREAD_ID  Open an existing session\n/quit  Exit",
            "Esc Close",
            14,
        ),
    }
}

fn accounts(frame: &mut Frame<'_>, app: &App<'_>, index: usize) {
    let items = account_rows(&app.options)
        .into_iter()
        .map(|(account, model)| {
            let row = &app.options.accounts[account];
            let model = row
                .models
                .get(model)
                .map_or("No configured model", String::as_str);
            let status = if app.keys[account].is_some() {
                "Session key"
            } else {
                match row.access {
                    AccountAccess::NoKeyRequired => "No key required",
                    AccountAccess::Configured => "Key configured",
                    AccountAccess::MissingKey => {
                        row.key_variable.as_deref().unwrap_or("Key required")
                    }
                }
            };
            let active = app.active == account
                && app
                    .client
                    .as_ref()
                    .is_some_and(|client| client.model == model);
            let text = format!(
                "{}{}  {}  [{}]",
                if active { "* " } else { "  " },
                row.name,
                model,
                status,
            );
            ListItem::new(safe_text(&text))
        })
        .collect();
    menu(
        frame,
        "Accounts and models",
        items,
        index,
        "↑↓ Select · Enter Use · k Enter key · Esc Close",
    );
}

fn panel(area: Rect, height: u16) -> Rect {
    let width = area.width.saturating_sub(4).min(100).max(area.width.min(4));
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

fn dialog<'a>(frame: &mut Frame<'_>, title: &'a str, footer: &'a str, height: u16) -> Rect {
    let area = panel(frame.area(), height);
    frame.render_widget(Clear, area);
    let border = Block::bordered().title(title).title_bottom(footer);
    let inner = border.inner(area);
    frame.render_widget(border, area);
    inner
}

fn menu(frame: &mut Frame<'_>, title: &str, items: Vec<ListItem<'_>>, index: usize, footer: &str) {
    let height = items.len().clamp(1, 18) as u16 + 2;
    let inner = dialog(frame, title, footer, height);
    let mut state = ListState::default().with_selected(Some(index));
    frame.render_stateful_widget(
        List::new(items)
            .highlight_symbol("› ")
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
        inner,
        &mut state,
    );
}

fn message(frame: &mut Frame<'_>, title: &str, text: &str, footer: &str, height: u16) {
    let inner = dialog(frame, title, footer, height);
    frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), inner);
}
