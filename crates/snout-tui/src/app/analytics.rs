use std::collections::BTreeMap;

use ratatui::{
    Frame,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};
use serde::Deserialize;
use serde_json::Value;
use snout_core::Usage;

use super::status_line::model_alias;
use super::usage_panel::{Tab, tab_strip, token_colors};
use crate::surface::{self, Rgb};
use crate::text::safe_text;
use crate::ui::{
    chart::{Column, Columns},
    gauge::Gauge,
    keys::Keys,
    lamp::swatch,
    number::{compact, money, share},
    pane::Pane,
    section::{self, heading, stats},
    stacked::stacked,
    table::{cell, choice, right},
};

pub(crate) const USAGE_SUMMARY_REQUEST: &str = "_io.github.pigitdev.snout/usage/summary";

/// The days the Analytics tab adds up.
/// Whose sessions the Analytics tab reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Scope {
    /// Sessions that ran in this workspace.
    #[default]
    Workspace,
    /// Every workspace whose sessions share this session store.
    All,
}

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Self::Workspace => "THIS WORKSPACE",
            Self::All => "ALL WORKSPACES",
        }
    }

    /// What `w` switches to.
    fn other(self) -> Self {
        match self {
            Self::Workspace => Self::All,
            Self::All => Self::Workspace,
        }
    }

    fn key_hint(self) -> &'static str {
        match self {
            Self::Workspace => "all workspaces",
            Self::All => "this workspace",
        }
    }

    pub fn all(self) -> bool {
        self == Self::All
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Range {
    Today,
    #[default]
    Week,
    Month,
    All,
}

impl Range {
    const ALL: [Self; 4] = [Self::Today, Self::Week, Self::Month, Self::All];

    fn label(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Week => "7 days",
            Self::Month => "30 days",
            Self::All => "all",
        }
    }

    fn days(self) -> Option<u64> {
        match self {
            Self::Today => Some(1),
            Self::Week => Some(7),
            Self::Month => Some(30),
            Self::All => None,
        }
    }

    fn step(self, forward: bool) -> Self {
        let index = Self::ALL
            .iter()
            .position(|range| *range == self)
            .unwrap_or(0);
        let next = if forward {
            (index + 1).min(Self::ALL.len() - 1)
        } else {
            index.saturating_sub(1)
        };
        Self::ALL[next]
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct Day {
    pub day: u64,
    pub usage: Usage,
    pub cost: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionSummary {
    pub session_id: String,
    pub title: Option<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub last_active_at_ms: u64,
    pub currency: Option<String>,
    /// The workspace the session ran in.
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub days: Vec<Day>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct Summary {
    #[serde(default)]
    pub sessions: Vec<SessionSummary>,
    #[serde(default)]
    pub today: u64,
}

#[derive(Debug, Default)]
pub(super) enum Load {
    #[default]
    Idle,
    Loading(u64),
    Failed(String),
    Ready(Summary),
}

/// The Analytics tab: spend and tokens per model across this workspace's
/// sessions, from the usage each session stored.
#[derive(Debug, Default)]
pub(super) struct Analytics {
    pub range: Range,
    pub scope: Scope,
    pub selected: usize,
    pub detail: Option<String>,
    pub detail_selected: usize,
    pub load: Load,
}

/// One model's totals over the range.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ModelRow {
    pub model: String,
    pub usage: Usage,
    pub cost: Option<f64>,
    pub sessions: usize,
}

/// One session's totals over the range.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SessionRow {
    pub id: String,
    pub title: String,
    pub model: String,
    pub usage: Usage,
    pub cost: Option<f64>,
    pub last_active_at_ms: u64,
    pub cwd: Option<String>,
}

pub(super) enum Action {
    None,
    Close,
    Usage,
    /// The scope changed, so the summary must be read again.
    Reload,
    Copy(String),
    Resume {
        id: String,
        model: String,
        cwd: Option<String>,
    },
}

impl Analytics {
    pub fn request_id(&self) -> Option<u64> {
        match self.load {
            Load::Loading(id) => Some(id),
            _ => None,
        }
    }

    pub fn needs_load(&self) -> bool {
        matches!(self.load, Load::Idle | Load::Failed(_))
    }

    pub fn receive(&mut self, frame: &Value) {
        self.load = if let Some(message) = frame["error"]["message"].as_str() {
            Load::Failed(safe_text(message))
        } else {
            match serde_json::from_value::<Summary>(frame["result"].clone()) {
                Ok(summary) => Load::Ready(summary),
                Err(_) => Load::Failed("Snout sent usage it could not read".to_owned()),
            }
        };
        self.selected = 0;
    }

    fn summary(&self) -> Option<&Summary> {
        match &self.load {
            Load::Ready(summary) => Some(summary),
            _ => None,
        }
    }

    pub fn key(&mut self, code: crossterm::event::KeyCode) -> Action {
        use crossterm::event::KeyCode;
        let models = self
            .summary()
            .map(|summary| model_rows(summary, self.range))
            .unwrap_or_default();
        if let Some(model) = self.detail.clone() {
            let sessions = self
                .summary()
                .map(|summary| session_rows(summary, self.range, Some(&model)))
                .unwrap_or_default();
            return match code {
                KeyCode::Esc => Action::Close,
                KeyCode::Backspace | KeyCode::Left => {
                    self.detail = None;
                    Action::None
                }
                KeyCode::Tab | KeyCode::BackTab => Action::Usage,
                KeyCode::Up => {
                    self.detail_selected = self.detail_selected.saturating_sub(1);
                    Action::None
                }
                KeyCode::Down => {
                    self.detail_selected =
                        (self.detail_selected + 1).min(sessions.len().saturating_sub(1));
                    Action::None
                }
                KeyCode::Enter => {
                    sessions
                        .get(self.detail_selected)
                        .map_or(Action::None, |session| Action::Resume {
                            id: session.id.clone(),
                            model: session.model.clone(),
                            cwd: session.cwd.clone(),
                        })
                }
                _ => Action::None,
            };
        }
        match code {
            KeyCode::Esc => Action::Close,
            KeyCode::Tab | KeyCode::BackTab => Action::Usage,
            KeyCode::Left | KeyCode::Right => {
                self.range = self.range.step(code == KeyCode::Right);
                self.selected = 0;
                Action::None
            }
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Action::None
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(models.len().saturating_sub(1));
                Action::None
            }
            KeyCode::Enter => {
                if let Some(row) = models.get(self.selected) {
                    self.detail = Some(row.model.clone());
                    self.detail_selected = 0;
                }
                Action::None
            }
            KeyCode::Char('c') => self.summary().map_or(Action::None, |summary| {
                Action::Copy(csv(summary, self.range))
            }),
            KeyCode::Char('w') => {
                self.scope = self.scope.other();
                self.load = Load::Idle;
                self.selected = 0;
                Action::Reload
            }
            _ => Action::None,
        }
    }
}

fn first_day(summary: &Summary, range: Range) -> u64 {
    range.days().map_or(0, |days| {
        summary.today.saturating_sub(days.saturating_sub(1))
    })
}

fn days_in_range<'a>(
    session: &'a SessionSummary,
    summary: &Summary,
    range: Range,
) -> impl Iterator<Item = &'a Day> {
    let first = first_day(summary, range);
    let today = summary.today;
    session
        .days
        .iter()
        .filter(move |day| day.day >= first && day.day <= today.max(day.day))
}

