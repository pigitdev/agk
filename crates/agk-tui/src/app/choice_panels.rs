use super::followups::FollowUps;
use crate::theme::Theme;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{ListItem, Paragraph, Wrap},
};
use std::collections::BTreeMap;

use super::picker::{ListRows, list};
use super::search::Query;
use super::view::{dialog, menu, message, panel_at_bottom};
use super::{App, MenuClick, PickerPanel, account_rows};
use crate::{accounts::AccountAccess, acp::Client, surface, text::safe_text};

use super::{
    CatalogItem, CatalogKind, Setting,
    commands::BuiltIn,
    picker::{Input, Picker},
};

#[derive(Default)]
pub(super) struct Commands {
    pub picker: Picker,
}

impl Commands {
    pub fn matching(&self) -> Vec<BuiltIn> {
        BuiltIn::matching(&self.picker.query, true)
    }

    pub fn key(&mut self, event: KeyEvent) -> (Input, Vec<BuiltIn>) {
        let rows = self.matching();
        (self.picker.key(event, rows.len(), true), rows)
    }
}

pub(super) struct Catalog {
    pub kind: CatalogKind,
    pub items: Vec<CatalogItem>,
    pub picker: Picker,
}

impl Catalog {
    pub fn key(&mut self, event: KeyEvent) -> (Input, Option<String>) {
        let rows = CatalogItem::matches(&self.items, &self.picker.query);
        let action = self.picker.key(event, rows.len(), true);
        let selected = match action {
            Input::Activate(index) => rows.get(index).map(|item| self.kind.instruction(&item.id)),
            _ => None,
        };
        (action, selected)
    }
}

pub(super) struct CopyReply {
    pub items: Vec<(String, String)>,
    pub picker: Picker,
}

pub(super) struct Settings {
    pub setting: Setting,
    pub picker: Picker,
}

impl Commands {
    pub fn render(&self, frame: &mut Frame<'_>) -> ListRows {
        let area = panel_at_bottom(frame.area(), 14);
        let inner = dialog(
            frame,
            area,
            "Command palette",
            "↑↓ Move · Enter Run · Esc Close",
        );
        let [search, results] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(inner);
        self.picker.search_field(frame, search, "Search commands");
        command_rows(
            frame,
            results,
            self.matching(),
            self.picker.selected,
            &self.picker.query,
        )
    }
}

impl Catalog {
    pub fn render(&self, frame: &mut Frame<'_>) -> Vec<(Rect, MenuClick)> {
        let mut hits = Vec::new();
        catalog(
            frame,
            self.kind,
            &self.items,
            self.picker.selected,
            &self.picker.query,
            &mut hits,
        );
        hits
    }
}

impl CopyReply {
    pub fn render(&self, frame: &mut Frame<'_>) -> ListRows {
        let area = panel_at_bottom(frame.area(), (self.items.len() + 4).clamp(6, 14) as u16);
        let inner = dialog(
            frame,
            area,
            "Copy from response",
            "↑↓ Move · Enter Copy · Esc Close",
        );
        let rows = self
            .items
            .iter()
            .map(|(label, _)| ListItem::new(label.as_str()))
            .collect();
        self.picker.render(frame, inner, rows)
    }
}

pub(super) fn command_rows(
    frame: &mut Frame<'_>,
    inner: Rect,
    commands: Vec<BuiltIn>,
    selected: usize,
    query: &str,
) -> ListRows {
    if commands.is_empty() {
        frame.render_widget(
            Paragraph::new(" No matching commands").style(surface::quiet()),
            inner,
        );
        return ListRows::default();
    }
    let matcher = Query::new(query.strip_prefix('/').unwrap_or(query));
    let items = commands
        .into_iter()
        .map(|command| {
            let mut row = matcher.spans(&format!("{:<16}", command.name()), Style::default());
            let detail = surface::fit(
                command.description(),
                usize::from(inner.width.saturating_sub(18)),
            );
            row.extend(matcher.spans(&detail, surface::quiet()));
            ListItem::new(Line::from(row))
        })
        .collect();
    list(frame, inner, items, selected)
}

