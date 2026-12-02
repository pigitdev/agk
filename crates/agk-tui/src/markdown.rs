// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted from the block and inline rendering in Codex's markdown_render.rs.

use pulldown_cmark::{
    Alignment, CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd,
};
use ratatui::{
    style::{Color, Style, Stylize},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::upstream::{width::display_width, wrapping::word_wrap_line};
use crate::{highlight, surface, transcript::safe_text};

pub(crate) fn render(source: &str, width: usize) -> Vec<Line<'static>> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut renderer = Renderer {
        lines: Vec::new(),
        spans: Vec::new(),
        styles: vec![Style::default()],
        prefixes: Vec::new(),
        lists: Vec::new(),
        code: None,
        link_target: None,
        table: None,
        separated: false,
        width: width.max(1),
    };
    for event in Parser::new_ext(source, options) {
        renderer.event(event);
    }
    renderer.flush();
    renderer.lines
}

struct Prefix {
    first: Option<Span<'static>>,
    continuation: Span<'static>,
}

struct Renderer {
    lines: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    styles: Vec<Style>,
    prefixes: Vec<Prefix>,
    lists: Vec<Option<u64>>,
    code: Option<(String, String)>,
    link_target: Option<String>,
    table: Option<Table>,
    separated: bool,
    width: usize,
}

impl Renderer {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) if self.code.is_some() => {
                if let Some((_, source)) = &mut self.code {
                    source.push_str(&text);
                }
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                for (index, text) in text.split('\n').enumerate() {
                    if index > 0 {
                        self.flush();
                    }
                    self.push(safe_text(text).replace('\t', "    "), Style::default());
                }
            }
            Event::Code(text) => self.push(safe_text(&text), code_ink()),
            Event::SoftBreak => self.push(" ".to_owned(), Style::default()),
            Event::HardBreak => self.flush(),
            Event::TaskListMarker(checked) => {
                self.push(
                    if checked { "☑ " } else { "☐ " }.to_owned(),
                    surface::accent(),
                );
            }
            Event::Rule => {
                self.flush();
                self.emit(
                    Line::styled("─".repeat(self.inner_width().min(36)), surface::quiet()),
                    None,
                );
                self.separated = true;
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                let mut style = surface::accent();
                if level == HeadingLevel::H1 {
                    style = style.underlined();
                } else if level >= HeadingLevel::H3 {
                    style = style.italic();
                }
                self.push_style(style);
            }
            Tag::Strong => self.push_style(Style::new().bold()),
            Tag::Emphasis => self.push_style(Style::new().italic()),
            Tag::Strikethrough => self.push_style(Style::new().crossed_out()),
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => {
                self.push_style(surface::link());
                if !matches!(link_type, LinkType::Autolink | LinkType::Email)
                    && !dest_url.is_empty()
                {
                    self.link_target = Some(safe_text(&dest_url));
                }
            }
            Tag::Image { .. } => self.push_style(surface::quiet().italic()),
            Tag::List(number) => self.lists.push(number),
            Tag::Item => {
                self.flush();
                let label = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let label = format!("{number}. ");
                        *number = number.saturating_add(1);
                        label
                    }
                    _ => "• ".to_owned(),
                };
                self.prefixes.push(Prefix {
                    continuation: Span::raw(" ".repeat(display_width(&label))),
                    first: Some(Span::styled(label, surface::accent())),
                });
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.prefixes.push(Prefix {
                    first: None,
                    continuation: Span::styled("│ ", surface::quiet()),
                });
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split(|ch: char| ch == ',' || ch.is_whitespace())
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((language, String::new()));
            }
            Tag::Table(alignment) => {
                self.flush();
                self.table = Some(Table {
                    alignment,
                    rows: Vec::new(),
                    row: Vec::new(),
                });
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Image => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                if let Some(target) = self.link_target.take() {
                    self.push(format!(" ({target})"), surface::quiet());
                }
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
                self.separated = true;
            }
            TagEnd::Paragraph => {
                self.flush();
                self.separated = true;
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.separated = true;
            }
            TagEnd::Item | TagEnd::BlockQuote(_) => {
                self.flush();
                self.prefixes.pop();
                self.separated = tag != TagEnd::Item;
            }
            TagEnd::CodeBlock => self.flush_code(),
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    table.row.push(Line::from(std::mem::take(&mut self.spans)));
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    table.rows.push(std::mem::take(&mut table.row));
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    for line in table.render(self.inner_width()) {
                        self.emit(line, None);
                    }
                    self.separated = true;
                }
            }
            _ => {}
        }
    }

    fn push_style(&mut self, style: Style) {
        self.styles.push(self.style().patch(style));
    }

    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn push(&mut self, text: String, style: Style) {
        self.spans
            .push(Span::styled(text, self.style().patch(style)));
    }

    fn inner_width(&self) -> usize {
        self.width
            .saturating_sub(self.prefixes.iter().map(|p| p.continuation.width()).sum())
            .max(1)
    }

    fn emit(&mut self, mut line: Line<'static>, rail: Option<Span<'static>>) {
        if std::mem::take(&mut self.separated) && !self.lines.is_empty() {
            self.lines.push(Line::default());
        }
        let mut prefix: Vec<_> = self
            .prefixes
            .iter_mut()
            .map(|p| p.first.take().unwrap_or_else(|| p.continuation.clone()))
            .collect();
        // Keep deep Markdown nesting readable in a narrow viewport.
        if prefix.iter().map(Span::width).sum::<usize>() >= self.width {
            prefix.clear();
        }
        prefix.extend(rail);
        prefix.append(&mut line.spans);
        line.spans = prefix;
        self.lines.push(line);
    }

    fn flush(&mut self) {
        if !self.spans.is_empty() {
            let line = Line::from(std::mem::take(&mut self.spans));
            for row in word_wrap_line(&line, self.inner_width()) {
                self.emit(row, None);
            }
        }
    }

    fn flush_code(&mut self) {
        let Some((language, source)) = self.code.take() else {
            return;
        };
        let rail = Span::styled("│ ", code_ink());
        let width = self.inner_width().saturating_sub(rail.width()).max(1);
        let label = surface::fit(&safe_text(&language), width);
        if !label.is_empty() {
            self.emit(Line::styled(label, surface::quiet()), Some(rail.clone()));
        }
        let source = source.replace('\t', "    ");
        for line in highlight::code_lines(&source, &language) {
            for row in wrap_code(line, width) {
                self.emit(row, Some(rail.clone()));
            }
        }
        self.separated = true;
    }
}