fn add_cost(total: Option<f64>, cost: Option<f64>) -> Option<f64> {
    match (total, cost) {
        (Some(total), Some(cost)) => Some(total + cost),
        (None, cost) => cost,
        (total, None) => total,
    }
}

pub(super) fn session_rows(
    summary: &Summary,
    range: Range,
    model: Option<&str>,
) -> Vec<SessionRow> {
    let mut rows: Vec<SessionRow> = summary
        .sessions
        .iter()
        .filter(|session| model.is_none_or(|model| session.model == model))
        .filter_map(|session| {
            let mut usage = Usage::default();
            let mut cost = None;
            let mut any = false;
            for day in days_in_range(session, summary, range) {
                usage = usage.merge(day.usage);
                cost = add_cost(cost, day.cost);
                any = true;
            }
            any.then(|| SessionRow {
                id: session.session_id.clone(),
                title: safe_text(session.title.as_deref().unwrap_or(&session.session_id)),
                model: session.model.clone(),
                usage,
                cost,
                last_active_at_ms: session.last_active_at_ms,
                cwd: session.cwd.clone(),
            })
        })
        .collect();
    rows.sort_by(|left, right| {
        right
            .cost
            .unwrap_or(-1.0)
            .total_cmp(&left.cost.unwrap_or(-1.0))
            .then(right.usage.total().cmp(&left.usage.total()))
    });
    rows
}