fn catalog(
    frame: &mut Frame<'_>,
    kind: CatalogKind,
    items: &[CatalogItem],
    selected: usize,
    query: &str,
    hits: &mut Vec<(Rect, MenuClick)>,
) {
    let title = kind.title();
    if items.is_empty() {
        let body = match kind {
            CatalogKind::Skills => "No skills are available to add in this session.",
            CatalogKind::Mcp => "No MCP tools are available in this session.",
        };
        message(frame, title, body, "Esc Close", 6);
        return;
    }
    if kind == CatalogKind::Mcp {
        mcp_catalog(frame, items, selected, query, hits);
        return;
    }
    let matches = CatalogItem::matches(items, query);
    let matcher = Query::new(query);
    let area = panel_at_bottom(frame.area(), (matches.len() + 5).clamp(7, 18) as u16);
    let inner = dialog(
        frame,
        area,
        title,
        "↑↓ Move · Enter Add to prompt · Esc Close",
    );
    let [filter, results] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    let label = if query.is_empty() {
        "  Filter skills".to_owned()
    } else {
        format!("  / {query}")
    };
    frame.render_widget(Paragraph::new(label).style(surface::quiet()), filter);
    if matches.is_empty() {
        frame.render_widget(
            Paragraph::new("  No matching skills").style(surface::quiet()),
            results,
        );
    }
    let items = matches
        .into_iter()
        .map(|item| {
            let mut line = Line::from(matcher.spans(&item.id, Style::default()));
            if !item.description.is_empty() {
                line.spans
                    .extend(matcher.spans(&format!("  {}", item.description), surface::quiet()));
            }
            ListItem::new(line)
        })
        .collect();
    hits.extend(list(frame, results, items, selected).hits(MenuClick::rows(PickerPanel::Catalog)));
}

fn mcp_catalog(
    frame: &mut Frame<'_>,
    items: &[CatalogItem],
    selected: usize,
    query: &str,
    hits: &mut Vec<(Rect, MenuClick)>,
) {
    let mut totals = BTreeMap::new();
    for item in items {
        *totals.entry(item.server.as_deref()).or_insert(0_usize) += 1;
    }
    let matches = CatalogItem::matches(items, query);
    let matcher = Query::new(query);
    let title = format!(
        "MCP tools  ·  {} {}  ·  {} {}",
        totals.len(),
        if totals.len() == 1 {
            "server"
        } else {
            "servers"
        },
        items.len(),
        if items.len() == 1 { "tool" } else { "tools" }
    );
    let preferred_height = (matches.len() + totals.len()).clamp(3, 15) as u16 + 9;
    let area = panel_at_bottom(frame.area(), preferred_height);
    let inner = dialog(
        frame,
        area,
        &title,
        "↑↓ Move · Enter Add to prompt · Esc Close",
    );
    let [filter, results, details] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(4),
    ])
    .areas(inner);
    let search = if query.is_empty() {
        Line::styled(
            "  /  Filter by server, tool or description",
            surface::quiet(),
        )
    } else {
        Line::from(vec![
            Span::styled("  /  ", surface::accent()),
            Span::raw(query),
        ])
    };
    frame.render_widget(Paragraph::new(search), filter);
    if matches.is_empty() {
        frame.render_widget(
            Paragraph::new("  No matching tools").style(surface::quiet()),
            results,
        );
        return;
    }

    let mut rows = Vec::new();
    let mut targets = Vec::new();
    let mut server = None;
    let mut selected_row = 0;
    for (index, item) in matches.iter().enumerate() {
        if query.is_empty() && (index == 0 || server != item.server.as_deref()) {
            server = item.server.as_deref();
            let count = totals[&server];
            let label = server.unwrap_or("Tools");
            rows.push(ListItem::new(Line::from(vec![
                Span::styled(format!("  {label}"), surface::accent()),
                Span::styled(
                    format!("  {count} {}", if count == 1 { "tool" } else { "tools" }),
                    surface::quiet(),
                ),
            ])));
            targets.push(None);
        }
        if index == selected {
            selected_row = rows.len();
        }
        let name = if query.is_empty() {
            item.name.as_deref().unwrap_or(&item.id)
        } else {
            &item.id
        };
        rows.push(ListItem::new(Line::from(
            matcher.spans(&format!("  {name}"), Style::default()),
        )));
        targets.push(Some(MenuClick::Picker(PickerPanel::Catalog, index)));
    }
    hits.extend(
        list(frame, results, rows, selected_row)
            .hits(|index| targets[index])
            .filter_map(|(rect, target)| Some((rect, target?))),
    );
    if let Some(item) = matches.get(selected) {
        let inner = Rect {
            x: details.x + 2,
            y: details.y + 1,
            width: details.width.saturating_sub(4),
            height: details.height.saturating_sub(1),
        };
        let lines = vec![
            Line::styled(item.id.as_str(), surface::accent()),
            Line::from(matcher.spans(&item.description, surface::quiet())),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
    }
}

