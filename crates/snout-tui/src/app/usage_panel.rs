use ratatui::{
    Frame,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};
use snout_core::{SessionUsage, Usage};

use super::analytics::{Action as AnalyticsAction, Analytics};
use super::status_line::model_alias;
use crate::acp::{Client, TurnRecord};
use crate::surface::{self, Rgb};
use crate::text::safe_text;
use crate::ui::{
    chart::{Column, Columns},
    gauge::{Gauge, Level, percent},
    keys::Keys,
    lamp::swatch,
    number::{compact, money, share},
    pane::Pane,
    section::{columns, heading, heading_with, pad_between},
    stacked::stacked,
    table::{cell, right},
    tabs::tabs,
};

/// The Usage and Analytics tabs of `/usage`.
pub(super) struct UsagePanel {
    pub tab: Tab,
    pub analytics: Analytics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    Usage,
    Analytics,
}

impl UsagePanel {
    pub fn new(tab: Tab) -> Self {
        Self {
            tab,
            analytics: Analytics::default(),
        }
    }
}

impl super::App<'_> {
    /// Keys for `/usage`. Tab switches tabs and loads Analytics the first time.
    pub(super) async fn usage_key(
        &mut self,
        code: crossterm::event::KeyCode,
    ) -> anyhow::Result<()> {
        use crossterm::event::KeyCode;
        let super::Panel::Usage(panel) = &mut self.panel else {
            return Ok(());
        };
        let action = match panel.tab {
            Tab::Usage => match code {
                KeyCode::Esc | KeyCode::Enter => AnalyticsAction::Close,
                KeyCode::Tab | KeyCode::BackTab => AnalyticsAction::Usage,
                KeyCode::Char('c') => AnalyticsAction::Copy(usage_text(self.client.as_ref())),
                _ => AnalyticsAction::None,
            },
            Tab::Analytics => panel.analytics.key(code),
        };
        match action {
            AnalyticsAction::None => {}
            AnalyticsAction::Close => self.panel = super::Panel::Compose,
            AnalyticsAction::Copy(text) => self.copy_text(Some(&text)),
            AnalyticsAction::Resume { id, model, cwd } => {
                // A session resumes in the workspace it ran in, so one from
                // another workspace is opened from there instead.
                let here = self.options.workspace.canonicalize().ok();
                let elsewhere = cwd
                    .as_deref()
                    .map(std::path::Path::new)
                    .filter(|cwd| here.as_deref().is_some_and(|here| here != *cwd));
                if let Some(cwd) = elsewhere {
                    let place = super::header::workspace_label(cwd);
                    self.flash(format!(
                        "This session ran in {place}. Start Snout there to resume it"
                    ));
                    return Ok(());
                }
                self.panel = super::Panel::Compose;
                self.open_saved_session(&id, &model).await;
            }
            AnalyticsAction::Reload => self.load_analytics().await?,
            AnalyticsAction::Usage => {
                panel.tab = match panel.tab {
                    Tab::Usage => Tab::Analytics,
                    Tab::Analytics => Tab::Usage,
                };
                if panel.tab == Tab::Analytics && panel.analytics.needs_load() {
                    self.load_analytics().await?;
                }
            }
        }
        Ok(())
    }
}

impl super::App<'_> {
    /// Ask the host for the Analytics summary in the tab's scope.
    async fn load_analytics(&mut self) -> anyhow::Result<()> {
        let super::Panel::Usage(panel) = &mut self.panel else {
            return Ok(());
        };
        let Some(client) = self.client.as_mut() else {
            return Ok(());
        };
        let cwd = self.options.workspace.to_string_lossy().into_owned();
        let id = client
            .request(
                super::analytics::USAGE_SUMMARY_REQUEST,
                serde_json::json!({
                    "cwd": cwd,
                    "sinceMs": 0,
                    "allWorkspaces": panel.analytics.scope.all(),
                }),
            )
            .await?;
        panel.analytics.load = super::analytics::Load::Loading(id);
        Ok(())
    }
}

/// Token colors, borrowed from the syntax palette so they never read as
/// state: input is beam, cache read is type, cache write is keyword, and
/// output is number.
pub(super) fn token_colors() -> [Rgb; 4] {
    let palette = surface::palette();
    [
        palette.beam,
        palette.syntax.kind,
        palette.syntax.keyword,
        palette.syntax.number,
    ]
}

