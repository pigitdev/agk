//! Adding a task to a plan (RFC-129, board 22): `a` opens a line at the
//! foot of the Run view for the person's words, and the coordinator's draft
//! comes back as a card there.

use agenkitty_core::plan::{AddingTask, PlanRunStatus, RunState, TaskDraft};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use crate::surface;
use crate::text::{safe_text, width::display_width};

use super::run_view::{card_choices, card_lines, letter, spinner};
use super::state::{PaneTab, PlanKeyAction, PlanPane, PlanViewTab};
use super::view::{DocTarget, group_style, wrap_text};

/// What the card says to try other words.
const CHANGE: &str = "Change it";

/// The line the person writes a task on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AddLine {
    pub slug: String,
    pub words: String,
    /// The draft the words change.
    pub changes: Option<TaskDraft>,
}

/// Why `a` can't add a task now, if it can't.
fn refusal(run: Option<&PlanRunStatus>) -> Option<&'static str> {
    let Some(run) = run else {
        return Some("This plan hasn't started · r in Doc plans on with it");
    };
    match &run.adding {
        _ if run.state == RunState::Done => {
            Some("This plan is done · /goal or /plan starts new work")
        }
        Some(AddingTask { card: None, .. }) => Some("The coordinator still drafts the last one"),
        Some(_) => Some("Answer the new task first"),
        None => None,
    }
}

/// Whether the Run view offers `a`.
pub(super) fn offers(run: Option<&PlanRunStatus>) -> bool {
    refusal(run).is_none()
}

impl PlanPane {
    /// The line being written, when the pane shows it.
    pub(crate) fn shown_add(&self) -> Option<&AddLine> {
        let Some(PaneTab::Plan {
            slug,
            view: PlanViewTab::Run,
            ..
        }) = self.active()
        else {
            return None;
        };
        let over = self.shown_agent().is_some() || self.shown_eval().is_some();
        self.add.as_ref().filter(|add| !over && add.slug == *slug)
    }

    /// `a`: write a task for the plan `slug`.
    pub(super) fn open_add(&mut self, slug: &str) -> PlanKeyAction {
        if let Some(why) = refusal(self.runs.get(slug)) {
            return PlanKeyAction::Flash(why.to_owned());
        }
        self.add = Some(AddLine {
            slug: slug.to_owned(),
            words: String::new(),
            changes: None,
        });
        PlanKeyAction::None
    }

    /// The line takes every key while it is open.
    pub(super) fn add_key(&mut self, key: KeyEvent) -> Option<PlanKeyAction> {
        self.shown_add()?;
        let line = self.add.as_mut()?;
        match line_key(&mut line.words, key) {
            LineKey::Close => self.add = None,
            LineKey::Send if line.words.trim().is_empty() => {
                return Some(PlanKeyAction::Flash(
                    "Say what the task is to do".to_owned(),
                ));
            }
            LineKey::Send => return self.add.take().map(Box::new).map(PlanKeyAction::AddTask),
            LineKey::Typed => {}
        }
        Some(PlanKeyAction::None)
    }

    /// Text pasted into the line, as one line. `false` when it isn't open.
    pub(crate) fn paste(&mut self, text: &str) -> bool {
        if self.focused && self.paste_reply(text) {
            return true;
        }
        if !self.focused || self.shown_add().is_none() {
            return false;
        }
        if let Some(line) = self.add.as_mut() {
            let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
            line.words.push_str(&words);
        }
        true
    }

    /// The person chose `choice` (from 1) on a card: "Change it" on a new
    /// task opens the line again.
    pub(crate) fn change_task(&mut self, slug: &str, card: u64, choice: usize) {
        let Some(run) = self.runs.get(slug) else {
            return;
        };
        let changes = choice
            .checked_sub(1)
            .and_then(|at| {
                let card = run.cards.iter().find(|shown| shown.id == card)?;
                card.choices.get(at)
            })
            .is_some_and(|choice| choice == CHANGE);
        let Some(adding) = run
            .adding
            .as_ref()
            .filter(|adding| changes && adding.card == Some(card))
        else {
            return;
        };
        self.add = Some(AddLine {
            slug: slug.to_owned(),
            // Words that made no draft are what to change.
            words: match adding.draft {
                Some(_) => String::new(),
                None => adding.words.clone(),
            },
            changes: adding.draft.clone(),
        });
    }

    /// Snout took the words of request `id`, or refused them and they come
    /// back to the line.
    pub(crate) fn add_answered(&mut self, id: u64, refused: bool) {
        if let Some((_, line)) = self.add_sent.take_if(|(sent, _)| *sent == id)
            && refused
            && self.add.is_none()
        {
            self.add = Some(line);
        }
    }
}

/// What a key does to a line being written at the foot of the pane.
pub(super) enum LineKey {
    Close,
    Send,
    Typed,
}

