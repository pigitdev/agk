use std::time::Instant;

use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::plans::{PlanCounts, plan_glyph_style};
use super::workflows::StatusField;
use super::{App, Panel};
use crate::acp::Client;
use crate::bindings::Action;
use crate::surface::{self, Tone};
use crate::text::{safe_text, width::display_width};
use crate::ui::{
    gauge::{Gauge, Level, percent},
    keys::Keys,
    lamp::{lamp, pips},
    number::{compact, money},
    section::pad_between,
};

/// Reasoning effort as the status line shows it: a label and how many of
/// five pips it fills.
pub(super) fn effort(client: &Client) -> (&str, usize) {
    match client.selected("effort").and_then(|value| value.as_str()) {
        Some("minimal") => ("minimal", 1),
        Some("low") => ("low", 2),
        Some("medium") => ("medium", 3),
        Some("high") => ("high", 4),
        Some("xhigh") => ("extra high", 5),
        Some("max") => ("max", 5),
        Some("off") | None => ("default", 0),
        Some(value) => (value, 3),
    }
}

pub(super) fn model_alias(model: &str) -> &str {
    model.split_once('/').map_or(model, |(_, alias)| alias)
}

/// The permission mode's lamp label and tone.
pub(super) fn permission(client: &Client) -> Option<(&'static str, Tone)> {
    match client.selected("tools").and_then(|value| value.as_str()) {
        Some("auto") => Some(("AUTO", Tone::Ok)),
        Some("configured" | "manual") => Some(("ASK", Tone::Accent)),
        Some("read-only") => Some(("READ ONLY", Tone::Beam)),
        Some("none") => Some(("NO TOOLS", Tone::Muted)),
        _ => None,
    }
}

/// What the permission mode lets Snout do, in one plain line.
pub(super) fn permission_meaning(client: &Client) -> &'static str {
    match client.selected("tools").and_then(|value| value.as_str()) {
        Some("auto") => "edits in this workspace run without asking",
        Some("configured" | "manual") => "Snout asks before edits and commands",
        Some("read-only") => "Snout reads files and never edits them",
        Some("none") => "Snout answers without using tools",
        _ => "",
    }
}

pub(super) fn context_percent(client: &Client) -> Option<u64> {
    let context = client.usage.as_ref()?.context?;
    percent(context.used, u64::from(context.size?))
}

/// Tokens the conversation holds when the model's window is unknown.
fn context_tokens(client: &Client) -> Option<u64> {
    let context = client.usage.as_ref()?.context?;
    context.size.is_none().then_some(context.used)
}