impl Settings {
    pub fn render(&self, frame: &mut Frame<'_>, client: Option<&Client>) -> ListRows {
        let setting = self.setting;
        let index = self.picker.selected;
        let title = match (setting, client) {
            (Setting::Effort, Some(client)) => {
                format!("{} · {}", setting.title(), safe_text(&client.model))
            }
            _ => setting.title().to_owned(),
        };
        let choices = client.map_or_else(Vec::new, |client| client.choices(setting.key()));
        if choices.is_empty() {
            let text = match (client.is_some(), setting) {
                (true, Setting::Effort) => "The selected model uses its default reasoning effort.",
                _ => "Open a session to change this setting.",
            };
            message(frame, &title, text, "Esc Close", 6);
            return ListRows::default();
        }
        let current = client.and_then(|client| client.selected(setting.key()));
        let items: Vec<ListItem<'_>> = choices
            .into_iter()
            .map(|(value, name)| {
                let marker = if Some(&value) == current {
                    if matches!(setting, Setting::Permissions) {
                        "  ✓ Current"
                    } else {
                        "  ✓"
                    }
                } else {
                    ""
                };
                let mut line = Line::from(format!("{}{marker}", safe_text(&name)));
                if let Some(description) =
                    client.and_then(|client| client.choice_description(setting.key(), &value))
                {
                    let remaining =
                        usize::from(frame.area().width).saturating_sub(line.width() + 4);
                    if remaining >= 16 {
                        line.push_span(Span::styled(
                            format!("  {}", surface::fit(&safe_text(description), remaining)),
                            surface::quiet(),
                        ));
                    }
                }
                ListItem::new(line)
            })
            .collect();
        let hint = "↑↓ Move · Enter Apply · Esc Close";
        if matches!(setting, Setting::Permissions) {
            let area = panel_at_bottom(frame.area(), items.len().clamp(1, 4) as u16 + 3);
            let inner = dialog(frame, area, &title, hint);
            frame.render_widget(
                ratatui::widgets::Block::default().style(surface::raised()),
                inner,
            );
            list(frame, inner, items, index)
        } else {
            menu(frame, &title, items, index, hint)
        }
    }
}

impl Accounts {
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> ListRows {
        let compact = frame.area().width < 64;
        let items = account_rows(&app.options)
            .into_iter()
            .map(|(account, model)| {
                let row = &app.options.accounts[account];
                let model = row
                    .models
                    .get(model)
                    .map_or("No configured model", String::as_str);
                let status = match row.access {
                    AccountAccess::NoKeyRequired => "Built in",
                    AccountAccess::Environment => "Environment",
                    AccountAccess::Configured => "Env file",
                    AccountAccess::Keyring => "Keyring",
                    AccountAccess::Session => "Session key",
                    AccountAccess::MissingKey => "Add key",
                };
                let active = app.active == account
                    && app
                        .client
                        .as_ref()
                        .is_some_and(|client| client.model == model);
                let label = format!("{:<12}", row.name);
                let model = model.split_once('/').map_or(model, |(_, id)| id);
                let marker = if active { "  ✓" } else { "" };
                let contents = if compact {
                    vec![
                        Span::raw(label),
                        Span::styled(status, surface::quiet()),
                        Span::raw(marker),
                        Span::raw(format!("  {}", safe_text(model))),
                    ]
                } else {
                    vec![
                        Span::raw(label),
                        Span::raw(format!("{:<34}", surface::fit(&safe_text(model), 34))),
                        Span::styled(status, surface::quiet()),
                        Span::raw(marker),
                    ]
                };
                ListItem::new(Line::from(contents))
            })
            .collect();
        menu(
            frame,
            "Accounts and models",
            items,
            self.picker.selected,
            "↑↓ Move · Enter Use · k Enter key · Esc Close",
        )
    }
}

pub(super) struct Accounts {
    pub picker: Picker,
}

impl Accounts {
    pub fn at(index: usize) -> Self {
        Self {
            picker: Picker::at(index),
        }
    }

    pub fn key(&mut self, event: KeyEvent, count: usize) -> (Input, bool) {
        let enter_key = event.code == KeyCode::Char('k')
            && event.kind == KeyEventKind::Press
            && event.modifiers.is_empty()
            && count > 0;
        let result = if enter_key {
            Input::Activate(self.picker.selected.min(count - 1))
        } else {
            self.picker.key(event, count, false)
        };
        (result, enter_key)
    }
}

