//! A plan draft as a card in the conversation (board 21). Each `plan.write`
//! is a revision: the newest shows the whole plan with the rows it changed
//! lit, an earlier one folds to a line, and a started one folds too.

use std::ops::Range;

use agenkitty_core::plan::{Plan, PlanTask};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::surface::{self, Tone};
use crate::text::width::display_width;
use crate::text::wrapping::word_wrap_line;

/// Cells between the card's edge and its text.
const PAD: usize = 2;

/// What a button on the card does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlanButton {
    /// Kick off the draft's goal, as `/start` does.
    Start,
    /// Open the whole plan in the pane.
    Open(String),
}

/// A button's place on the card's rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ButtonAt {
    pub row: usize,
    pub columns: Range<u16>,
    pub button: PlanButton,
}

pub(crate) struct PlanCard {
    pub slug: String,
    pub rev: u32,
    pub plan: Plan,
    /// Tasks new or changed since the revision before.
    pub changed: Vec<u32>,
    /// Decisions made since the revision before.
    pub decided: Vec<String>,
    pub latest: bool,
    pub started: bool,
}

impl PlanCard {
    /// A revision of the draft `slug`, after `previous` when there was one.
    pub(crate) fn new(slug: String, plan: Plan, previous: Option<&PlanCard>) -> Self {
        let (rev, changed, decided) = match previous {
            None => (1, Vec::new(), Vec::new()),
            Some(before) => {
                let changed = tasks(&plan)
                    .filter(|task| {
                        tasks(&before.plan)
                            .find(|old| old.number == task.number)
                            .is_none_or(|old| old.title != task.title || old.brief != task.brief)
                    })
                    .map(|task| task.number)
                    .collect();
                let decided = plan
                    .decisions
                    .iter()
                    .filter(|decision| {
                        !before
                            .plan
                            .decisions
                            .iter()
                            .any(|old| old.text == decision.text)
                    })
                    .map(|decision| decision.text.clone())
                    .collect();
                (before.rev + 1, changed, decided)
            }
        };
        Self {
            slug,
            rev,
            plan,
            changed,
            decided,
            latest: true,
            started: false,
        }
    }

    /// "4 tasks in 2 groups · 1 question".
    pub(crate) fn summary(&self) -> String {
        let tasks = self.plan.task_count();
        let groups = self.plan.group_count();
        let mut summary = format!(
            "{tasks} {} in {groups} {}",
            plural(tasks, "task", "tasks"),
            plural(groups, "group", "groups")
        );
        let questions = self.plan.open_questions.len();
        if questions > 0 {
            summary.push_str(&format!(
                " · {questions} {}",
                plural(questions, "question", "questions")
            ));
        }
        summary
    }