/// The status line: permission lamp, model, effort, and on the right the
/// workspace and branch, the context gauge, and the session's cost.
pub(super) fn render(frame: &mut Frame<'_>, app: &App<'_>, area: Rect, focused: bool) {
    frame.buffer_mut().set_style(area, surface::status_line());
    let Some(client) = &app.client else {
        let mut spans = vec![
            Span::raw(" "),
            Span::styled("/accounts", surface::foreground()),
            Span::styled(" to choose a provider", surface::quiet()),
        ];
        let plan_chip = plan_status_spans(app.plans.counts());
        if !plan_chip.is_empty() {
            spans.push(Span::raw("   "));
            spans.extend(plan_chip);
        }
        let line = Line::from(spans);
        frame.render_widget(Paragraph::new(line), area);
        return;
    };
    let flashed = app.mode_flash.is_some_and(|until| Instant::now() < until);
    let plans = app.plans.counts();
    let goal = goal_chip(client, &app.plans.runs);
    let line = match &app.status_line.fields {
        Some(fields) => custom(app, client, fields, flashed, area.width),
        None => standard(
            client,
            account_name(app).as_deref(),
            (&app.workspace_label, app.branch.as_deref()),
            (plans, app.plans.ships.chip(), goal),
            flashed,
            focused,
            area.width,
        ),
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn plan_status_spans(plans: PlanCounts) -> Vec<Span<'static>> {
    if plans.total == 0 {
        return Vec::new();
    }
    if plans.needs_you > 0 {
        let text = if plans.needs_you == 1 {
            " 1 plan needs you".to_owned()
        } else {
            format!(" {} plans need you", plans.needs_you)
        };
        vec![
            Span::styled("▪", surface::accent_plain()),
            Span::styled(text, surface::quiet()),
        ]
    } else if plans.working > 0 {
        let text = if plans.working == 1 {
            " 1 plan at work".to_owned()
        } else {
            format!(" {} plans at work", plans.working)
        };
        vec![
            Span::styled("▪", super::plans::running_square_style()),
            Span::styled(text, surface::quiet()),
        ]
    } else {
        let text = if plans.total == 1 {
            " 1 plan".to_owned()
        } else {
            format!(" {} plans", plans.total)
        };
        vec![
            Span::styled("◇", plan_glyph_style()),
            Span::styled(text, surface::quiet()),
        ]
    }
}

/// The account in use, when the model alone does not say which: it was
/// added in `/accounts`, or another listed account speaks the same API.
fn account_name(app: &App<'_>) -> Option<String> {
    let accounts = &app.options.accounts;
    let active = accounts.get(app.active)?;
    let shared = accounts
        .iter()
        .filter(|account| account.listed && account.kind == active.kind)
        .map(|account| account.name.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        > 1;
    (active.saved || shared).then(|| safe_text(&active.name))
}

fn mode_lamp(client: &Client, flashed: bool) -> Option<Span<'static>> {
    // Planning takes the mode's place: nothing changes until it starts.
    if client.planning {
        return Some(planning_lamp());
    }
    let (label, tone) = permission(client)?;
    let mut lamp = lamp(label, tone);
    if flashed {
        lamp.style = lamp.style.add_modifier(Modifier::REVERSED);
    }
    Some(lamp)
}

/// PLANNING, in the plans' colour on its own tint.
fn planning_lamp() -> Span<'static> {
    let style = plan_glyph_style();
    let style = match style.fg {
        Some(ratatui::style::Color::Rgb(red, green, blue)) => {
            let ground = surface::blend((red, green, blue), surface::palette().background, 0.18);
            style.bg(surface::rgb(ground))
        }
        _ => style.add_modifier(Modifier::REVERSED),
    };
    Span::styled(" PLANNING ", style.add_modifier(Modifier::BOLD))
}

fn effort_spans(client: &Client, label: bool) -> Vec<Span<'static>> {
    if client.planning {
        let hint = if label {
            "reads only · nothing changes until you start"
        } else {
            "reads only"
        };
        return vec![Span::styled(hint, surface::quiet())];
    }
    let (name, filled) = effort(client);
    let mut spans = vec![Span::styled("effort ", surface::quiet())];
    spans.extend(pips(filled, 5));
    if label {
        spans.push(Span::styled(format!(" {name}"), surface::quiet()));
    }
    spans
}

fn context_spans(client: &Client, cells: u16) -> Vec<Span<'static>> {
    // Without the model's window there is no share to draw, only a count.
    if let Some(tokens) = context_tokens(client) {
        let mut spans = Vec::new();
        if cells > 0 {
            spans.push(Span::styled("context ", surface::quiet()));
        }
        spans.push(Span::styled(
            format!("~{}", compact(tokens)),
            surface::foreground(),
        ));
        return spans;
    }
    let percent = context_percent(client).unwrap_or(0);
    let level = Level::of(percent);
    let mut spans = Vec::new();
    if cells > 0 {
        spans.push(Span::styled("context ", surface::quiet()));
        spans.extend(Gauge::level(percent, cells).thin());
        spans.push(Span::raw(" "));
    }
    let mut style = ratatui::style::Style::new().fg(surface::rgb(level.color()));
    if !surface::color_enabled() {
        style = ratatui::style::Style::new();
    }
    if level != Level::Calm {
        style = style.add_modifier(Modifier::BOLD);
    }
    spans.push(Span::styled(format!("{percent:>3}%"), style));
    spans
}

