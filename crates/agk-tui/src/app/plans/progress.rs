//! The PROGRESS section of a plan's Doc (board 19): one line per note with
//! its time, a coloured verb, the headline and what stands to its right,
//! its reasons folded under it, and the note picked with ↑↓ opened in
//! place, a sentence to a line.

use std::ops::Range;

use agenkitty_core::plan::{Plan, ProgressKind, ProgressNote};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::view::group_style;
use crate::surface;
use crate::text::{safe_text, width::display_width};

/// The time column: `HH:MM`.
const TIME: usize = 5;
/// The verb column: the longest verb, such as "learned".
const VERB: usize = 7;
/// Where a note's headline and reasons start.
const INDENT: usize = TIME + 2 + VERB + 2;
/// Below this width a note drops its columns.
const COLUMNS: usize = INDENT + 24;
/// How many rows a folded note's reasons show.
const FOLDED: usize = 2;
/// A pause this long between notes gets a rule.
const PAUSE_MINUTES: u32 = 60;

/// Where the reader is among a plan's notes.
#[derive(Clone, Debug, Default)]
pub(crate) struct NoteCursor {
    /// The note picked with ↑↓, by its place in the plan's notes.
    pub selected: Option<usize>,
    /// The note opened in place.
    pub open: Option<usize>,
    /// How many notes the plan had when the doc was last at its end.
    pub seen: Option<usize>,
    /// The doc was at its end in the last frame, so a new note scrolls in.
    pub at_end: bool,
    /// Bring the picked note into view in the next frame.
    pub reveal: bool,
    /// Each note's rows in the last frame.
    pub rows: Vec<Range<usize>>,
}

impl NoteCursor {
    /// Notes that came in since the doc was last at its end.
    pub(crate) fn new_notes(&self) -> usize {
        self.rows
            .len()
            .saturating_sub(self.seen.unwrap_or(self.rows.len()))
    }

    /// Pick the next note, or the first one in view. `false` when there's
    /// no note to move to, so the key scrolls instead.
    pub(crate) fn down(&mut self, top: usize, height: usize) -> bool {
        let next = match self.selected {
            Some(at) if at + 1 < self.rows.len() => at + 1,
            Some(_) => return true,
            None => match self
                .rows
                .iter()
                .position(|rows| rows.start >= top && rows.start < top + height)
            {
                Some(at) => at,
                None => return false,
            },
        };
        self.pick(next);
        true
    }

    /// Pick the note before. `false` above the first note, which lets the
    /// pick go so the key scrolls up through the rest of the doc.
    pub(crate) fn up(&mut self) -> bool {
        match self.selected {
            Some(0) | None => {
                self.selected = None;
                self.open = None;
                false
            }
            Some(at) => {
                self.pick(at - 1);
                true
            }
        }
    }

    /// Open the picked note in place, or fold it.
    pub(crate) fn toggle(&mut self) -> bool {
        let Some(at) = self.selected else {
            return false;
        };
        self.open = if self.open == Some(at) {
            None
        } else {
            Some(at)
        };
        self.reveal = true;
        true
    }

    /// Jump to the newest note.
    pub(crate) fn newest(&mut self) {
        if let Some(last) = self.rows.len().checked_sub(1) {
            self.pick(last);
        }
    }

    fn pick(&mut self, at: usize) {
        if self.open.is_some_and(|open| open != at) {
            self.open = None;
        }
        self.selected = Some(at);
        self.reveal = true;
    }
}

/// The section's rows, and each note's rows among them.
pub(super) struct Section {
    pub lines: Vec<Line<'static>>,
    pub notes: Vec<Range<usize>>,
}