pub(super) fn tab_strip(selected: Tab, meta: Vec<Span<'static>>, width: u16) -> [Line<'static>; 2] {
    let index = usize::from(selected == Tab::Analytics);
    let [mut labels, rule] = tabs(&["Usage", "Analytics"], index, width);
    let used = labels.width();
    let meta_width: usize = meta.iter().map(Span::width).sum();
    if used + meta_width + 4 <= usize::from(width) {
        let mut spans = labels.spans;
        pad_between(&mut spans, meta, width);
        labels = Line::from(spans);
    }
    [labels, rule]
}

pub(super) fn render(
    frame: &mut Frame<'_>,
    client: Option<&Client>,
    panel: &UsagePanel,
    provider: &str,
) {
    match panel.tab {
        Tab::Usage => {
            let width = frame.area().width.saturating_sub(4);
            let lines = usage_lines(client, width);
            let pane = Pane::new("").keys(Keys::new(&[
                ("⇥", "analytics"),
                ("c", "copy as text"),
                ("esc", "close"),
            ]));
            let area = pane.area(frame.area(), lines.len() as u16);
            let body = pane.render(frame, area);
            frame.render_widget(Paragraph::new(lines), body);
        }
        Tab::Analytics => super::analytics::render(frame, &panel.analytics, provider),
    }
}

fn session_meta(client: &Client) -> Vec<Span<'static>> {
    let mut parts = Vec::new();
    if let Some(title) = &client.title {
        parts.push(surface::fit(&safe_text(title), 32));
    }
    parts.push(safe_text(model_alias(&client.model)));
    if !client.turns.is_empty() {
        let turns = client.turns.len();
        parts.push(format!("{turns} turn{}", if turns == 1 { "" } else { "s" }));
    }
    let minutes = client.opened.elapsed().as_secs() / 60;
    if minutes > 0 {
        parts.push(format!("{minutes} min"));
    }
    vec![Span::styled(parts.join(" · "), surface::quiet())]
}

/// The Usage tab: context, where the tokens went, and what they cost.
pub(super) fn usage_lines(client: Option<&Client>, width: u16) -> Vec<Line<'static>> {
    let meta = client.map(session_meta).unwrap_or_default();
    let [labels, rule] = tab_strip(Tab::Usage, meta, width);
    let mut lines = vec![labels, rule, Line::default()];
    let Some(usage) = client.and_then(|client| client.usage.as_ref()) else {
        lines.push(Line::styled(
            "Usage appears after the first turn finishes.",
            surface::quiet(),
        ));
        return lines;
    };
    let bar = usize::from(width).saturating_sub(32).clamp(8, 72) as u16;
    lines.extend(context_lines(usage, bar, width));
    lines.push(Line::default());
    lines.extend(token_lines(usage, bar, width));
    lines.push(Line::default());
    let turns = client.map_or(&[][..], |client| client.turns.as_slice());
    lines.extend(cost_lines(usage, turns, width));
    lines.push(Line::default());
    lines.push(Line::styled(
        surface::fit(
            "Estimated from published prices. Your provider's bill is the record.",
            usize::from(width),
        ),
        surface::quiet(),
    ));
    lines
}

fn context_lines(usage: &SessionUsage, bar: u16, width: u16) -> Vec<Line<'static>> {
    let Some(context) = usage.context else {
        return vec![
            heading("context"),
            Line::styled(
                "Shown after the first turn of this session.",
                surface::quiet(),
            ),
        ];
    };
    let Some(size) = context.size.map(u64::from) else {
        return vec![
            heading("context"),
            Line::from(vec![
                Span::styled(
                    format!("about {} tokens", compact(context.used)),
                    surface::foreground(),
                ),
                Span::styled(
                    "  This model's context window is unknown.",
                    surface::quiet(),
                ),
            ]),
        ];
    };
    let used = percent(context.used, size).unwrap_or(0);
    let mut row = Gauge::level(used, bar).bar();
    row.push(Span::styled(
        format!("  {} of {}", compact(context.used), compact(size)),
        surface::foreground(),
    ));
    let mut style = ratatui::style::Style::new();
    if surface::color_enabled() {
        style = style.fg(surface::rgb(Level::of(used).color()));
    }
    row.push(Span::styled(
        format!("   {used}%"),
        style.add_modifier(Modifier::BOLD),
    ));
    vec![
        heading_with(
            "context",
            vec![Span::styled(
                format!("window {}", compact(size)),
                surface::quiet(),
            )],
            width,
        ),
        Line::from(row),
    ]
}

