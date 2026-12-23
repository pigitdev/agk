use ratatui::{
    Frame,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::App;
use super::status_line::{context_percent, effort, model_alias, permission, permission_meaning};
use crate::accounts::AccountAccess;
use crate::surface;
use crate::text::safe_text;
use crate::ui::{
    gauge::{Gauge, Level},
    keys::Keys,
    lamp::{lamp, pips},
    number::{compact, money, share},
    pane::Pane,
    section::{columns, heading},
    table::cell,
};

pub(super) fn access_label(access: AccountAccess, key_file: bool) -> &'static str {
    match access {
        AccountAccess::NoKeyRequired => "no key needed",
        AccountAccess::Environment => "environment",
        AccountAccess::Configured => "env file",
        AccountAccess::Keyring if key_file => "key file",
        AccountAccess::Keyring => "keyring",
        AccountAccess::Session => "this session",
        AccountAccess::MissingKey => "no key",
    }
}

/// A session id short enough for one column: the start and the end.
fn short_id(id: &str) -> String {
    let id = safe_text(id);
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 14 {
        return id;
    }
    let head: String = chars[..6].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// `/status`: what this session is on the left, what it has used on the right.
pub(super) fn lines(app: &App<'_>, width: u16) -> Vec<Line<'static>> {
    let Some(client) = &app.client else {
        return vec![Line::styled("No open session.", surface::quiet())];
    };
    let account = &app.options.accounts[app.active];
    let label = |text: &str| Span::styled(cell(text, 13), surface::quiet());
    let value = |text: String| Span::styled(text, surface::foreground());
    let two_columns = width >= 88;
    let left_width = if two_columns {
        usize::from(width) * 11 / 20
    } else {
        usize::from(width)
    };
    let room = left_width.saturating_sub(15);

    let mut place = app.workspace_label.clone();
    if let Some(branch) = &app.branch {
        place.push_str(" · ");
        place.push_str(branch);
    }
    let (effort_name, filled) = effort(client);
    let mut effort_row = vec![label("Effort")];
    effort_row.extend(pips(filled, 5));
    effort_row.push(Span::styled(
        format!(" {effort_name}"),
        surface::foreground(),
    ));
    let mut permissions = vec![label("Permissions")];
    if let Some((name, tone)) = permission(client) {
        permissions.push(lamp(name, tone));
        permissions.push(Span::styled(
            format!(
                " {}",
                surface::fit(
                    permission_meaning(client),
                    room.saturating_sub(name.len() + 3)
                )
            ),
            surface::quiet(),
        ));
    }
    let mut left = vec![heading("session")];
    if let Some(title) = &client.title {
        left.push(Line::from(vec![
            label("Title"),
            value(surface::fit(&safe_text(title), room)),
        ]));
    }
    left.extend([
        Line::from(vec![label("Session"), value(short_id(&client.session))]),
        Line::from(vec![
            label("Workspace"),
            value(surface::fit_start(&place, room)),
        ]),
        Line::from(vec![
            label("Model"),
            Span::styled(
                surface::fit(&safe_text(model_alias(&client.model)), room / 2),
                surface::foreground().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    " · {} · {}",
                    safe_text(&account.name),
                    access_label(account.access, app.key_file.is_some())
                ),
                surface::quiet(),
            ),
        ]),
        Line::from(effort_row),
        Line::from(permissions),
    ]);

    let mut right = vec![heading("this session")];
    let usage = client.usage.as_ref();
    let gauge = if two_columns { 16 } else { 12 };
    let percent = context_percent(client).unwrap_or(0);
    let mut context = vec![label("context")];
    context.extend(Gauge::level(percent, gauge).bar());
    let mut percent_style = surface::foreground().add_modifier(Modifier::BOLD);
    if surface::color_enabled() {
        percent_style = percent_style.fg(surface::rgb(Level::of(percent).color()));
    }
    context.push(Span::styled(format!("  {percent}%"), percent_style));
    right.push(Line::from(context));
    let all = usage
        .map(|usage| usage.turns.merge(usage.compaction))
        .unwrap_or_default();
    let input = all.input_tokens + all.cache_read_tokens + all.cache_creation_tokens;
    right.push(Line::from(vec![
        label("tokens"),
        value(compact(all.total())),
        Span::styled(
            format!("  {}% cached", share(all.cache_read_tokens, input)),
            surface::quiet(),
        ),
    ]));
    right.push(Line::from(
        match usage.and_then(|usage| usage.cost.as_ref()) {
            Some(cost) => vec![
                label("cost"),
                value(money(cost.amount, &cost.currency)),
                Span::styled("  estimated", surface::quiet()),
            ],
            None => vec![label("cost"), Span::styled("no price", surface::quiet())],
        },
    ));
    let compactions = usage.map_or(0, |usage| usage.compaction.total());
    let mut turns = vec![label("turns"), value(client.turns.len().to_string())];
    if compactions > 0 {
        turns.push(Span::styled(
            format!("  {} compaction tokens", compact(compactions)),
            surface::quiet(),
        ));
    }
    right.push(Line::from(turns));
    let minutes = client.opened.elapsed().as_secs() / 60;
    right.push(Line::from(vec![
        label("open for"),
        value(if minutes == 0 {
            "under a minute".to_owned()
        } else {
            format!("{minutes} min")
        }),
    ]));

    if !two_columns {
        left.push(Line::default());
        left.extend(right);
        return left;
    }
    columns(&left, &right, left_width, 2)
}

pub(super) fn render(frame: &mut Frame<'_>, app: &App<'_>) {
    let width = frame.area().width.saturating_sub(4);
    let lines = lines(app, width);
    let connected = app.client.is_some();
    let pane = Pane::new("Status")
        .meta(if connected {
            vec![
                Span::styled("connected ", surface::quiet()),
                Span::styled("●", surface::ok()),
            ]
        } else {
            vec![Span::styled("not connected", surface::quiet())]
        })
        .keys(Keys::new(&[("y", "copy session id"), ("esc", "close")]));
    let area = pane.area(frame.area(), lines.len() as u16);
    let body = pane.render(frame, area);
    frame.render_widget(Paragraph::new(lines), body);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_ids_keep_their_ends() {
        assert_eq!(
            short_id("7f3c9e2b-1d4a-4c55-9f0e-0b8e1c2da91e"),
            "7f3c9e…a91e"
        );
        assert_eq!(short_id("short"), "short");
    }
}