fn cost_spans(client: &Client) -> Vec<Span<'static>> {
    client
        .usage
        .as_ref()
        .and_then(|usage| usage.cost.as_ref())
        .map(|cost| {
            vec![
                Span::raw("   "),
                Span::styled(money(cost.amount, &cost.currency), surface::quiet()),
            ]
        })
        .unwrap_or_default()
}

fn width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// Cells the workspace keeps before the status line drops it.
const PLACE_CELLS: usize = 12;

/// Who works the session's goal (RFC-123): `◎ goal` here, or the plan
/// that carries it and how far it is.
fn goal_chip(
    client: &Client,
    runs: &std::collections::HashMap<String, agenkitty_core::plan::PlanRunStatus>,
) -> Vec<Span<'static>> {
    use agenkitty_core::plan::{RunState, TaskRunState};
    if client.goal.is_none() {
        return Vec::new();
    }
    let mut spans = vec![
        Span::styled("◎", surface::accent_plain()),
        Span::styled(" goal", surface::quiet()),
    ];
    let Some(slug) = &client.goal_plan else {
        return spans;
    };
    let status = runs.get(slug);
    let how = match status {
        Some(status) if !status.cards.is_empty() => {
            spans.push(Span::styled(" · plan needs you", surface::accent_plain()));
            return spans;
        }
        Some(status) if status.state == RunState::Running && !status.tasks.is_empty() => {
            let taken = status
                .tasks
                .iter()
                .filter(|task| task.state == TaskRunState::Taken)
                .count();
            format!(" · plan · {taken} of {}", status.tasks.len())
        }
        Some(status) if status.state != RunState::Running => " · plan · paused".to_owned(),
        _ => " · plan".to_owned(),
    };
    spans.push(Span::styled(how, surface::quiet()));
    spans
}

fn standard(
    client: &Client,
    account: Option<&str>,
    (path, branch): (&str, Option<&str>),
    (plans, ship, goal): (PlanCounts, Vec<Span<'static>>, Vec<Span<'static>>),
    flashed: bool,
    focused: bool,
    cells: u16,
) -> Line<'static> {
    let total = usize::from(cells);
    let model = safe_text(model_alias(&client.model));
    let lamp = mode_lamp(client, flashed);
    let mut plan_chip = plan_status_spans(plans);
    if !ship.is_empty() {
        if !plan_chip.is_empty() {
            plan_chip.push(Span::raw("   "));
        }
        plan_chip.extend(ship);
    }
    // A session with a goal keeps working until it holds, or a plan does.
    if !goal.is_empty() {
        if !plan_chip.is_empty() {
            plan_chip.push(Span::raw("   "));
        }
        plan_chip.extend(goal);
    }
    let place_width = display_width(path) + branch.map_or(0, |branch| display_width(branch) + 3);
    // Try the full line first, then give up pieces from the least needed.
    for (effort, label, gauge, cost, place, show_plans) in [
        (true, true, 20, true, true, true),
        (true, true, 12, true, true, true),
        (true, false, 12, true, true, true),
        (true, false, 12, true, false, true),
        (true, false, 8, false, false, true),
        (false, false, 8, false, false, true),
        (false, false, 0, true, false, true),
        (false, false, 0, false, false, true),
        (false, false, 0, false, false, false),
    ] {
        let mut left = vec![Span::raw(" ")];
        if let Some(lamp) = &lamp {
            left.push(lamp.clone());
            left.push(Span::raw(" "));
        }
        let left_fixed = width(&left);
        let mut right = context_spans(client, gauge);
        if cost {
            right.extend(cost_spans(client));
        }
        right.push(Span::raw(" "));
        let effort = if effort && focused {
            let mut spans = vec![Span::raw("   ")];
            spans.extend(effort_spans(client, label));
            spans
        } else {
            Vec::new()
        };
        let plans_spans = if show_plans && !plan_chip.is_empty() {
            let mut spans = vec![Span::raw("   ")];
            spans.extend(plan_chip.clone());
            spans
        } else {
            Vec::new()
        };
        let fixed = left_fixed + width(&effort) + width(&plans_spans) + width(&right) + 1;
        let mut room = total.saturating_sub(fixed);
        if room < display_width(&model).min(12) && (gauge > 0 || show_plans) {
            continue;
        }
        if let Some(account) = account {
            let label = format!("{account} · ");
            if room >= display_width(&label) + display_width(&model) {
                room -= display_width(&label);
                left.push(Span::styled(
                    account.to_owned(),
                    if focused {
                        surface::foreground()
                    } else {
                        surface::quiet()
                    },
                ));
                left.push(Span::styled(" · ", surface::quiet()));
            }
        }
        if place && focused {
            let spare = room.saturating_sub(display_width(&model) + 3);
            if spare < place_width.min(PLACE_CELLS) {
                continue;
            }
            room -= spare + 3;
            let mut spans = super::header::place_spans(path, branch, spare);
            spans.push(Span::raw("   "));
            spans.extend(right);
            right = spans;
        }
        let model_style = if focused {
            surface::foreground().add_modifier(Modifier::BOLD)
        } else {
            surface::quiet()
        };
        left.push(Span::styled(surface::fit(&model, room), model_style));
        left.extend(effort);
        left.extend(plans_spans);
        pad_between(&mut left, right, cells);
        return Line::from(left);
    }
    let mut left = vec![Span::raw(" ")];
    left.extend(lamp);
    Line::from(left)
}