fn token_parts(usage: Usage) -> [(&'static str, u64); 4] {
    [
        ("input", usage.input_tokens),
        ("cache read", usage.cache_read_tokens),
        ("cache write", usage.cache_creation_tokens),
        ("output", usage.output_tokens),
    ]
}

fn token_lines(usage: &SessionUsage, bar: u16, width: u16) -> Vec<Line<'static>> {
    let all = usage.turns.merge(usage.compaction);
    let total = all.total();
    let colors = token_colors();
    let parts = token_parts(all);
    let mut lines = vec![heading_with(
        "tokens",
        vec![Span::styled(
            format!("{} this session", compact(total)),
            surface::quiet(),
        )],
        width,
    )];
    let mut row = stacked(
        &parts
            .iter()
            .zip(colors)
            .map(|((_, value), color)| (*value, color))
            .collect::<Vec<_>>(),
        bar,
    );
    let input = all.input_tokens + all.cache_read_tokens + all.cache_creation_tokens;
    if all.cache_read_tokens > 0 {
        let cached = share(all.cache_read_tokens, input);
        let room = usize::from(width).saturating_sub(usize::from(bar));
        if let Some(caption) = [
            format!("  {cached}% of input came from cache"),
            format!("  {cached}% cached"),
        ]
        .into_iter()
        .find(|caption| caption.chars().count() <= room)
        {
            row.push(Span::styled(caption, surface::quiet()));
        }
    }
    lines.push(Line::from(row));
    lines.push(Line::default());
    for ((name, value), color) in parts.into_iter().zip(colors) {
        let mut spans = vec![
            swatch(color, true),
            Span::styled(format!(" {}", cell(name, 12)), surface::foreground()),
            Span::styled(right(&group(value), 12), surface::foreground()),
            Span::styled(
                right(&format!("{}%", share(value, total)), 6),
                surface::quiet(),
            ),
        ];
        if name == "cache read" && value > 0 && usize::from(width) >= 64 {
            spans.push(Span::styled(
                "   billed at the cache rate",
                surface::quiet(),
            ));
        }
        lines.push(Line::from(spans));
    }
    if all.web_search_requests > 0 {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(cell("web search", 12), surface::foreground()),
            Span::styled(
                right(&all.web_search_requests.to_string(), 12),
                surface::foreground(),
            ),
            Span::styled("  requests", surface::quiet()),
        ]));
    }
    lines
}

/// Digits grouped in threes: 48,214.
pub(super) fn group(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

fn cost_lines(usage: &SessionUsage, turns: &[TurnRecord], width: u16) -> Vec<Line<'static>> {
    let half = width / 2;
    let left_width = usize::from(half).min(34);
    let mut left: Vec<Line<'static>> = vec![heading("cost")];
    match &usage.cost {
        Some(cost) => left.push(Line::from(vec![
            Span::styled(
                money(cost.amount, &cost.currency),
                surface::foreground().add_modifier(Modifier::BOLD),
            ),
            Span::styled("  estimated", surface::quiet()),
        ])),
        None => left.push(Line::styled("no price for this model", surface::quiet())),
    }
    left.push(Line::default());
    let currency = usage
        .cost
        .as_ref()
        .map_or("USD", |cost| cost.currency.as_str())
        .to_owned();
    if let Some(turn) = &usage.last_turn {
        let cost = turn
            .cost
            .as_ref()
            .map_or_else(|| "—".to_owned(), |cost| money(cost.amount, &cost.currency));
        left.push(row("last turn", &cost));
        let tokens = turn.generation.merge(turn.compaction).total();
        left.push(row("its tokens", &compact(tokens)));
    }
    let compaction = usage.compaction.total();
    if compaction > 0 {
        left.push(row(
            "compaction",
            &format!("{} tokens", compact(compaction)),
        ));
    }

    // Cost per turn, scaled to the most expensive one.
    let mut right_lines: Vec<Line<'static>> = Vec::new();
    let priced: Vec<f64> = turns.iter().filter_map(|turn| turn.cost).collect();
    if usize::from(width) >= 64 && priced.len() >= 2 {
        // Columns are one cell with a one-cell gap; leave room for the caption.
        let room = usize::from(width).saturating_sub(left_width + 2 + "   last 999 turns".len());
        let count = priced.len().min(room.div_ceil(2)).max(1);
        let recent = &priced[priced.len() - count..];
        let peak = recent.iter().copied().fold(0.0_f64, f64::max);
        let palette = surface::palette();
        let chart = Columns {
            columns: recent
                .iter()
                .map(|cost| Column {
                    parts: vec![(
                        *cost,
                        if *cost == peak {
                            palette.foreground
                        } else {
                            palette.muted
                        },
                    )],
                    label: String::new(),
                    strong: false,
                })
                .collect(),
            rows: 2,
            width: 1,
            gap: 1,
            peak: None,
        };
        let mut bars = chart.lines();
        let caption = format!("   last {count} turns");
        if let Some(bottom) = bars.get_mut(1) {
            bottom.push_span(Span::styled(caption, surface::quiet()));
        }
        let mut sorted = recent.to_vec();
        sorted.sort_by(f64::total_cmp);
        let median = sorted[sorted.len() / 2];
        right_lines.push(heading("per turn"));
        right_lines.extend(bars.into_iter().take(2));
        right_lines.push(Line::default());
        right_lines.push(row("most", &money(peak, &currency)));
        right_lines.push(row("median", &money(median, &currency)));
        if let Some(last) = recent.last() {
            right_lines.push(row("last", &money(*last, &currency)));
        }
    }
    columns(&left, &right_lines, left_width, 2)
}