/// The PROGRESS section of `plan`, `width` cells wide.
pub(super) fn section(plan: &Plan, width: usize, cursor: Option<&NoteCursor>) -> Section {
    let notes = &plan.progress;
    let mut lines = Vec::new();
    let mut ranges = Vec::new();
    let newest = notes
        .iter()
        .rev()
        .find_map(|note| note.time.as_deref())
        .map(|time| format!(" · newest {time}"))
        .unwrap_or_default();
    let count = match notes.len() {
        1 => "1 note".to_owned(),
        count => format!("{count} notes"),
    };
    lines.push(spread(
        vec![Span::styled("PROGRESS", surface::quiet())],
        vec![Span::styled(format!("{count}{newest}"), surface::quiet())],
        width,
    ));
    let columns = width >= COLUMNS;
    let mut last_time = None;
    for (at, note) in notes.iter().enumerate() {
        let minutes = note.time.as_deref().and_then(minutes_of);
        if let (Some(before), Some(now)) = (last_time, minutes)
            && let Some(rule) = pause_rule(before, now, width)
        {
            lines.push(rule);
        }
        last_time = minutes.or(last_time);
        let selected = cursor.and_then(|cursor| cursor.selected) == Some(at);
        let open = cursor.and_then(|cursor| cursor.open) == Some(at);
        let start = lines.len();
        lines.extend(note_rows(plan, note, width, columns, open));
        if selected {
            for line in &mut lines[start..] {
                highlight(line, width);
            }
        }
        ranges.push(start..lines.len());
    }
    Section {
        lines,
        notes: ranges,
    }
}

/// A note as the plan file has it, to copy.
pub(super) fn source(note: &ProgressNote) -> String {
    let mut text = String::from("- ");
    if let Some(time) = &note.time {
        text.push_str(time);
        text.push(' ');
    }
    text.push_str(note.kind.as_str());
    text.push_str(&note.rest);
    for line in &note.body {
        text.push_str("\n  ");
        text.push_str(line);
    }
    text
}

/// The first task a note is about, such as 2 in "task 2 runs again".
pub(super) fn task_of(note: &ProgressNote) -> Option<u32> {
    let words: Vec<&str> = note.headline().split_whitespace().collect();
    words.windows(2).find_map(|pair| {
        pair[0]
            .eq_ignore_ascii_case("task")
            .then(|| leading_number(pair[1]))
            .flatten()
    })
}

fn note_rows(
    plan: &Plan,
    note: &ProgressNote,
    width: usize,
    columns: bool,
    open: bool,
) -> Vec<Line<'static>> {
    let verb = note.kind.as_str().to_lowercase();
    let verb_style = verb_style(note);
    let time = note.time.clone().unwrap_or_default();
    let headline = safe_text(note.headline());
    let meta = note.meta().map(safe_text);
    let reasons = safe_text(&note.reasons());
    let indent = if columns { INDENT } else { 2 };
    let mut rows = Vec::new();

    let mut left = if columns {
        vec![
            Span::styled(format!("{time:<TIME$}"), surface::quiet()),
            Span::raw("  "),
            Span::styled(format!("{verb:<VERB$}"), verb_style),
            Span::raw("  "),
        ]
    } else {
        let mut spans = Vec::new();
        if !time.is_empty() {
            spans.push(Span::styled(format!("{time} "), surface::quiet()));
        }
        spans.push(Span::styled(format!("{verb} "), verb_style));
        spans
    };
    let lead: usize = left.iter().map(Span::width).sum();
    let right = meta
        .map(|meta| vec![Span::styled(meta, surface::quiet())])
        .unwrap_or_default();
    let right_width: usize = right.iter().map(Span::width).sum();
    let room = width
        .saturating_sub(lead)
        .saturating_sub(if right_width > 0 { right_width + 2 } else { 0 });
    let head = words(&headline, surface::foreground(), plan);
    left.extend(fit(join(&head), room.max(1)));
    rows.push(spread(left, right, width));

    if reasons.is_empty() {
        return rows;
    }
    let room = width.saturating_sub(indent).max(1);
    let pad = || Span::raw(" ".repeat(indent));
    if open {
        // A sentence to a line; a sentence's wrapped rows hang two cells.
        for sentence in reasons.lines().flat_map(sentences) {
            let wrapped = wrap(
                &words(&sentence, surface::soft(), plan),
                room,
                room.saturating_sub(2).max(1),
            );
            for (index, row) in wrapped.into_iter().enumerate() {
                let mut spans = vec![pad()];
                if index > 0 {
                    spans.push(Span::raw("  "));
                }
                spans.extend(row);
                rows.push(Line::from(spans));
            }
        }
        return rows;
    }
    let paragraph = reasons.lines().collect::<Vec<_>>().join(" ");
    let wrapped = wrap(&words(&paragraph, surface::quiet(), plan), room, room);
    let more = wrapped.len().saturating_sub(FOLDED);
    for (index, row) in wrapped.into_iter().take(FOLDED).enumerate() {
        let last = index + 1 == FOLDED && more > 0;
        if last {
            let count = format!("+{more}");
            let room = room.saturating_sub(display_width(&count) + 2).max(1);
            let mut spans = vec![pad()];
            spans.extend(fit_ellipsis(row, room));
            rows.push(spread(
                spans,
                vec![Span::styled(count, surface::quiet())],
                width,
            ));
        } else {
            let mut spans = vec![pad()];
            spans.extend(row);
            rows.push(Line::from(spans));
        }
    }
    rows
}