    /// What changed in this revision, for its folded line.
    fn change(&self) -> Option<String> {
        if let Some(decision) = self.decided.first() {
            return Some(format!("decided: {}", decision));
        }
        match self.changed.as_slice() {
            [] => None,
            [one] => Some(format!("task {one} changed")),
            many => Some(format!(
                "tasks {} changed",
                many.iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// The card's rows at `width`, and where its buttons are on them.
    pub(crate) fn rows(&self, width: usize) -> (Vec<Line<'static>>, Vec<ButtonAt>) {
        let glyph = crate::app::plans::plan_glyph_style();
        if self.started {
            let line = format!("{} · rev {} · started", self.plan.title, self.rev);
            return (
                vec![Line::from(vec![
                    Span::styled("◇ ", glyph),
                    Span::styled("Plan  ", bold(surface::foreground())),
                    Span::styled(
                        surface::fit(&line, width.saturating_sub(8)),
                        surface::quiet(),
                    ),
                ])],
                Vec::new(),
            );
        }
        if !self.latest {
            let mut text = self.summary();
            if self.rev > 1
                && let Some(change) = self.change()
            {
                text = change;
            }
            let lead = format!("rev {}", self.rev);
            let room = width.saturating_sub(4 + display_width(&lead));
            return (
                vec![Line::from(vec![
                    Span::styled("◇ ", glyph),
                    Span::styled(lead, bold(surface::foreground())),
                    Span::raw("  "),
                    Span::styled(surface::fit(&text, room), surface::quiet()),
                ])],
                Vec::new(),
            );
        }
        let mut card = Card::new(width);
        self.head(&mut card, glyph);
        self.goal(&mut card);
        card.blank();
        self.groups(&mut card);
        self.questions(&mut card);
        for decision in &self.decided {
            card.text(
                vec![
                    Span::styled("✓ ", surface::ok()),
                    Span::styled("decided  ", surface::quiet()),
                    Span::styled(decision.clone(), surface::foreground()),
                ],
                true,
            );
        }
        card.blank();
        let buttons = self.buttons(&mut card);
        (card.lines, buttons)
    }

    fn head(&self, card: &mut Card, glyph: Style) {
        let right = format!("rev {} · {} · nothing runs yet", self.rev, self.summary());
        let left = vec![
            Span::styled("◇ ", glyph),
            Span::styled("Plan  ", bold(surface::foreground())),
            Span::styled(self.plan.title.clone(), surface::foreground()),
        ];
        card.spread(left, &right);
    }

    fn goal(&self, card: &mut Card) {
        let goal = self
            .plan
            .goal
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let (head, done) = match goal.find("Done when") {
            Some(at) if at > 0 => (
                goal[..at].trim().to_owned(),
                Some(goal[at + "Done when".len()..].trim().to_owned()),
            ),
            _ => (goal.clone(), None),
        };
        card.wrapped(
            vec![Span::styled("◎  ", surface::accent_plain())],
            &head,
            surface::foreground(),
        );
        if let Some(done) = done.filter(|done| !done.is_empty()) {
            card.wrapped(
                vec![Span::styled("   done when  ", surface::quiet())],
                &done,
                surface::secondary(),
            );
        }
    }

    fn groups(&self, card: &mut Card) {
        let titles = tasks(&self.plan)
            // The bar, the number, a space, the title, and a gap of three.
            .map(|task| 2 + task.number.to_string().len() + 1 + display_width(&task.title) + 3)
            .max()
            .unwrap_or(0);
        let column = titles.min(card.inner().saturating_mul(11) / 20).max(12);
        for group in &self.plan.groups {
            let letter = group.letter;
            let style = crate::app::plans::group_style(letter);
            card.text(
                vec![
                    Span::styled(format!("{letter}  "), bold(style)),
                    Span::styled(group.starts_when.clone(), surface::quiet()),
                ],
                false,
            );
            for task in &group.tasks {
                let lit = self.rev > 1 && self.changed.contains(&task.number);
                let bar = if lit { surface::accent_plain() } else { style };
                let lead = format!("{} {}", task.number, task.title);
                let lead = surface::fit(&lead, column.saturating_sub(2));
                let pad = column.saturating_sub(2 + display_width(&lead));
                let mut spans = vec![
                    Span::styled("▌ ", bar),
                    Span::styled(lead, surface::foreground()),
                    Span::raw(" ".repeat(pad)),
                ];
                if let Some(done) = task.done_when() {
                    let done = done.trim_start_matches("Done when").trim().to_owned();
                    let room = card.inner().saturating_sub(column + 12);
                    if room > 4 {
                        spans.push(Span::styled("done when  ", surface::quiet()));
                        spans.push(Span::styled(
                            surface::fit(&done, room),
                            surface::secondary(),
                        ));
                    }
                }
                card.text(spans, lit);
            }
        }
    }

    fn questions(&self, card: &mut Card) {
        for question in &self.plan.open_questions {
            let mut choices = Vec::new();
            for choice in &question.choices {
                choices.push(Span::raw("   "));
                choices.push(Span::styled(
                    format!("{} ", choice.number),
                    bold(surface::accent_plain()),
                ));
                choices.push(Span::styled(choice.text.clone(), surface::foreground()));
            }
            let lead = vec![
                Span::styled("?  ", bold(surface::accent_plain())),
                Span::styled(question.question.clone(), surface::foreground()),
            ];
            let fits = lead.iter().chain(&choices).map(Span::width).sum::<usize>() <= card.inner();
            if fits {
                card.text(lead.into_iter().chain(choices).collect(), false);
            } else {
                card.wrapped(
                    vec![Span::styled("?  ", bold(surface::accent_plain()))],
                    &question.question,
                    surface::foreground(),
                );
                if !choices.is_empty() {
                    card.text(choices, false);
                }
            }
        }
    }

    fn buttons(&self, card: &mut Card) -> Vec<ButtonAt> {
        let start = " ▸ Start ";
        let open = " Full plan › ";
        let row = card.lines.len();
        let left = u16::try_from(PAD).unwrap_or(u16::MAX);
        let start_end = left + u16::try_from(display_width(start)).unwrap_or(0);
        let open_start = start_end + 2;
        let open_end = open_start + u16::try_from(display_width(open)).unwrap_or(0);
        card.text(
            vec![
                Span::styled(start, surface::chip(Tone::Accent)),
                Span::raw("  "),
                Span::styled(open, surface::chip(Tone::Muted)),
                Span::styled("  or /start · /plan off keeps the draft", surface::quiet()),
            ],
            false,
        );
        vec![
            ButtonAt {
                row,
                columns: left..start_end,
                button: PlanButton::Start,
            },
            ButtonAt {
                row,
                columns: open_start..open_end,
                button: PlanButton::Open(self.slug.clone()),
            },
        ]
    }
}

/// The card's rows, on its raised background.
struct Card {
    width: usize,
    lines: Vec<Line<'static>>,
}

impl Card {
    fn new(width: usize) -> Self {
        Self {
            width,
            lines: Vec::new(),
        }
    }

    /// Cells for text, inside the padding.
    fn inner(&self) -> usize {
        self.width.saturating_sub(PAD * 2).max(1)
    }

    fn blank(&mut self) {
        self.text(Vec::new(), false);
    }

    /// One row; `lit` marks a row this revision changed.
    fn text(&mut self, spans: Vec<Span<'static>>, lit: bool) {
        let mut line = Line::from(vec![Span::raw(" ".repeat(PAD))]);
        let mut used = PAD;
        for span in spans {
            let room = self.width.saturating_sub(used + PAD);
            if room == 0 {
                break;
            }
            let content = if span.width() > room {
                surface::fit(&span.content, room)
            } else {
                span.content.to_string()
            };
            used += display_width(&content);
            line.spans.push(Span::styled(content, span.style));
        }
        line.spans
            .push(Span::raw(" ".repeat(self.width.saturating_sub(used))));
        let ground = if lit {
            surface::activity_hover()
        } else {
            surface::raised()
        };
        self.lines.push(line.patch_style(ground));
    }

    /// `text` wrapped under `lead`, each row after the first hanging under it.
    fn wrapped(&mut self, lead: Vec<Span<'static>>, text: &str, style: Style) {
        let hang: usize = lead.iter().map(Span::width).sum();
        let source = Line::from(Span::styled(text.to_owned(), style));
        let rows = word_wrap_line(&source, self.inner().saturating_sub(hang).max(1));
        let mut first = true;
        for row in rows {
            let mut spans = if first {
                lead.clone()
            } else {
                vec![Span::raw(" ".repeat(hang))]
            };
            first = false;
            spans.extend(
                row.spans
                    .iter()
                    .map(|span| Span::styled(span.content.to_string(), span.style)),
            );
            self.text(spans, false);
        }
    }

    /// `left`, and `right` set against the card's right edge.
    fn spread(&mut self, left: Vec<Span<'static>>, right: &str) {
        let used: usize = left.iter().map(Span::width).sum();
        let room = self.inner().saturating_sub(used + 2);
        let mut spans = left;
        if room >= 8 {
            let right = surface::fit(right, room);
            spans.push(Span::raw(
                " ".repeat(self.inner() - used - display_width(&right)),
            ));
            spans.push(Span::styled(right, surface::quiet()));
        }
        self.text(spans, false);
    }
}

fn tasks(plan: &Plan) -> impl Iterator<Item = &PlanTask> {
    plan.groups.iter().flat_map(|group| &group.tasks)
}

fn bold(style: Style) -> Style {
    style.add_modifier(Modifier::BOLD)
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}