fn code_ink() -> Style {
    surface::ink(Color::Rgb(138, 72, 22), Color::Rgb(233, 192, 105))
}

fn wrap_code(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    if line.width() <= width {
        return vec![line];
    }
    let mut lines = Vec::new();
    let mut spans = Vec::new();
    let mut column = 0;
    for span in line.spans {
        let mut start = 0;
        for (index, grapheme) in span.content.grapheme_indices(true) {
            let cells = display_width(grapheme);
            if column > 0 && column + cells > width {
                if start < index {
                    spans.push(Span::styled(
                        span.content[start..index].to_owned(),
                        span.style,
                    ));
                }
                lines.push(Line::from(std::mem::take(&mut spans)));
                column = 0;
                start = index;
            }
            column += cells;
        }
        if start < span.content.len() {
            spans.push(Span::styled(span.content[start..].to_owned(), span.style));
        }
    }
    lines.push(Line::from(spans));
    lines
}

struct Table {
    alignment: Vec<Alignment>,
    rows: Vec<Vec<Line<'static>>>,
    row: Vec<Line<'static>>,
}

impl Table {
    fn render(self, width: usize) -> Vec<Line<'static>> {
        let count = self.alignment.len();
        let available = width.saturating_sub(count * 3 + 1);
        if count == 0 || available < count * 3 {
            return self
                .rows
                .into_iter()
                .flat_map(|row| {
                    let spans = row
                        .into_iter()
                        .enumerate()
                        .flat_map(|(index, mut cell)| {
                            if index > 0 {
                                cell.spans.insert(0, Span::styled(" │ ", surface::quiet()));
                            }
                            cell.spans
                        })
                        .collect::<Vec<_>>();
                    word_wrap_line(&Line::from(spans), width)
                })
                .collect();
        }
        let max_widths: Vec<_> = (0..count)
            .map(|column| {
                self.rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(Line::width)
                    .max()
                    .unwrap_or(0)
                    .max(3)
            })
            .collect();
        let mut widths = vec![3; count];
        let mut remaining = available - count * 3;
        while remaining > 0 {
            let mut grew = false;
            for (size, max) in widths.iter_mut().zip(&max_widths) {
                if *size < *max && remaining > 0 {
                    *size += 1;
                    remaining -= 1;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        let rule = |left: char, join: &str, right: char| {
            let bars = widths
                .iter()
                .map(|size| "─".repeat(size + 2))
                .collect::<Vec<_>>();
            Line::styled(
                format!("{left}{}{right}", bars.join(join)),
                surface::quiet(),
            )
        };
        let mut lines = vec![rule('┌', "┬", '┐')];
        for (index, row) in self.rows.into_iter().enumerate() {
            if index == 1 {
                lines.push(rule('├', "┼", '┤'));
            }
            let cells: Vec<_> = widths
                .iter()
                .enumerate()
                .map(|(column, size)| {
                    row.get(column)
                        .map_or_else(Vec::new, |cell| word_wrap_line(cell, *size))
                })
                .collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or(1).max(1);
            for y in 0..height {
                let mut spans = vec![Span::styled("│", surface::quiet())];
                for ((cell, size), align) in cells.iter().zip(&widths).zip(&self.alignment) {
                    let content = cell.get(y).cloned().unwrap_or_default();
                    let space = size.saturating_sub(content.width());
                    let leading = match align {
                        Alignment::Center => space / 2,
                        Alignment::Right => space,
                        _ => 0,
                    };
                    spans.push(Span::raw(" ".repeat(leading + 1)));
                    spans.extend(
                        content.spans.into_iter().map(
                            |span| {
                                if index == 0 { span.bold() } else { span }
                            },
                        ),
                    );
                    spans.push(Span::raw(" ".repeat(space - leading + 1)));
                    spans.push(Span::styled("│", surface::quiet()));
                }
                lines.push(Line::from(spans));
            }
        }
        lines.push(rule('└', "┴", '┘'));
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn keeps_block_structure_and_styled_table_cells() {
        let source = "# Heading\n\n> A **bold** quote with \x60code\x60.\n\n3. First\n   - Nested\n\n| Name | Count |\n| --- | ---: |\n| *Cats* | 2 |\n";
        let lines = render(source, 38);
        let rows = plain(&lines);
        assert!(rows.iter().any(|row| row.starts_with("│ A bold quote")));
        assert!(rows.contains(&"3. First".to_owned()));
        assert!(rows.contains(&"   • Nested".to_owned()));
        assert!(rows.contains(&"│ Cats │     2 │".to_owned()));
        assert!(lines.iter().any(|line| line.spans.iter().any(|span| {
            span.content == "Cats"
                && span
                    .style
                    .add_modifier
                    .contains(ratatui::style::Modifier::ITALIC)
        })));
        assert!(lines.iter().all(|line| line.width() <= 38));
    }

    #[test]
    fn unfinished_code_fence_keeps_its_syntax_and_indentation() {
        let lines = render("\x60\x60\x60rust,no_run\n    let count = 2;", 33);
        let rows = plain(&lines);
        assert_eq!(rows, ["│ rust", "│     let count = 2;"]);
        if surface::color_enabled() {
            assert!(
                lines[1]
                    .spans
                    .iter()
                    .filter_map(|span| span.style.fg)
                    .count()
                    > 2
            );
        }
    }
}