fn verb_style(note: &ProgressNote) -> Style {
    match note.kind {
        ProgressKind::Started | ProgressKind::Moved => surface::quiet(),
        ProgressKind::Learned => surface::secondary(),
        ProgressKind::Taken | ProgressKind::Done => surface::ok(),
        ProgressKind::Failed => surface::fault(),
        ProgressKind::Asked | ProgressKind::Added => surface::accent_plain(),
        ProgressKind::Checked if note.headline().ends_with("is met") => surface::ok(),
        ProgressKind::Checked => surface::accent_plain(),
    }
}

/// Code, as the conversation shows it.
fn code_style() -> Style {
    if surface::color_enabled() {
        Style::new().fg(surface::rgb(surface::palette().syntax.kind))
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    }
}

/// The selected note: brighter time, on the raised colour, row by row.
fn highlight(line: &mut Line<'static>, width: usize) {
    if let Some(first) = line.spans.first_mut()
        && first.style == surface::quiet()
        && first.content.trim().len() == TIME
    {
        first.style = surface::foreground().add_modifier(Modifier::BOLD);
    }
    let used = line.width();
    if used < width {
        line.spans.push(Span::raw(" ".repeat(width - used)));
    }
    line.style = line.style.patch(surface::raised());
}

/// A word and how it shows.
struct Word {
    spans: Vec<Span<'static>>,
    width: usize,
}

/// The words of `text`: code between backticks in the code colour, and the
/// number after "task" behind a square in its group's colour.
fn words(text: &str, base: Style, plan: &Plan) -> Vec<Word> {
    let code = code_style();
    let mut in_code = false;
    let mut after_task = false;
    let mut out = Vec::new();
    for raw in text.split_whitespace() {
        let mut spans = Vec::new();
        if after_task
            && !in_code
            && let Some(letter) = leading_number(raw).and_then(|number| group_of(plan, number))
        {
            spans.push(Span::styled("▪", group_style(letter)));
        }
        let mut piece = String::new();
        for glyph in raw.chars() {
            if glyph == '`' {
                if !piece.is_empty() {
                    let style = if in_code { code } else { base };
                    spans.push(Span::styled(std::mem::take(&mut piece), style));
                }
                in_code = !in_code;
            } else {
                piece.push(glyph);
            }
        }
        if !piece.is_empty() {
            spans.push(Span::styled(piece, if in_code { code } else { base }));
        }
        after_task = !in_code && raw.eq_ignore_ascii_case("task");
        let width = spans.iter().map(Span::width).sum();
        if width > 0 {
            out.push(Word { spans, width });
        }
    }
    out
}

fn join(words: &[Word]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (index, word) in words.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" "));
        }
        spans.extend(word.spans.iter().cloned());
    }
    spans
}