fn custom(
    app: &App<'_>,
    client: &Client,
    fields: &[StatusField],
    flashed: bool,
    cells: u16,
) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for field in fields {
        let value: Vec<Span<'static>> = match field {
            StatusField::Provider => vec![Span::styled(
                safe_text(&app.options.accounts[app.active].name),
                surface::accent(),
            )],
            StatusField::Model => vec![Span::styled(
                safe_text(model_alias(&client.model)),
                surface::foreground().add_modifier(Modifier::BOLD),
            )],
            StatusField::Effort => effort_spans(client, true),
            StatusField::Permissions => mode_lamp(client, flashed).into_iter().collect(),
            StatusField::Usage => {
                let mut usage = context_spans(client, 12);
                usage.extend(cost_spans(client));
                usage
            }
            StatusField::Session => {
                vec![Span::styled(safe_text(&client.session), surface::quiet())]
            }
            StatusField::Workspace => super::header::place_spans(
                &app.workspace_label,
                app.branch.as_deref(),
                usize::from(cells),
            ),
        };
        if value.is_empty() {
            continue;
        }
        if spans.len() > 1 {
            spans.push(Span::raw("   "));
        }
        spans.extend(value);
    }
    let line = Line::from(spans);
    if line.width() <= usize::from(cells) {
        return line;
    }
    Line::raw(surface::fit(&line.to_string(), usize::from(cells)))
}

/// The footer row: notices first, then hints for whatever has focus.
/// A panel's key row gives way to a flash, so a panel can say what just
/// happened, such as an account removed or a key refused.
pub(super) fn flash_over_keys(frame: &mut Frame<'_>, app: &App<'_>) {
    let Some(flash) = app
        .flash
        .as_ref()
        .filter(|flash| Instant::now() < flash.expires)
    else {
        return;
    };
    let screen = frame.area();
    if screen.height < 2 {
        return;
    }
    let row = Rect::new(screen.x, screen.bottom() - 1, screen.width, 1);
    frame.render_widget(ratatui::widgets::Clear, row);
    frame.buffer_mut().set_style(row, surface::status_line());
    let text = surface::fit(&format!(" {}", flash.text), usize::from(row.width));
    frame.render_widget(Paragraph::new(text).style(surface::secondary()), row);
}