pub(super) struct Themes {
    pub picker: Picker,
}

impl Themes {
    pub fn at(index: usize) -> Self {
        Self {
            picker: Picker::at(index),
        }
    }
    pub fn preview(&self) -> Theme {
        Theme::ALL[self.picker.selected.min(Theme::ALL.len() - 1)]
    }
    pub fn key(&mut self, event: KeyEvent) -> Input {
        self.picker.key(event, Theme::ALL.len(), false)
    }
    pub fn render(&self, frame: &mut Frame<'_>, saved: Theme) -> ListRows {
        let area = panel_at_bottom(frame.area(), (Theme::ALL.len() + 5) as u16);
        let inner = dialog(frame, area, "Theme", "↑↓ Preview · Enter Save · Esc Cancel");
        let [choices, preview] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
        let items = Theme::ALL
            .into_iter()
            .map(|theme| {
                let marker = if theme == saved { "  · Current" } else { "" };
                ListItem::new(Line::from(vec![
                    Span::raw(theme.label()),
                    Span::styled(marker, surface::quiet()),
                ]))
            })
            .collect();
        let rows = self.picker.render(frame, choices, items);
        frame.render_widget(
            Paragraph::new(crate::transcript::highlight::code_lines(
                "  rg --glob '*.rs' \"fn main\" | head -n 3",
                "bash",
            )),
            preview,
        );
        rows
    }
}

#[derive(Default)]
pub(super) struct Queue {
    pub picker: Picker,
}

pub(super) enum QueueAction {
    Close,
    Edit(usize),
    Pause,
    Remove(usize),
    Move(usize, usize),
    None,
}

impl Queue {
    pub fn key(&mut self, event: KeyEvent, count: usize) -> QueueAction {
        if event.modifiers == KeyModifiers::SHIFT
            && event.kind != KeyEventKind::Release
            && matches!(event.code, KeyCode::Up | KeyCode::Down)
            && count > 0
        {
            let from = self.picker.selected.min(count - 1);
            let to = if event.code == KeyCode::Up {
                from.saturating_sub(1)
            } else {
                (from + 1).min(count - 1)
            };
            self.picker.selected = to;
            return QueueAction::Move(from, to);
        }
        match self.picker.key(event, count, false) {
            Input::Close => QueueAction::Close,
            Input::Activate(index) => QueueAction::Edit(index),
            Input::Ignored if event.kind == KeyEventKind::Press => match event.code {
                KeyCode::Char('p') => QueueAction::Pause,
                KeyCode::Delete if count > 0 => {
                    let index = self.picker.selected.min(count - 1);
                    self.picker.selected = index.min(count.saturating_sub(2));
                    QueueAction::Remove(index)
                }
                _ => QueueAction::None,
            },
            _ => QueueAction::None,
        }
    }
    pub fn render(&self, frame: &mut Frame<'_>, queue: &FollowUps) -> ListRows {
        let title = if queue.paused {
            "Follow-ups · Paused"
        } else {
            "Follow-ups"
        };
        let toggle = if queue.paused { "Resume" } else { "Pause" };
        let area = panel_at_bottom(frame.area(), (queue.queued.len() + 4).clamp(6, 15) as u16);
        let inner = dialog(
            frame,
            area,
            title,
            &format!(
                "↑↓ Select · Shift+↑↓ Reorder · Enter Edit · Del Remove · P {toggle} · Esc Close"
            ),
        );
        if queue.queued.is_empty() {
            let text = if queue.steering.is_empty() {
                "Tab queues a follow-up while AGK is working"
            } else {
                "Waiting for the current turn to read the steering message"
            };
            frame.render_widget(Paragraph::new(text).style(surface::quiet()), inner);
        }
        let items = queue
            .queued
            .iter()
            .map(|draft| {
                let text = safe_text(draft.text.trim()).replace(['\r', '\n', '\t'], " ");
                let count = draft.images.len() + draft.files.len();
                let text = if count == 0 {
                    text
                } else {
                    format!("[{count} attached] {text}")
                };
                ListItem::new(surface::fit(
                    &text,
                    usize::from(inner.width.saturating_sub(2)),
                ))
            })
            .collect();
        self.picker.render(frame, inner, items)
    }
}