/// `words` in rows: the first `first` cells wide, the rest `rest`. A word
/// wider than its row breaks where the row ends.
fn wrap(words: &[Word], first: usize, rest: usize) -> Vec<Vec<Span<'static>>> {
    let mut rows = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for word in words {
        let room = if rows.is_empty() { first } else { rest };
        if used > 0 && used + 1 + word.width > room {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        let room = if rows.is_empty() { first } else { rest };
        if used > 0 {
            row.push(Span::raw(" "));
            used += 1;
        }
        if word.width <= room.saturating_sub(used) {
            row.extend(word.spans.iter().cloned());
            used += word.width;
            continue;
        }
        // Too wide for any row: break it glyph by glyph.
        for span in &word.spans {
            for glyph in span.content.chars() {
                let width = display_width(&glyph.to_string());
                let room = if rows.is_empty() { first } else { rest };
                if used + width > room && used > 0 {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                row.push(Span::styled(glyph.to_string(), span.style));
                used += width;
            }
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// The spans that fit in `cells`, ending with `…` when cut.
fn fit(spans: Vec<Span<'static>>, cells: usize) -> Vec<Span<'static>> {
    super::view::fit_spans(Line::from(spans), cells)
}

/// The spans that fit in `cells`, always ending with `…`: more follows.
fn fit_ellipsis(spans: Vec<Span<'static>>, cells: usize) -> Vec<Span<'static>> {
    let style = spans.last().map(|span| span.style).unwrap_or_default();
    let mut kept = fit(spans, cells.saturating_sub(1).max(1));
    if !kept.last().is_some_and(|span| span.content.ends_with('…')) {
        kept.push(Span::styled("…", style));
    }
    kept
}

/// `left`, then `right` against the row's end.
fn spread(mut left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let used: usize = left.iter().map(Span::width).sum();
    let right_width: usize = right.iter().map(Span::width).sum();
    if right_width > 0 && used + 1 + right_width <= width {
        left.push(Span::raw(" ".repeat(width - used - right_width)));
        left.extend(right);
    }
    Line::from(left)
}

/// "7 hours later", when the notes on either side are an hour or more apart.
fn pause_rule(before: u32, now: u32, width: usize) -> Option<Line<'static>> {
    // Times have no date: a later note at an earlier time is the next day.
    let gap = if now >= before {
        now - before
    } else {
        now + 24 * 60 - before
    };
    if gap < PAUSE_MINUTES {
        return None;
    }
    let hours = (gap + 30) / 60;
    let text = if hours == 1 {
        "an hour later".to_owned()
    } else {
        format!("{hours} hours later")
    };
    let dashes = (TIME + 2 + 2).min(width.saturating_sub(display_width(&text) + 1));
    Some(Line::from(vec![
        Span::styled("─".repeat(dashes), surface::line()),
        Span::styled(format!(" {text}"), surface::quiet()),
    ]))
}

fn minutes_of(time: &str) -> Option<u32> {
    let (hours, minutes) = time.split_once(':')?;
    Some(hours.parse::<u32>().ok()? * 60 + minutes.parse::<u32>().ok()?)
}

fn leading_number(word: &str) -> Option<u32> {
    let digits: String = word.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn group_of(plan: &Plan, number: u32) -> Option<char> {
    plan.groups
        .iter()
        .find(|group| group.tasks.iter().any(|task| task.number == number))
        .map(|group| group.letter)
}

/// `text` a sentence at a time: a sentence ends at `.`, `!` or `?` with a
/// space after it and a capital, a digit or code next.
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let glyphs: Vec<char> = text.chars().collect();
    let mut at = 0;
    while at < glyphs.len() {
        let glyph = glyphs[at];
        current.push(glyph);
        if matches!(glyph, '.' | '!' | '?')
            && glyphs.get(at + 1) == Some(&' ')
            && glyphs.get(at + 2).is_some_and(|next| {
                next.is_uppercase() || next.is_ascii_digit() || matches!(next, '`' | '(' | '"')
            })
        {
            out.push(std::mem::take(&mut current).trim().to_owned());
            at += 1;
        }
        at += 1;
    }
    let rest = current.trim();
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}

#[cfg(test)]
mod tests {
    use agenkitty_core::plan::parse;

    use super::*;

    const PLAN: &str = "---
plan: bg
state: running
coordinator:
  model: local/default
  effort: low
workers:
  models: [local/*]
  effort: medium
at_once: 2
answers: not-critical
---

# Background

## Goal
Run commands in the background.

## Tasks

### A · its tasks run at once
- [x] 1 Find the seam
- [x] 2 Spawn path

### B · starts when A is taken
- [ ] 3 Handle

## Progress
- 21:58 Started on plan/bg — e19beb2
- 22:46 Learned: task 2 runs again — qwen/glm-5.4 · low
  All ten failures were the same startup error: the worker's session model is rejected. The model is outside the list.
- 23:03 Taken: group A — 4e1a9c2
- 06:01 Learned: task 3 runs again — qwen/glm-5.4 · medium
  The refactor is already in place in `handle.rs`.
";

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect()
    }

    #[test]
    fn a_note_is_one_line_with_its_reasons_folded_under_it() {
        let plan = parse(PLAN).expect("the plan parses");
        let section = section(&plan, 72, None);
        let rows = text(&section.lines);
        assert!(rows[0].starts_with("PROGRESS "), "{rows:#?}");
        assert!(rows[0].ends_with(" 4 notes · newest 06:01"), "{rows:#?}");
        assert_eq!(section.lines[0].width(), 72);
        assert!(
            rows[1].starts_with("21:58  started  on plan/bg"),
            "{rows:#?}"
        );
        assert!(rows[1].ends_with("e19beb2"), "{rows:#?}");
        assert!(
            rows[2].starts_with("22:46  learned  task ▪2 runs again"),
            "{rows:#?}"
        );
        assert!(rows[2].ends_with("qwen/glm-5.4 · low"), "{rows:#?}");
        // The reasons fold to two rows, the second cut with what's left.
        assert!(rows[3].starts_with(&format!("{}All ten failures", " ".repeat(INDENT))));
        assert!(rows[4].ends_with("+1"), "{rows:#?}");
        assert!(rows[4].contains('…'), "{rows:#?}");
        assert!(rows[5].starts_with("23:03  taken    group A "), "{rows:#?}");
        assert!(rows[5].ends_with("4e1a9c2"), "{rows:#?}");
        // Seven hours pass between 23:03 and 06:01.
        assert!(rows[6].ends_with("7 hours later"), "{rows:#?}");
        assert_eq!(section.notes.len(), 4);
        assert_eq!(section.notes[1], 2..5);
    }

    #[test]
    fn an_open_note_reads_a_sentence_to_a_line() {
        let plan = parse(PLAN).expect("the plan parses");
        let cursor = NoteCursor {
            selected: Some(1),
            open: Some(1),
            ..NoteCursor::default()
        };
        let section = section(&plan, 72, Some(&cursor));
        let rows = text(&section.lines);
        let pad = " ".repeat(INDENT);
        // The first sentence wraps, its second row hanging two cells; the
        // second sentence starts a line of its own.
        assert!(
            rows[3].starts_with(&format!("{pad}All ten failures")),
            "{rows:#?}"
        );
        assert!(rows[4].starts_with(&format!("{pad}  ")), "{rows:#?}");
        assert!(rows[4].ends_with("model is rejected."), "{rows:#?}");
        assert_eq!(rows[5], format!("{pad}The model is outside the list."));
        assert!(
            !rows.iter().any(|row| row.contains('…')),
            "nothing is cut: {rows:#?}"
        );
        // The open note is the selected one, on the raised colour.
        assert_eq!(
            section.lines[2].style,
            Style::default().patch(surface::raised())
        );
    }

    #[test]
    fn code_shows_in_the_code_colour_without_its_backticks() {
        let plan = parse(PLAN).expect("the plan parses");
        let section = section(&plan, 72, None);
        let last = section.lines.last().expect("a row");
        assert!(
            last.to_string().contains("in place in handle.rs."),
            "{last}"
        );
        let code = last
            .spans
            .iter()
            .find(|span| span.content == "handle.rs")
            .expect("the code span");
        assert_eq!(code.style, code_style());
    }

    #[test]
    fn the_task_a_note_is_about_and_its_source() {
        let plan = parse(PLAN).expect("the plan parses");
        assert_eq!(task_of(&plan.progress[1]), Some(2));
        assert_eq!(task_of(&plan.progress[2]), None);
        assert_eq!(
            source(&plan.progress[3]),
            "- 06:01 Learned: task 3 runs again — qwen/glm-5.4 · medium\n  The refactor is already in place in `handle.rs`."
        );
    }

    #[test]
    fn the_cursor_picks_notes_and_lets_go_above_the_first() {
        let mut cursor = NoteCursor {
            rows: vec![1..2, 2..5, 5..6],
            ..NoteCursor::default()
        };
        // Nothing picked: the first note in view is.
        assert!(cursor.down(2, 10));
        assert_eq!(cursor.selected, Some(1));
        assert!(cursor.down(2, 10));
        assert_eq!(cursor.selected, Some(2));
        assert!(cursor.toggle());
        assert_eq!(cursor.open, Some(2));
        // Moving on folds it.
        assert!(cursor.up());
        assert_eq!((cursor.selected, cursor.open), (Some(1), None));
        assert!(cursor.up());
        assert!(!cursor.up(), "above the first note the key scrolls");
        assert_eq!(cursor.selected, None);
        cursor.newest();
        assert_eq!(cursor.selected, Some(2));
    }
}