fn row(label: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(cell(label, 11), surface::quiet()),
        Span::styled(value.to_owned(), surface::foreground()),
    ])
}

/// The Usage tab as plain text, for the clipboard.
pub(super) fn usage_text(client: Option<&Client>) -> String {
    usage_lines(client, 80)
        .iter()
        .skip(3)
        .map(|line| line.to_string().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use snout_core::{CostEstimate, SessionContextUsage, TurnUsage};

    use super::*;

    fn usage() -> SessionUsage {
        SessionUsage {
            turns: Usage::new(48_214, 11_402).with_cache(61_832, 6_310),
            compaction: Usage::default(),
            context: Some(SessionContextUsage {
                used: 62_100,
                size: Some(200_000),
            }),
            cost: Some(CostEstimate::new("USD", 0.18)),
            last_turn: Some(TurnUsage {
                generation: Usage::new(1_000, 200),
                compaction: Usage::default(),
                cost: Some(CostEstimate::new("USD", 0.012)),
            }),
        }
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect()
    }

    #[test]
    fn the_usage_tab_shows_context_tokens_and_cost() {
        let usage = usage();
        let width = 96;
        let bar = usize::from(width).saturating_sub(32).clamp(8, 72) as u16;
        let context = text(&context_lines(&usage, bar, width));
        assert!(context[0].starts_with("CONTEXT"));
        assert!(context[0].ends_with("window 200.0k"));
        assert!(context[1].ends_with("62.1k of 200.0k   31%"));
        let tokens = text(&token_lines(&usage, bar, width));
        assert!(tokens[0].ends_with("127.8k this session"));
        assert!(tokens[1].ends_with("53% of input came from cache"));
        assert_eq!(tokens[3], "■ input             48,214   37%");
        assert!(tokens[4].ends_with("billed at the cache rate"));
        let cost = text(&cost_lines(&usage, &[], width));
        assert_eq!(cost[1], "$0.18  estimated");
        assert_eq!(cost[3], "last turn  $0.012");
    }

    #[test]
    fn every_usage_line_fits_narrow_and_wide_panels() {
        let usage = usage();
        for width in [40_u16, 60, 96, 140] {
            let bar = usize::from(width).saturating_sub(32).clamp(8, 72) as u16;
            let turns: Vec<_> = (1..30)
                .map(|turn| TurnRecord {
                    usage: Usage::new(turn, turn),
                    cost: Some(turn as f64 / 1000.0),
                })
                .collect();
            for line in context_lines(&usage, bar, width)
                .iter()
                .chain(&token_lines(&usage, bar, width))
                .chain(&cost_lines(&usage, &turns, width))
            {
                assert!(
                    line.width() <= usize::from(width).max(48),
                    "{width}: {line}"
                );
            }
        }
    }

    #[test]
    fn an_unpriced_model_says_so() {
        let mut usage = usage();
        usage.cost = None;
        let cost = text(&cost_lines(&usage, &[], 80));
        assert_eq!(cost[1], "no price for this model");
        assert_eq!(group(1_234_567), "1,234,567");
        assert_eq!(group(12), "12");
    }
}