/// Models by spend, then by tokens for models without a price.
pub(super) fn model_rows(summary: &Summary, range: Range) -> Vec<ModelRow> {
    let mut models: BTreeMap<String, ModelRow> = BTreeMap::new();
    for session in session_rows(summary, range, None) {
        let row = models.entry(session.model.clone()).or_insert(ModelRow {
            model: session.model.clone(),
            usage: Usage::default(),
            cost: None,
            sessions: 0,
        });
        row.usage = row.usage.merge(session.usage);
        row.cost = add_cost(row.cost, session.cost);
        row.sessions += 1;
    }
    let mut rows: Vec<_> = models.into_values().collect();
    rows.sort_by(|left, right| {
        right
            .cost
            .unwrap_or(-1.0)
            .total_cmp(&left.cost.unwrap_or(-1.0))
            .then(right.usage.total().cmp(&left.usage.total()))
            .then(left.model.cmp(&right.model))
    });
    rows
}

/// Model colors follow spend rank: the token colors in order, then grey.
fn model_color(rank: usize) -> Rgb {
    token_colors()
        .get(rank)
        .copied()
        .unwrap_or(surface::palette().syntax.punctuation)
}

fn currency(summary: &Summary) -> String {
    summary
        .sessions
        .iter()
        .find_map(|session| session.currency.clone())
        .unwrap_or_else(|| "USD".to_owned())
}

/// A civil date from days since the Unix epoch (Howard Hinnant's algorithm).
pub(super) fn civil(days: u64) -> (i64, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];
const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

fn month(day: u64) -> (&'static str, u32) {
    let (_, month, date) = civil(day);
    (MONTHS[(month - 1) as usize], date)
}

/// "DEC 6 – 12", or "NOV 28 – DEC 4" across a month.
pub(super) fn span_label(first: u64, last: u64) -> String {
    let (first_month, first_date) = month(first);
    let (last_month, last_date) = month(last);
    if first == last {
        format!("{first_month} {first_date}")
    } else if first_month == last_month {
        format!("{first_month} {first_date} – {last_date}")
    } else {
        format!("{first_month} {first_date} – {last_month} {last_date}")
    }
}

fn range_label(summary: &Summary, range: Range, scope: Scope) -> String {
    let first = match range.days() {
        Some(_) => first_day(summary, range),
        None => summary
            .sessions
            .iter()
            .flat_map(|session| session.days.iter().map(|day| day.day))
            .min()
            .unwrap_or(summary.today),
    };
    format!(
        "{} · {} (UTC)",
        scope.label(),
        span_label(first, summary.today)
    )
}

fn picker(range: Range) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (index, option) in Range::ALL.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" "));
        }
        let label = format!(" {} ", option.label());
        if *option == range {
            spans.push(Span::styled(label, surface::selected()));
        } else {
            spans.push(Span::styled(label, surface::quiet()));
        }
    }
    spans
}

pub(super) fn render(frame: &mut Frame<'_>, analytics: &Analytics, _provider: &str) {
    let width = frame.area().width.saturating_sub(4);
    let height = frame.area().height.saturating_sub(6);
    let (lines, keys) = lines(analytics, width, height);
    let pane = Pane::new("").keys(keys);
    let area = pane.area(frame.area(), lines.len() as u16);
    let body = pane.render(frame, area);
    frame.render_widget(Paragraph::new(lines), body);
}

