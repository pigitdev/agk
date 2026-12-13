//! Selecting text with the mouse, shared by the conversation, the side pane
//! and the pager.
//!
//! Points are content rows and display cells, not screen positions, so a
//! selection stays on its text while the view scrolls. Copying skips each
//! row's gutter (a bullet or indent the view drew) and joins rows the view
//! wrapped, so the text reads as it was written.

use std::ops::Range;
use std::time::{Duration, Instant};

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::text::width::display_width;

/// Two presses on the same cell this close together make a double click.
const MULTI_CLICK: Duration = Duration::from_millis(400);

/// How a row continues the row above it when copied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Join {
    /// A line of its own.
    #[default]
    NewLine,
    /// Wrapped at a space, which the wrap dropped.
    Space,
    /// Wrapped inside a word or a line of code.
    Direct,
}

/// How to copy one row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RowCopy {
    /// Cells at the start of the row that the view drew, such as a bullet.
    pub gutter: usize,
    pub join: Join,
}

/// The rows a selection reads.
pub(crate) trait Rows {
    fn line(&self, row: usize) -> Option<&Line<'static>>;
    fn copy(&self, row: usize) -> RowCopy;
}

/// Rows with what is known about copying them. Rows past the end of `copies`
/// copy as lines of their own with no gutter.
pub(crate) struct Lines<'a> {
    pub lines: &'a [Line<'static>],
    pub copies: &'a [RowCopy],
}

impl Rows for Lines<'_> {
    fn line(&self, row: usize) -> Option<&Line<'static>> {
        self.lines.get(row)
    }

    fn copy(&self, row: usize) -> RowCopy {
        self.copies.get(row).copied().unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Point {
    pub row: usize,
    pub col: usize,
}

/// What one press selects: a drag from a cell, a word, or a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Character,
    Word,
    Line,
}

/// Counts presses on the same cell, so a second selects a word and a third a
/// line.
#[derive(Default)]
pub(crate) struct Clicks {
    last: Option<(Instant, u16, u16, u8)>,
}