pub(super) fn footer(frame: &mut Frame<'_>, app: &App<'_>, note: Rect) {
    frame.buffer_mut().set_style(note, surface::status_line());
    if app
        .quit_deadline
        .is_some_and(|deadline| Instant::now() < deadline)
    {
        let reminder = surface::fit(" Ctrl+C again to quit", usize::from(note.width));
        frame.render_widget(Paragraph::new(reminder).style(surface::warning()), note);
        return;
    }
    if let Some(notice) = &app.notice {
        let composing = matches!(app.panel, Panel::Compose) && app.permissions.is_empty();
        let ready =
            app.composer.text().is_empty() && !app.has_attachments() && app.request.is_none();
        let hint = if notice.retryable && app.retry_prompt.is_some() && ready {
            Some(if composing {
                "Ctrl+R Retry"
            } else {
                "Esc, then Ctrl+R"
            })
        } else if composing && !app.is_turn() && !app.slash_open() {
            Some("Esc Dismiss")
        } else {
            None
        };
        notice.render(frame, note, hint);
        return;
    }
    if let Some(flash) = app
        .flash
        .as_ref()
        .filter(|flash| Instant::now() < flash.expires)
    {
        let text = surface::fit(&format!(" {}", flash.text), usize::from(note.width));
        frame.render_widget(Paragraph::new(flash_line(&text)), note);
        return;
    }
    if !app.status.is_empty() {
        let text = surface::fit(&format!(" {}", app.status), usize::from(note.width));
        frame.render_widget(Paragraph::new(text).style(surface::quiet()), note);
        return;
    }
    if matches!(app.panel, Panel::Compose) && app.permissions.is_empty() {
        let blocked = app.blocked_attachments();
        if !blocked.is_empty() {
            let noun = if blocked.len() == 1 {
                "attachment"
            } else {
                "attachments"
            };
            // Before a send it is a warning; after a refused one it says
            // that nothing left.
            let text = if app.refused_send.as_ref() == Some(&blocked) {
                format!("× Nothing sent: {} {noun} can’t go", blocked.len())
            } else {
                format!("× {} {noun} can’t go", blocked.len())
            };
            let outs = Keys::new(&[("/model", "one that reads images"), ("↑", "remove them")]);
            let room =
                usize::from(note.width.saturating_sub(4)).saturating_sub(outs.line().width() + 3);
            let mut spans = vec![
                Span::raw(" "),
                Span::styled(surface::fit(&text, room), surface::fault()),
            ];
            if display_width(&text) <= room {
                spans.push(Span::raw("   "));
                spans.extend(outs.line().spans);
            }
            frame.render_widget(Paragraph::new(Line::from(spans)), note);
            return;
        }
    }
    let (keys, mode) = footer_keys(app);
    let mut spans = vec![Span::raw(" ")];
    let mode_hint = if mode {
        Keys::new(&[(&short(Action::Permissions), "mode")]).line()
    } else {
        Line::default()
    };
    let room = note
        .width
        .saturating_sub(2 + mode_hint.width() as u16 + 3 * u16::from(mode));
    spans.extend(keys.fit(room).spans);
    if mode && note.width >= 40 {
        let mut right = mode_hint.spans;
        right.push(Span::raw(" "));
        pad_between(&mut spans, right, note.width);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), note);
}

/// A flash in the footer: beam text, with a trailing key hint (`   ^Z put
/// back`) drawn as the footer draws keys, the key in the foreground.
fn flash_line(text: &str) -> Line<'static> {
    let mut line = Line::styled(text.to_owned(), surface::secondary());
    if let Some((message, hint)) = text.rsplit_once("   ")
        && let Some((key, action)) = hint.split_once(' ')
    {
        line = Line::from(vec![
            Span::styled(message.to_owned(), surface::secondary()),
            Span::raw("   "),
            Span::styled(key.to_owned(), surface::foreground()),
            Span::styled(format!(" {action}"), surface::quiet()),
        ]);
    }
    line
}

/// The key name an action is bound to, in the footer's short form.
fn short(action: Action) -> String {
    Keys::parse(&action.hint(""))
        .line()
        .to_string()
        .trim()
        .to_owned()
}