pub(super) fn lines(analytics: &Analytics, width: u16, height: u16) -> (Vec<Line<'static>>, Keys) {
    let meta = if analytics.detail.is_some() {
        Keys::new(&[("⌫", "all models")]).line().spans
    } else {
        picker(analytics.range)
    };
    let [labels, rule] = tab_strip(Tab::Analytics, meta, width);
    let mut lines = vec![labels, rule, Line::default()];
    let summary = match &analytics.load {
        Load::Idle | Load::Loading(_) => {
            lines.push(Line::styled(
                match analytics.scope {
                    Scope::Workspace => "Reading this workspace's sessions…",
                    Scope::All => "Reading sessions from every workspace…",
                },
                surface::quiet(),
            ));
            return (lines, Keys::new(&[("⇥", "usage"), ("esc", "close")]));
        }
        Load::Failed(message) => {
            lines.push(Line::from(vec![
                Span::styled("× ", surface::fault()),
                Span::styled(
                    surface::fit(message, usize::from(width)),
                    surface::foreground(),
                ),
            ]));
            return (lines, Keys::new(&[("⇥", "usage"), ("esc", "close")]));
        }
        Load::Ready(summary) => summary,
    };
    match &analytics.detail {
        Some(model) => {
            lines.extend(detail_lines(analytics, summary, model, width, height));
            (
                lines,
                Keys::new(&[
                    ("↑↓", "move"),
                    ("⏎", "resume"),
                    ("⌫", "all models"),
                    ("esc", "close"),
                ]),
            )
        }
        None => {
            lines.extend(overview_lines(analytics, summary, width, height));
            (
                lines,
                Keys::new(&[
                    ("⇥", "usage"),
                    ("←→", "range"),
                    ("↑↓", "move"),
                    ("⏎", "open"),
                    ("w", analytics.scope.key_hint()),
                    ("c", "copy as CSV"),
                    ("esc", "close"),
                ]),
            )
        }
    }
}