pub(super) fn line_key(words: &mut String, key: KeyEvent) -> LineKey {
    let typed = matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Esc => return LineKey::Close,
        KeyCode::Enter => return LineKey::Send,
        KeyCode::Backspace => {
            words.pop();
        }
        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => words.clear(),
        KeyCode::Char(char) if typed && !char.is_control() => words.push(char),
        _ => {}
    }
    LineKey::Typed
}

/// The rows the open line takes at the foot of the pane.
pub(super) const ADD_ROWS: u16 = 2;

pub(super) fn render_add(frame: &mut Frame<'_>, add: &AddLine, area: Rect) {
    let label = match &add.changes {
        Some(draft) => format!(" CHANGE TASK {}", draft.number),
        None => " ADD A TASK".to_owned(),
    };
    render_line(frame, label, &add.words, area);
}

/// A label, and under it the line the person writes.
pub(super) fn render_line(frame: &mut Frame<'_>, label: String, words: &str, area: Rect) {
    let rows = [
        Rect::new(area.x, area.y, area.width, 1),
        Rect::new(area.x, area.y + 1, area.width, 1),
    ];
    frame.render_widget(
        Paragraph::new(Line::styled(label, surface::quiet())),
        rows[0],
    );
    // The end of long words is where the person writes.
    let room = usize::from(area.width).saturating_sub(5);
    let words = safe_text(words);
    let mut from = 0;
    while display_width(&words[from..]) > room {
        from += words[from..].chars().next().map_or(1, char::len_utf8);
    }
    let background = super::view::selected_background(true);
    frame.render_widget(Block::default().style(background), rows[1]);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" › ", surface::quiet()),
            Span::styled(words[from..].to_owned(), surface::foreground()),
            Span::styled("▏", surface::accent_plain()),
        ]))
        .style(background),
        rows[1],
    );
}

/// The task being added: the coordinator at work on it, or its draft with
/// the choices.
pub(super) fn adding_lines(
    lines: &mut Vec<Line<'static>>,
    targets: &mut Vec<DocTarget>,
    run: &PlanRunStatus,
    w: usize,
) {
    let Some(adding) = &run.adding else {
        return;
    };
    let card = run.cards.iter().find(|card| Some(card.id) == adding.card);
    lines.push(Line::default());
    lines.push(Line::styled("NEW TASK", surface::accent_plain()));
    let Some(card) = card else {
        let words = surface::fit(&safe_text(&adding.words), w.saturating_sub(2).max(1));
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", spinner()), surface::accent_plain()),
            Span::styled(words, surface::foreground()),
        ]));
        lines.push(Line::styled(
            "  The coordinator drafts it",
            surface::quiet(),
        ));
        return;
    };
    let Some(draft) = &adding.draft else {
        card_lines(lines, targets, card, w);
        return;
    };
    // The letter it runs under is only in words when the group is new.
    let group = if draft.group.is_empty() {
        surface::accent_plain()
    } else {
        group_style(letter(&draft.group))
    };
    let number = draft.number.to_string();
    let title = safe_text(&draft.title);
    for (index, row) in wrap_text(&title, w.saturating_sub(5 + number.len()).max(1))
        .into_iter()
        .enumerate()
    {
        let mut spans = vec![Span::styled("▌", group), Span::raw(" ")];
        if index == 0 {
            spans.push(Span::styled("▪ ", surface::dim()));
            spans.push(Span::styled(format!("{number} "), surface::quiet()));
        } else {
            spans.push(Span::raw(" ".repeat(3 + number.len())));
        }
        spans.push(Span::styled(
            row,
            surface::foreground().add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::from(spans));
    }
    let done_when = draft
        .done_when
        .strip_prefix("Done when ")
        .unwrap_or(&draft.done_when);
    let on = format!("{} · {}", draft.model, draft.effort);
    let mut rows: Vec<(&str, String)> = draft
        .brief
        .iter()
        .enumerate()
        .map(|(index, line)| (if index == 0 { "brief" } else { "" }, line.clone()))
        .collect();
    rows.push(("done when", done_when.to_owned()));
    if draft.evals.is_empty() {
        rows.push(("eval", "none".to_owned()));
    }
    for (index, command) in draft.evals.iter().enumerate() {
        rows.push((if index == 0 { "eval" } else { "" }, command.clone()));
    }
    rows.extend([
        ("runs", draft.runs.clone()),
        ("on", on),
        ("why", draft.why.clone()),
    ]);
    const LABELS: usize = 11;
    for (label, text) in rows {
        let label_style = match label {
            "eval" => super::eval_view::eval_style(),
            _ => surface::quiet(),
        };
        let text_style = match label {
            "why" => surface::quiet(),
            _ => surface::foreground(),
        };
        let wrapped = wrap_text(&safe_text(&text), w.saturating_sub(2 + LABELS).max(1));
        for (index, row) in wrapped.into_iter().enumerate() {
            let label = if index == 0 { label } else { "" };
            lines.push(Line::from(vec![
                Span::styled(format!("  {label:<LABELS$}"), label_style),
                Span::styled(row, text_style),
            ]));
        }
    }
    lines.push(Line::default());
    card_choices(lines, targets, card, w);
}