impl Clicks {
    pub(crate) fn press(&mut self, column: u16, row: u16) -> Unit {
        let now = Instant::now();
        let count = self
            .last
            .filter(|(at, x, y, _)| {
                now.duration_since(*at) < MULTI_CLICK && *x == column && *y == row
            })
            .map_or(1, |(_, _, _, count)| count % 3 + 1);
        self.last = Some((now, column, row, count));
        match count {
            2 => Unit::Word,
            3 => Unit::Line,
            _ => Unit::Character,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Selection {
    anchor: Point,
    head: Point,
    unit: Unit,
    moved: bool,
    /// The button is still down.
    pub dragging: bool,
}

impl Selection {
    pub(crate) fn start(point: Point, unit: Unit) -> Self {
        Self {
            anchor: point,
            head: point,
            unit,
            moved: false,
            dragging: true,
        }
    }

    pub(crate) fn drag_to(&mut self, point: Point) {
        if point != self.head {
            self.moved = true;
        }
        self.head = point;
    }

    /// Shift+click: keep the start and move the end here.
    pub(crate) fn extend_to(&mut self, point: Point) {
        self.drag_to(point);
        self.moved = true;
        self.dragging = true;
    }

    pub(crate) fn head(&self) -> Point {
        self.head
    }

    /// Whether letting go now leaves something selected: a drag, a word or
    /// a line.
    pub(crate) fn selects(&self) -> bool {
        self.unit != Unit::Character || self.moved
    }

    /// Move both ends by `rows`, after rows above the selection changed.
    pub(crate) fn shift(&mut self, rows: isize) {
        self.anchor.row = self.anchor.row.saturating_add_signed(rows);
        self.head.row = self.head.row.saturating_add_signed(rows);
    }

    /// The selected cells, from `start` to `end` (exclusive on its row), or
    /// `None` when a click selected nothing.
    pub(crate) fn range(&self, rows: &impl Rows) -> Option<(Point, Point)> {
        let (first, last) = if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        };
        let (start, end) = match self.unit {
            Unit::Character if !self.moved => return None,
            Unit::Character => (
                first,
                Point {
                    row: last.row,
                    col: last.col + 1,
                },
            ),
            Unit::Word => {
                let start = word_at(rows, first)?.start;
                let end = word_at(rows, last)?.end;
                (
                    Point {
                        row: first.row,
                        col: start,
                    },
                    Point {
                        row: last.row,
                        col: end,
                    },
                )
            }
            Unit::Line => {
                let mut start = first.row;
                while start > 0 && rows.copy(start).join != Join::NewLine {
                    start -= 1;
                }
                let mut end = last.row;
                while rows.line(end + 1).is_some() && rows.copy(end + 1).join != Join::NewLine {
                    end += 1;
                }
                (
                    Point { row: start, col: 0 },
                    Point {
                        row: end,
                        col: usize::MAX,
                    },
                )
            }
        };
        (start < end).then_some((start, end))
    }
}

/// What a mouse event did to a [`Selector`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gesture {
    /// Not a selection event.
    Ignored,
    /// A press started or extended a selection.
    Started,
    /// The selection follows the pointer.
    Dragging,
    /// Let go with something selected; it is copied once drawn.
    Selected,
    /// Let go without selecting anything: a click.
    Clicked,
    /// A right-click asked to copy the selection.
    Copy,
}

/// The selection on one surface: what is selected, the text it covered
/// when last drawn, and whether to copy that text once it is drawn.
#[derive(Default)]
pub(crate) struct Selector {
    selection: Option<Selection>,
    /// Where the last plain click landed, for Shift+click to select from.
    caret: Option<Point>,
    clicks: Clicks,
    text: String,
    copy: bool,
    /// While dragging past the top (-1) or bottom (1) edge, the way to
    /// scroll.
    edge: isize,
}

impl Selector {
    /// Handle a mouse event over `area`, whose top row shows content row
    /// `first`. A press outside `area` is ignored; a drag that leaves it
    /// keeps going and scrolls at the edge.
    pub(crate) fn mouse(&mut self, event: MouseEvent, area: Rect, first: usize) -> Gesture {
        if area.is_empty() {
            return Gesture::Ignored;
        }
        let inside = area.contains((event.column, event.row).into());
        let point = Point {
            row: first + usize::from(event.row.clamp(area.y, area.bottom() - 1) - area.y),
            col: usize::from(event.column.clamp(area.x, area.right() - 1) - area.x),
        };
        let dragging = self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.dragging);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) if inside => {
                let unit = self.clicks.press(event.column, event.row);
                let shift = event.modifiers.contains(KeyModifiers::SHIFT);
                match (&mut self.selection, self.caret) {
                    (Some(selection), _) if shift => selection.extend_to(point),
                    (None, Some(caret)) if shift => {
                        let mut selection = Selection::start(caret, Unit::Character);
                        selection.extend_to(point);
                        self.selection = Some(selection);
                    }
                    _ => self.selection = Some(Selection::start(point, unit)),
                }
                self.edge = 0;
                Gesture::Started
            }
            MouseEventKind::Drag(MouseButton::Left) if dragging => {
                self.edge = if event.row < area.y {
                    -1
                } else if event.row >= area.bottom() {
                    1
                } else {
                    0
                };
                if let Some(selection) = &mut self.selection {
                    selection.drag_to(point);
                }
                Gesture::Dragging
            }
            MouseEventKind::Up(MouseButton::Left) if dragging => {
                self.edge = 0;
                let Some(selection) = &mut self.selection else {
                    return Gesture::Ignored;
                };
                selection.drag_to(point);
                selection.dragging = false;
                if selection.selects() {
                    self.copy = true;
                    Gesture::Selected
                } else {
                    self.caret = Some(selection.anchor);
                    self.selection = None;
                    Gesture::Clicked
                }
            }
            MouseEventKind::Down(MouseButton::Right) if inside && self.selection.is_some() => {
                self.copy = true;
                Gesture::Copy
            }
            _ => Gesture::Ignored,
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.selection.is_some()
    }

    /// Where the selection started.
    pub(crate) fn anchor(&self) -> Option<Point> {
        self.selection.as_ref().map(|selection| selection.anchor)
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|selection| selection.dragging)
    }

    /// The way to scroll while the pointer is held past an edge, or 0.
    pub(crate) fn edge(&self) -> isize {
        if self.is_dragging() { self.edge } else { 0 }
    }

    /// After the view scrolled `rows` at the edge, move the end with it.
    pub(crate) fn follow_edge(&mut self, rows: isize) {
        if let Some(selection) = &mut self.selection {
            let head = selection.head();
            selection.drag_to(Point {
                row: head.row.saturating_add_signed(rows),
                col: head.col,
            });
        }
    }

    pub(crate) fn shift(&mut self, rows: isize) {
        if let Some(selection) = &mut self.selection {
            selection.shift(rows);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.selection = None;
        self.caret = None;
        self.text.clear();
        self.copy = false;
        self.edge = 0;
    }

    /// The selected text as last drawn.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The text to copy, once, after a release or a copy request.
    pub(crate) fn take_copy(&mut self) -> Option<String> {
        std::mem::take(&mut self.copy)
            .then(|| self.text.clone())
            .filter(|text| !text.is_empty())
    }

    /// Paint the selection on `visible`, whose first row is content row
    /// `first`, and keep the text it covers.
    pub(crate) fn draw(
        &mut self,
        rows: &impl Rows,
        visible: &mut [Line<'static>],
        first: usize,
        style: Style,
    ) {
        let Some(range) = self
            .selection
            .as_ref()
            .and_then(|selection| selection.range(rows))
        else {
            self.text.clear();
            return;
        };
        highlight(rows, range, visible, first, style);
        self.text = text(rows, range);
    }
}

/// The text of `range`, with gutters skipped and wrapped rows joined.
pub(crate) fn text(rows: &impl Rows, (start, end): (Point, Point)) -> String {
    let mut out = String::new();
    for row in start.row..=end.row {
        let Some(line) = rows.line(row) else {
            break;
        };
        let cells = row_cells(rows, row, (start, end));
        if row > start.row {
            match rows.copy(row).join {
                Join::NewLine => out.push('\n'),
                Join::Space => out.push(' '),
                Join::Direct => {}
            }
        }
        out.push_str(cell_text(line, cells).trim_end());
    }
    out
}

/// The cells of `row` that `range` selects, from after the gutter to the
/// end of the row's text.
pub(crate) fn row_cells(
    rows: &impl Rows,
    row: usize,
    (start, end): (Point, Point),
) -> Range<usize> {
    let gutter = rows.copy(row).gutter;
    let text_end = rows.line(row).map_or(0, text_width);
    let from = if row == start.row { start.col } else { 0 }.max(gutter);
    let to = if row == end.row { end.col } else { usize::MAX }.min(text_end);
    from..to.max(from)
}

/// Paint the selected cells of the visible rows. `first` is the content row
/// of `visible[0]`.
pub(crate) fn highlight(
    rows: &impl Rows,
    range: (Point, Point),
    visible: &mut [Line<'static>],
    first: usize,
    style: Style,
) {
    for (offset, line) in visible.iter_mut().enumerate() {
        let row = first + offset;
        if row < range.0.row || row > range.1.row {
            continue;
        }
        let cells = row_cells(rows, row, range);
        if !cells.is_empty() {
            paint(line, cells, style);
        }
    }
}

/// Restyle `cells` of `line` with `style` on top, and return their text.
pub(crate) fn paint(line: &mut Line<'static>, cells: Range<usize>, style: Style) -> String {
    let mut column = 0;
    let mut text = String::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    for span in std::mem::take(&mut line.spans) {
        for glyph in span.content.graphemes(true) {
            let next = column + display_width(glyph);
            let selected = column < cells.end && next > cells.start;
            let ink = if selected {
                span.style.patch(style)
            } else {
                span.style
            };
            if selected {
                text.push_str(glyph);
            }
            if let Some(previous) = spans.last_mut().filter(|previous| previous.style == ink) {
                previous.content.to_mut().push_str(glyph);
            } else {
                spans.push(Span::styled(glyph.to_owned(), ink));
            }
            column = next;
        }
    }
    line.spans = spans;
    text
}

/// How each row of `rows`, wrapped from `source`, continues the one above.
/// `indents` are the cells the wrap put before the first row and the rest.
/// A row that starts after a space the wrap dropped joins with a space; one
/// cut inside a word joins directly.
pub(crate) fn wrap_joins(
    source: &Line<'_>,
    rows: &[Line<'_>],
    [first, rest]: [usize; 2],
) -> Vec<Join> {
    let source = line_text(source);
    let mut cursor = 0;
    let mut after_space = false;
    let mut joins = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let text = line_text(row);
        let indent = if index == 0 { first } else { rest };
        let piece = cell_text(row, indent..usize::MAX);
        let needle = piece.trim();
        let found = (!needle.is_empty())
            .then(|| source[cursor..].find(needle))
            .flatten();
        joins.push(match found {
            _ if index == 0 => Join::NewLine,
            Some(offset) => {
                let gap = &source[cursor..cursor + offset];
                if after_space || gap.chars().any(char::is_whitespace) {
                    Join::Space
                } else {
                    Join::Direct
                }
            }
            None => Join::Space,
        });
        if let Some(offset) = found {
            cursor += offset + needle.len();
        }
        after_space = text.ends_with(char::is_whitespace);
    }
    joins
}

fn line_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// The text in `cells` of `line`. A wide character counts when any of its
/// cells is inside.
fn cell_text(line: &Line<'_>, cells: Range<usize>) -> String {
    let mut column = 0;
    let mut text = String::new();
    for span in &line.spans {
        for glyph in span.content.graphemes(true) {
            let next = column + display_width(glyph);
            if column < cells.end && next > cells.start {
                text.push_str(glyph);
            }
            column = next;
        }
    }
    text
}

/// The width of the row without trailing spaces, such as the padding that
/// fills a row's background.
fn text_width(line: &Line<'_>) -> usize {
    display_width(line_text(line).trim_end())
}

/// The cells of the word at `point`, or of the single cell when it isn't in
/// a word.
fn word_at(rows: &impl Rows, point: Point) -> Option<Range<usize>> {
    let line = rows.line(point.row)?;
    let gutter = rows.copy(point.row).gutter;
    let text = line_text(line);
    let mut column = 0;
    for (_, word) in text.split_word_bound_indices() {
        let width = display_width(word);
        if (column..column + width).contains(&point.col) {
            let start = column.max(gutter);
            return Some(start..(column + width).max(start));
        }
        column += width;
    }
    Some(point.col..point.col + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows<'a>(lines: &'a [Line<'static>], copies: &'a [RowCopy]) -> Lines<'a> {
        Lines { lines, copies }
    }

    /// The text `selection` covers, as it would be pasted.
    fn copied(selection: &Selection, rows: &impl Rows) -> String {
        selection
            .range(rows)
            .map(|range| text(rows, range))
            .unwrap_or_default()
    }

    fn at(row: usize, col: usize) -> Point {
        Point { row, col }
    }

    const GUTTER: RowCopy = RowCopy {
        gutter: 2,
        join: Join::NewLine,
    };
    const WRAPPED: RowCopy = RowCopy {
        gutter: 2,
        join: Join::Space,
    };

    #[test]
    fn a_drag_copies_without_gutters_and_joins_wrapped_rows() {
        let lines = [
            Line::raw("• The reply wraps"),
            Line::raw("  across rows."),
            Line::raw("  A new line   "),
        ];
        let copies = [GUTTER, WRAPPED, GUTTER];
        let mut selection = Selection::start(at(0, 0), Unit::Character);
        selection.drag_to(at(2, 30));
        assert_eq!(
            copied(&selection, &rows(&lines, &copies)),
            "The reply wraps across rows.\nA new line"
        );
    }

    #[test]
    fn a_click_without_a_drag_selects_nothing() {
        let lines = [Line::raw("text")];
        let selection = Selection::start(at(0, 1), Unit::Character);
        assert_eq!(selection.range(&rows(&lines, &[])), None);
    }

    #[test]
    fn a_word_and_a_line_follow_their_units() {
        let lines = [
            Line::raw("• call map_agent_event now"),
            Line::raw("  and https://example.com/a"),
            Line::raw("  /long/path"),
            Line::raw("  next"),
        ];
        let copies = [
            GUTTER,
            WRAPPED,
            RowCopy {
                gutter: 2,
                join: Join::Direct,
            },
            GUTTER,
        ];
        let rows = rows(&lines, &copies);
        let word = Selection::start(at(0, 9), Unit::Word);
        assert_eq!(copied(&word, &rows), "map_agent_event");
        let line = Selection::start(at(1, 5), Unit::Line);
        assert_eq!(
            copied(&line, &rows),
            "call map_agent_event now and https://example.com/a/long/path"
        );
    }

    #[test]
    fn a_backwards_drag_selects_the_same_text() {
        let lines = [Line::raw("abcdef")];
        let mut selection = Selection::start(at(0, 4), Unit::Character);
        selection.drag_to(at(0, 1));
        assert_eq!(copied(&selection, &rows(&lines, &[])), "bcde");
    }

    #[test]
    fn highlighting_skips_the_gutter_and_the_padding() {
        let lines = [Line::raw("• hi    ")];
        let copies = [GUTTER];
        let mut selection = Selection::start(at(0, 0), Unit::Character);
        selection.drag_to(at(0, 7));
        let rows = rows(&lines, &copies);
        let range = selection.range(&rows).unwrap();
        let mut visible = lines.to_vec();
        let style = Style::new().add_modifier(ratatui::style::Modifier::REVERSED);
        highlight(&rows, range, &mut visible, 0, style);
        let painted: Vec<_> = visible[0]
            .spans
            .iter()
            .filter(|span| span.style == style)
            .map(|span| span.content.to_string())
            .collect();
        assert_eq!(painted, ["hi"]);
    }

    #[test]
    fn wrapped_rows_join_with_a_space_or_directly() {
        let source = Line::raw("see https://example.com/very/long now");
        let rows = [
            Line::raw("• see"),
            Line::raw("  https://example.com/"),
            Line::raw("  very/long now"),
        ];
        assert_eq!(
            wrap_joins(&source, &rows, [2, 2]),
            [Join::NewLine, Join::Space, Join::Direct]
        );
    }

    #[test]
    fn presses_on_one_cell_count_up_to_a_line_and_start_again() {
        let mut clicks = Clicks::default();
        assert_eq!(clicks.press(3, 4), Unit::Character);
        assert_eq!(clicks.press(3, 4), Unit::Word);
        assert_eq!(clicks.press(3, 4), Unit::Line);
        assert_eq!(clicks.press(3, 4), Unit::Character);
        assert_eq!(clicks.press(5, 4), Unit::Character);
    }
}