fn overview_lines(
    analytics: &Analytics,
    summary: &Summary,
    width: u16,
    height: u16,
) -> Vec<Line<'static>> {
    let range = analytics.range;
    let currency = currency(summary);
    let models = model_rows(summary, range);
    let sessions = session_rows(summary, range, None);
    let mut lines = vec![
        Line::styled(
            range_label(summary, range, analytics.scope),
            surface::quiet(),
        ),
        Line::default(),
    ];
    if sessions.is_empty() {
        lines.push(Line::styled(
            "No usage recorded in this range. Try ← → for a longer one.",
            surface::quiet(),
        ));
        return lines;
    }
    let spend = sessions
        .iter()
        .fold(None, |total, row| add_cost(total, row.cost));
    let tokens: u64 = sessions.iter().map(|row| row.usage.total()).sum();
    let column = (usize::from(width) / 4).clamp(10, 16);
    lines.extend(stats(
        &[
            (
                "spend",
                spend.map_or_else(|| "—".to_owned(), |spend| money(spend, &currency)),
            ),
            ("tokens", compact(tokens)),
            ("sessions", sessions.len().to_string()),
            ("models", models.len().to_string()),
        ],
        column,
    ));
    lines.push(Line::default());

    // Cost by day, stacked by model, beside the most expensive sessions.
    let first = match range.days() {
        Some(_) => first_day(summary, range),
        None => summary
            .sessions
            .iter()
            .flat_map(|session| session.days.iter().map(|day| day.day))
            .min()
            .unwrap_or(summary.today),
    };
    let side = if width >= 100 { 40 } else { 0 };
    let chart_width = usize::from(width).saturating_sub(side + 2);
    let day_count = (summary.today.saturating_sub(first) + 1) as usize;
    let column_width = if day_count <= 7 {
        5
    } else if day_count <= 14 {
        3
    } else {
        1
    };
    let gap = if column_width > 1 { 2 } else { 1 };
    let fits = (chart_width + gap) / (column_width + gap);
    let shown = day_count.min(fits.max(1));
    let first_shown = summary.today + 1 - shown as u64;
    let rank: BTreeMap<&str, usize> = models
        .iter()
        .enumerate()
        .map(|(index, row)| (row.model.as_str(), index))
        .collect();
    let columns: Vec<Column> = (first_shown..=summary.today)
        .map(|day| {
            let mut parts = vec![0.0; models.len().min(5)];
            for session in &summary.sessions {
                let Some(index) = rank.get(session.model.as_str()) else {
                    continue;
                };
                for entry in session.days.iter().filter(|entry| entry.day == day) {
                    let value = entry.cost.unwrap_or(0.0);
                    parts[(*index).min(4)] += value;
                }
            }
            let label = if day == summary.today {
                "today".to_owned()
            } else if column_width >= 3 {
                WEEKDAYS[(day % 7) as usize].to_owned()
            } else {
                String::new()
            };
            Column {
                parts: parts
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| (value, model_color(index)))
                    .collect(),
                label,
                strong: day == summary.today,
            }
        })
        .collect();
    let peak = columns
        .iter()
        .map(|column| column.parts.iter().map(|(value, _)| value).sum::<f64>())
        .fold(0.0_f64, f64::max);
    let chart_rows = if height >= 34 { 6 } else { 4 };
    let chart = Columns {
        columns,
        rows: chart_rows,
        width: column_width as u16,
        gap: gap as u16,
        peak: (peak > 0.0 && column_width >= 3).then(|| money(peak, &currency)),
    }
    .lines();
    let mut left = vec![heading("cost by day")];
    left.extend(chart);
    let mut right_side = Vec::new();
    if side > 0 {
        right_side.push(heading("top sessions"));
        for session in sessions.iter().take(usize::from(chart_rows)) {
            let cost = session.cost.map_or_else(
                || compact(session.usage.total()),
                |cost| money(cost, &currency),
            );
            right_side.push(Line::from(vec![
                Span::styled(cell(&session.title, side - 10), surface::foreground()),
                Span::styled(right(&cost, 8), surface::quiet()),
            ]));
        }
    }
    lines.extend(section::columns(&left, &right_side, chart_width, 2));
    lines.push(Line::default());

    // One row per model with its share of the spend. Narrow panels drop the
    // share bar so the model names stay readable.
    let numbers = 10 + 9 + 10;
    let show_bar = width >= 80;
    let name_width = if show_bar {
        (usize::from(width) / 4).clamp(14, 28)
    } else {
        usize::from(width).saturating_sub(4 + numbers).clamp(10, 28)
    };
    let bar = usize::from(width)
        .saturating_sub(4 + name_width + numbers + 4)
        .clamp(6, 30) as u16;
    let mut head = vec![Span::styled(
        format!("  {}", cell("MODEL", name_width + 2)),
        surface::quiet(),
    )];
    if show_bar {
        head.push(Span::styled(
            cell("SHARE OF SPEND", usize::from(bar) + 2),
            surface::quiet(),
        ));
    }
    head.push(Span::styled(
        format!(
            "{}{}{}",
            right("SPEND", 10),
            right("TOKENS", 9),
            right("SESSIONS", 10)
        ),
        surface::quiet(),
    ));
    lines.push(Line::from(head));
    let total = spend.unwrap_or(0.0);
    let room = usize::from(height).saturating_sub(lines.len() + 1).max(3);
    let start = analytics.selected.saturating_sub(room.saturating_sub(1));
    for (index, row) in models.iter().enumerate().skip(start).take(room) {
        let color = model_color(index);
        let mut spans = vec![
            swatch(color, row.cost.is_some()),
            Span::styled(
                format!(" {}", cell(&safe_text(model_alias(&row.model)), name_width)),
                surface::foreground(),
            ),
        ];
        if show_bar {
            spans.push(Span::raw("  "));
            match row.cost {
                Some(cost) if total > 0.0 => {
                    spans.extend(Gauge::new(cost / total, bar, color).bar());
                }
                Some(_) => spans.extend(Gauge::new(0.0, bar, color).bar()),
                None => {
                    spans.push(Span::styled(
                        cell("no price", usize::from(bar)),
                        surface::quiet(),
                    ));
                }
            }
            spans.push(Span::raw("  "));
        }
        let cost = match row.cost {
            Some(cost) => Span::styled(right(&money(cost, &currency), 10), surface::foreground()),
            None if show_bar => Span::styled(right("—", 10), surface::quiet()),
            None => Span::styled(right("no price", 10), surface::quiet()),
        };
        spans.push(cost);
        spans.push(Span::styled(
            right(&compact(row.usage.total()), 9),
            surface::quiet(),
        ));
        spans.push(Span::styled(
            right(&row.sessions.to_string(), 10),
            surface::quiet(),
        ));
        lines.push(choice(spans, index == analytics.selected, width));
    }
    lines
}

