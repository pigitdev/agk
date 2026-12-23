use std::{path::Path, time::Duration};

use ratatui::text::{Line, Span};
use serde_json::Value;
use similar::{ChangeTag, TextDiff};
use snout_core::ToolFileChange;

use crate::{surface, text::safe_text};

use self::render::{line_number_width, render_line};
use super::highlight;

mod render;

pub(crate) struct FileDiff {
    pub path: String,
    before: String,
    after: String,
    rendered: Option<(usize, Vec<Line<'static>>)>,
    counts: Option<(usize, usize)>,
}

impl FileDiff {
    pub(super) fn invalidate_render(&mut self) {
        self.rendered = None;
    }

    pub fn from_acp(part: &Value, workspace: &Path) -> Option<Self> {
        if part["type"] != "diff" {
            return None;
        }
        let snapshot = |value: &Value| {
            let text = value.as_str().unwrap_or_default();
            safe_text(
                &text[..text.floor_char_boundary(text.len().min(ToolFileChange::MAX_TEXT_BYTES))],
            )
        };
        let path = part["path"].as_str()?;
        let path = Path::new(path)
            .strip_prefix(workspace)
            .ok()
            .and_then(Path::to_str)
            .filter(|relative| !relative.is_empty())
            .unwrap_or(path);
        let path = safe_text(&path[..path.floor_char_boundary(path.len().min(4096))])
            .replace(['\n', '\t'], " ");
        Some(Self {
            path,
            before: snapshot(&part["oldText"]),
            after: snapshot(&part["newText"]),
            rendered: None,
            counts: None,
        })
    }

    pub(super) fn counts(&mut self) -> (usize, usize) {
        *self.counts.get_or_insert_with(|| {
            TextDiff::configure()
                .timeout(Duration::from_millis(40))
                .diff_lines(&self.before, &self.after)
                .iter_all_changes()
                .fold((0, 0), |(added, removed), change| match change.tag() {
                    ChangeTag::Insert => (added + 1, removed),
                    ChangeTag::Delete => (added, removed + 1),
                    ChangeTag::Equal => (added, removed),
                })
        })
    }

    pub fn lines(&mut self, width: usize) -> &[Line<'static>] {
        if self
            .rendered
            .as_ref()
            .is_none_or(|(cached_width, _)| *cached_width != width)
        {
            self.rendered = Some((width, self.render(width)));
        }
        self.rendered.as_ref().map_or(&[], |(_, lines)| lines)
    }

    fn render(&self, width: usize) -> Vec<Line<'static>> {
        let mut rows = vec![Line::styled(
            surface::fit(&self.path, width),
            surface::accent().underlined(),
        )];
        let diff = TextDiff::configure()
            .timeout(Duration::from_millis(40))
            .diff_lines(&self.before, &self.after);
        let groups = diff.grouped_ops(3);
        if groups.is_empty() {
            rows.push(Line::styled("No text changes", surface::quiet()));
            return rows;
        }

        let language = Path::new(&self.path)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        // Highlight each side as a block so multiline strings and comments keep their syntax.
        let before = highlight::code_lines(&self.before, language);
        let after = highlight::code_lines(&self.after, language);
        let gutter = line_number_width(before.len().max(after.len()));
        for (index, hunk) in groups.into_iter().enumerate() {
            if index > 0 {
                rows.push(Line::styled("  ⋮", surface::quiet()));
            }
            for op in hunk {
                for change in diff.iter_changes(&op) {
                    let (number, lines) = match change.tag() {
                        ChangeTag::Delete => (change.old_index(), &before),
                        ChangeTag::Insert | ChangeTag::Equal => (change.new_index(), &after),
                    };
                    let number = number.unwrap_or_default();
                    let fallback = [Span::raw(
                        change.value().trim_end_matches(['\r', '\n']).to_owned(),
                    )];
                    let spans = lines
                        .get(number)
                        .map_or(fallback.as_slice(), |line| line.spans.as_slice());
                    rows.extend(render_line(number + 1, change.tag(), spans, width, gutter));
                }
            }
        }
        rows
    }
}