/// The footer hints for the current state, and whether the mode key shows.
fn footer_keys(app: &App<'_>) -> (Keys, bool) {
    let palette = short(Action::Palette);
    let calls = short(Action::Calls);
    let transcript = short(Action::Transcript);
    if app.tray_focus.is_some() {
        return (
            Keys::new(&[
                ("←→", "choose"),
                ("⌫", "remove"),
                ("⏎", "preview"),
                ("↓ esc", "back to the draft"),
            ]),
            true,
        );
    }
    if matches!(app.panel, super::Panel::Compose) && app.slash_open() {
        return (
            Keys::new(&[
                ("↑↓", "move"),
                ("⇥", "complete"),
                ("⏎", "run"),
                ("esc", "close"),
            ]),
            true,
        );
    }
    if !app.permissions.is_empty() {
        return (
            Keys::new(&[
                ("←→", "choose"),
                ("⏎", "confirm"),
                ("PgDn", "full details"),
                (&transcript, "transcript"),
            ]),
            true,
        );
    }
    if app.transcript.activity_focused() {
        return (
            Keys::new(&[
                ("↑↓", "calls"),
                ("⏎", "toggle"),
                ("←→", "close/open"),
                ("esc", "back"),
            ]),
            false,
        );
    }
    let composing = matches!(app.panel, Panel::Compose) && app.permissions.is_empty();
    if composing && (app.is_turn() || !app.followups.queued.is_empty()) {
        let queue = &app.followups;
        let mut keys = Vec::new();
        let steering = format!("{} steering", queue.steering.len());
        let queued = format!(
            "{} queued{}",
            queue.queued.len(),
            if queue.paused { ", paused" } else { "" }
        );
        if !queue.steering.is_empty() {
            keys.push(("", steering.as_str()));
        }
        if !queue.queued.is_empty() {
            keys.push(("", queued.as_str()));
        }
        keys.push(("/queue", "manage"));
        if app.is_turn() {
            keys.push(("esc", "interrupt"));
        }
        return (Keys::new(&keys), true);
    }
    if let Some(percent) = app.client.as_ref().and_then(context_percent)
        && percent >= 80
    {
        let used = format!("{percent}% of context used");
        return (
            Keys::new(&[("/compact", "summarize older turns"), ("", used.as_str())]),
            true,
        );
    }
    let welcome = app.transcript.is_empty()
        && app.composer.text().is_empty()
        && app.welcome_sessions.recent("").next().is_some();
    if matches!(app.panel, Panel::Compose) && app.has_attachments() {
        return (
            Keys::new(&[
                ("⏎", "send"),
                ("↑", "attachments"),
                ("@", "file"),
                ("/attach", "image"),
            ]),
            true,
        );
    }
    if welcome {
        return (
            Keys::new(&[
                ("↓", "recent sessions"),
                (&palette, "palette"),
                ("/help", "shortcuts"),
            ]),
            true,
        );
    }
    if app.plans.open && !app.plans.focused {
        let plan_label = if app.plans.is_drafting() {
            "plan (drafting)"
        } else {
            "plan"
        };
        return (
            Keys::new(&[("/", "commands"), (&palette, "palette"), ("^/", plan_label)]),
            true,
        );
    }
    (
        Keys::new(&[
            ("/", "commands"),
            (&palette, "palette"),
            (&calls, "tool calls"),
            (&transcript, "transcript"),
        ]),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_workspace_gives_way_before_the_model() {
        let client = Client::detached("qwen/glm-5.4");
        let place = ("~/RustProjects/agk", Some("main"));
        let line = |cells| {
            let line = standard(
                &client,
                Some("Qwen Personal"),
                place,
                (PlanCounts::default(), Vec::new(), Vec::new()),
                false,
                true,
                cells,
            );
            assert!(line.width() <= usize::from(cells));
            line.to_string()
        };
        let wide = line(120);
        assert!(wide.contains("Qwen Personal · glm-5.4"), "{wide}");
        assert!(
            wide.contains("~/RustProjects/agk · main   context"),
            "{wide}"
        );
        let middle = line(86);
        assert!(middle.contains("glm-5.4"), "{middle}");
        assert!(middle.contains("/agk · main"), "{middle}");
        assert!(!middle.contains("~/RustProjects"), "{middle}");
        let narrow = line(60);
        assert!(narrow.contains("glm-5.4"), "{narrow}");
        assert!(!narrow.contains("main"), "{narrow}");
    }

    #[test]
    fn short_key_names_use_terminal_notation() {
        assert_eq!(short(Action::Palette), "^P");
        assert_eq!(short(Action::Permissions), "⇧⇥");
    }
}