fn detail_lines(
    analytics: &Analytics,
    summary: &Summary,
    model: &str,
    width: u16,
    height: u16,
) -> Vec<Line<'static>> {
    let range = analytics.range;
    let currency = currency(summary);
    let models = model_rows(summary, range);
    let rank = models
        .iter()
        .position(|row| row.model == model)
        .unwrap_or(0);
    let row = models.get(rank).cloned();
    let sessions = session_rows(summary, range, Some(model));
    let mut lines = vec![
        Line::from(vec![
            swatch(
                model_color(rank),
                row.as_ref().is_some_and(|row| row.cost.is_some()),
            ),
            Span::styled(
                format!(" {}", safe_text(model_alias(model))),
                surface::foreground().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("   {}", range_label(summary, range, analytics.scope)),
                surface::quiet(),
            ),
        ]),
        Line::default(),
    ];
    let Some(row) = row else {
        lines.push(Line::styled(
            "No usage for this model in this range.",
            surface::quiet(),
        ));
        return lines;
    };
    let input =
        row.usage.input_tokens + row.usage.cache_read_tokens + row.usage.cache_creation_tokens;
    let column = (usize::from(width) / 4).clamp(10, 16);
    lines.extend(stats(
        &[
            (
                "spend",
                row.cost
                    .map_or_else(|| "no price".to_owned(), |cost| money(cost, &currency)),
            ),
            ("tokens", compact(row.usage.total())),
            ("sessions", row.sessions.to_string()),
            (
                "cache hits",
                format!("{}%", share(row.usage.cache_read_tokens, input)),
            ),
        ],
        column,
    ));
    lines.push(Line::default());

    // Daily spend in grey, with the most expensive day in the foreground.
    let first = first_day(summary, range).max(summary.today.saturating_sub(13));
    let palette = surface::palette();
    let values: Vec<(u64, f64)> = (first..=summary.today)
        .map(|day| {
            let value = summary
                .sessions
                .iter()
                .filter(|session| session.model == model)
                .flat_map(|session| session.days.iter().filter(move |entry| entry.day == day))
                .map(|entry| {
                    if row.cost.is_some() {
                        entry.cost.unwrap_or(0.0)
                    } else {
                        entry.usage.total() as f64
                    }
                })
                .sum();
            (day, value)
        })
        .collect();
    let peak = values
        .iter()
        .map(|(_, value)| *value)
        .fold(0.0_f64, f64::max);
    let column_width = if values.len() <= 7 { 5 } else { 3 };
    lines.push(heading(if row.cost.is_some() {
        "daily spend"
    } else {
        "daily tokens"
    }));
    lines.extend(
        Columns {
            columns: values
                .iter()
                .map(|(day, value)| Column {
                    parts: vec![(
                        *value,
                        if *value == peak && peak > 0.0 {
                            palette.foreground
                        } else {
                            palette.muted
                        },
                    )],
                    label: if *day == summary.today {
                        "today".to_owned()
                    } else {
                        WEEKDAYS[(day % 7) as usize].to_owned()
                    },
                    strong: *day == summary.today,
                })
                .collect(),
            rows: 4,
            width: column_width,
            gap: 2,
            peak: (peak > 0.0).then(|| {
                if row.cost.is_some() {
                    money(peak, &currency)
                } else {
                    compact(peak as u64)
                }
            }),
        }
        .lines(),
    );
    lines.push(Line::default());

    // Where the tokens went.
    let colors = token_colors();
    let parts = [
        ("input", row.usage.input_tokens),
        ("cache read", row.usage.cache_read_tokens),
        ("cache write", row.usage.cache_creation_tokens),
        ("output", row.usage.output_tokens),
    ];
    lines.push(heading("tokens"));
    let bar = usize::from(width).saturating_sub(4).min(72) as u16;
    lines.push(Line::from(stacked(
        &parts
            .iter()
            .zip(colors)
            .map(|((_, value), color)| (*value, color))
            .collect::<Vec<_>>(),
        bar,
    )));
    let mut legend = Vec::new();
    for ((name, value), color) in parts.into_iter().zip(colors) {
        if !legend.is_empty() {
            legend.push(Span::raw("   "));
        }
        legend.push(swatch(color, true));
        legend.push(Span::styled(format!(" {name} "), surface::foreground()));
        legend.push(Span::styled(compact(value), surface::quiet()));
    }
    lines.push(Line::from(legend));
    lines.push(Line::default());

    lines.push(heading("sessions"));
    let room = usize::from(height).saturating_sub(lines.len() + 1).max(2);
    let title_width = usize::from(width).saturating_sub(4 + 10 + 9 + 14).max(12);
    let start = analytics
        .detail_selected
        .saturating_sub(room.saturating_sub(1));
    for (index, session) in sessions.iter().enumerate().skip(start).take(room) {
        let cost = session
            .cost
            .map_or_else(|| "—".to_owned(), |cost| money(cost, &currency));
        let title = match (analytics.scope, workspace_name(session.cwd.as_deref())) {
            (Scope::All, Some(workspace)) => format!("{} · {workspace}", session.title),
            _ => session.title.clone(),
        };
        let spans = vec![
            Span::styled(cell(&title, title_width), surface::foreground()),
            Span::styled(right(&cost, 10), surface::foreground()),
            Span::styled(right(&compact(session.usage.total()), 9), surface::quiet()),
            Span::styled(
                right(&age(session.last_active_at_ms, summary.today), 14),
                surface::quiet(),
            ),
        ];
        lines.push(choice(spans, index == analytics.detail_selected, width));
    }
    lines
}

/// The last part of a workspace path, to tell sessions apart across workspaces.
fn workspace_name(cwd: Option<&str>) -> Option<String> {
    let name = std::path::Path::new(cwd?).file_name()?.to_string_lossy();
    Some(safe_text(&name))
}

fn age(last_active_at_ms: u64, today: u64) -> String {
    let day = last_active_at_ms / 86_400_000;
    match today.saturating_sub(day) {
        0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        days @ 2..7 => format!("{days} days ago"),
        _ => {
            let (month, date) = month(day);
            format!("{} {date}", month.to_lowercase())
        }
    }
}

/// One row per session and day, for a spreadsheet.
pub(super) fn csv(summary: &Summary, range: Range) -> String {
    let mut out = String::from(
        "date,session,title,model,input,cache_read,cache_write,output,web_searches,cost,currency\n",
    );
    let quote = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    for session in &summary.sessions {
        let currency = session.currency.as_deref().unwrap_or("");
        for day in days_in_range(session, summary, range) {
            let (year, month, date) = civil(day.day);
            out.push_str(&format!(
                "{year:04}-{month:02}-{date:02},{},{},{},{},{},{},{},{},{},{}\n",
                quote(&session.session_id),
                quote(&safe_text(session.title.as_deref().unwrap_or(""))),
                quote(&session.model),
                day.usage.input_tokens,
                day.usage.cache_read_tokens,
                day.usage.cache_creation_tokens,
                day.usage.output_tokens,
                day.usage.web_search_requests,
                day.cost
                    .map_or_else(String::new, |cost| format!("{cost:.6}")),
                quote(currency),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(day: u64, input: u64, cost: Option<f64>) -> Day {
        Day {
            day,
            usage: Usage::new(input, input / 10),
            cost,
        }
    }

    fn summary() -> Summary {
        let session = |id: &str, model: &str, days: Vec<Day>| SessionSummary {
            session_id: id.to_owned(),
            title: Some(format!("Session {id}")),
            model: model.to_owned(),
            last_active_at_ms: 20_430 * 86_400_000,
            currency: Some("USD".to_owned()),
            cwd: Some(format!(
                "/work/{}",
                if id == "b" { "site" } else { "snout" }
            )),
            days,
        };
        Summary {
            today: 20_430,
            sessions: vec![
                session(
                    "a",
                    "google/gemini-4-hydrogen",
                    vec![day(20_429, 1_000, Some(1.0)), day(20_430, 500, Some(0.5))],
                ),
                session(
                    "b",
                    "anthropic/claude-sonnet-4-6",
                    vec![day(20_428, 2_000, Some(2.5))],
                ),
                session("c", "qwen/qwen3-coder-next", vec![day(20_430, 9_000, None)]),
                session(
                    "d",
                    "google/gemini-4-hydrogen",
                    vec![day(20_400, 100, Some(0.1))],
                ),
            ],
        }
    }

    #[test]
    fn w_widens_the_scope_and_rows_name_their_workspace() {
        let mut analytics = Analytics {
            load: Load::Ready(summary()),
            ..Analytics::default()
        };
        let text = |analytics: &Analytics| {
            let (lines, keys) = lines(analytics, 120, 30);
            let mut text: Vec<String> = lines.iter().map(ToString::to_string).collect();
            text.push(keys.line().to_string());
            text
        };
        let workspace = text(&analytics);
        assert!(
            workspace
                .iter()
                .any(|line| line.starts_with("THIS WORKSPACE · "))
        );
        assert!(workspace.last().unwrap().contains("w all workspaces"));

        assert!(matches!(
            analytics.key(crossterm::event::KeyCode::Char('w')),
            Action::Reload
        ));
        assert_eq!(analytics.scope, Scope::All);
        assert!(analytics.needs_load());
        assert!(
            text(&analytics)
                .iter()
                .any(|line| line.contains("every workspace"))
        );

        analytics.load = Load::Ready(summary());
        let all = text(&analytics);
        assert!(all.iter().any(|line| line.starts_with("ALL WORKSPACES · ")));
        assert!(all.last().unwrap().contains("w this workspace"));
        analytics.key(crossterm::event::KeyCode::Enter);
        let detail = text(&analytics);
        assert!(
            detail.iter().any(|line| line.contains("Session b · site")),
            "{detail:#?}"
        );
        assert!(matches!(
            analytics.key(crossterm::event::KeyCode::Enter),
            Action::Resume { cwd: Some(cwd), .. } if cwd == "/work/site"
        ));
    }

    #[test]
    fn models_rank_by_spend_and_respect_the_range() {
        let summary = summary();
        let week = model_rows(&summary, Range::Week);
        let names: Vec<_> = week.iter().map(|row| row.model.as_str()).collect();
        assert_eq!(
            names,
            [
                "anthropic/claude-sonnet-4-6",
                "google/gemini-4-hydrogen",
                "qwen/qwen3-coder-next"
            ]
        );
        assert_eq!(week[1].sessions, 1);
        assert_eq!(week[2].cost, None);
        let all = model_rows(&summary, Range::All);
        let gemini = all.iter().find(|row| row.model.contains("gemini")).unwrap();
        assert_eq!(gemini.sessions, 2);
        assert!((gemini.cost.unwrap() - 1.6).abs() < 1e-9);
        let today = model_rows(&summary, Range::Today);
        assert_eq!(today.len(), 2);
    }

    #[test]
    fn dates_and_ranges_read_like_a_calendar() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_434), (2025, 12, 12));
        assert_eq!(span_label(20_428, 20_434), "DEC 6 – 12");
        assert_eq!(span_label(20_420, 20_426), "NOV 28 – DEC 4");
        assert_eq!(WEEKDAYS[(20_434 % 7) as usize], "Fri");
        assert_eq!(Range::Week.step(true), Range::Month);
        assert_eq!(Range::Today.step(false), Range::Today);
        assert_eq!(Range::All.step(true), Range::All);
    }

    #[test]
    fn the_overview_and_detail_fit_the_panel() {
        let mut analytics = Analytics {
            load: Load::Ready(summary()),
            ..Analytics::default()
        };
        for width in [60_u16, 96, 140] {
            let (lines, _) = lines(&analytics, width, 30);
            assert!(
                lines.iter().all(|line| line.width() <= usize::from(width)),
                "{width}"
            );
            let text: Vec<String> = lines.iter().map(ToString::to_string).collect();
            assert!(
                text.iter().any(|line| line.contains("claude-sonnet-4-6")),
                "{width}"
            );
            assert!(text.iter().any(|line| line.contains("no price")));
        }
        assert!(matches!(
            analytics.key(crossterm::event::KeyCode::Enter),
            Action::None
        ));
        assert_eq!(
            analytics.detail.as_deref(),
            Some("anthropic/claude-sonnet-4-6")
        );
        let (lines, _) = lines(&analytics, 96, 30);
        assert!(lines.iter().all(|line| line.width() <= 96));
        assert!(matches!(
            analytics.key(crossterm::event::KeyCode::Enter),
            Action::Resume { ref id, .. } if id == "b"
        ));
        analytics.key(crossterm::event::KeyCode::Backspace);
        assert!(analytics.detail.is_none());
    }

    #[test]
    fn csv_quotes_text_and_lists_each_day() {
        let csv = csv(&summary(), Range::Week);
        let lines: Vec<_> = csv.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[1].starts_with("2025-12-07,\"a\",\"Session a\""));
        assert!(lines.iter().any(|line| line.ends_with(",,\"USD\"")));
    }
}
