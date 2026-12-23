use std::{
    collections::HashMap,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use crossterm::{
    cursor::{RestorePosition, SavePosition},
    queue,
};
use ratatui::{
    backend::{Backend, CrosstermBackend},
    buffer::{Buffer, Cell},
    layout::{Position, Rect},
    style::Modifier,
    text::Line,
};
use url::Url;

use crate::text::width::display_width;

#[derive(Default)]
pub(crate) struct Links(Vec<(Rect, Url)>);

impl Links {
    pub fn collect(&mut self, area: Rect, lines: &[Line<'_>], workspace: &Path, paths: &[&str]) {
        let mut exact = HashMap::new();
        for &path in paths {
            exact.insert(path, path);
        }
        for (row, line) in lines.iter().take(usize::from(area.height)).enumerate() {
            let y = area.y + row as u16;
            let text: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            for (start, word) in urls(&text) {
                let x = display_width(&text[..start]);
                if let Ok(url) = Url::parse(word)
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && x + display_width(word) <= usize::from(area.width)
                {
                    self.push(area.x + x as u16, y, display_width(word), url);
                }
            }
            let mut x = area.x;
            for span in &line.spans {
                if span.style.add_modifier.contains(Modifier::UNDERLINED) {
                    let label = span.content.trim_start();
                    let found = exact.get(label).copied().or_else(|| {
                        let prefix = label.strip_suffix('…')?;
                        if prefix.len() < 3 {
                            return None;
                        }
                        let mut matches = exact
                            .keys()
                            .copied()
                            .filter(|path| path.starts_with(prefix));
                        let only = matches.next()?;
                        matches.next().is_none().then_some(only)
                    });
                    if let Some(uri) = found.and_then(|path| file_uri(workspace, path)) {
                        let indent = span.width().saturating_sub(display_width(label));
                        let start = x.saturating_add(indent as u16);
                        let width = display_width(label);
                        if width <= usize::from(area.right().saturating_sub(start)) {
                            self.push(start, y, width, uri);
                        }
                    }
                }
                x = x.saturating_add(u16::try_from(span.width()).unwrap_or(u16::MAX));
            }
        }
    }

    fn push(&mut self, x: u16, y: u16, width: usize, target: Url) {
        if width != 0 && self.0.len() < 128 {
            self.0.push((Rect::new(x, y, width as u16, 1), target));
        }
    }

    pub fn prepare(self, buffer: &Buffer, previous: &mut Vec<Rect>) -> Vec<LinkCells> {
        let mut groups = Vec::new();
        // A previously linked cell can have the same text in the next frame.
        // Repaint it without a link even if Ratatui's buffer diff skipped it.
        for area in previous.drain(..) {
            if !self.0.iter().any(|(linked, _)| *linked == area) {
                groups.push(LinkCells::from_buffer(buffer, area, None));
            }
        }
        for (area, url) in self.0 {
            previous.push(area);
            groups.push(LinkCells::from_buffer(buffer, area, Some(url)));
        }
        groups
    }
}

pub(crate) struct LinkCells {
    cells: Vec<(u16, u16, Cell)>,
    url: Option<Url>,
}

impl LinkCells {
    fn from_buffer(buffer: &Buffer, area: Rect, url: Option<Url>) -> Self {
        let row = area.intersection(buffer.area);
        let mut cells = Vec::new();
        if !row.is_empty() {
            // A resize or overlay can place a wide glyph across the start of an old link.
            let mut x = row.x;
            if url.is_none()
                && x > buffer.area.x
                && display_width(buffer[Position::new(x - 1, row.y)].symbol()) > 1
            {
                x -= 1;
            }
            while x < row.right() {
                let cell = &buffer[Position::new(x, row.y)];
                cells.push((x, row.y, cell.clone()));
                x += u16::try_from(display_width(cell.symbol()).max(1)).unwrap_or(1);
            }
        }
        Self { cells, url }
    }

    pub fn draw(groups: Vec<Self>, backend: &mut CrosstermBackend<impl Write>) -> io::Result<()> {
        if groups.is_empty() {
            return Ok(());
        }
        queue!(backend, SavePosition)?;
        for group in groups {
            if let Some(url) = &group.url {
                write!(backend, "\x1b]8;;{url}\x1b\\")?;
            }
            Backend::draw(
                backend,
                group.cells.iter().map(|(x, y, cell)| (*x, *y, cell)),
            )?;
            if group.url.is_some() {
                backend.write_all(b"\x1b]8;;\x1b\\")?;
            }
        }
        queue!(backend, RestorePosition)
    }
}

fn file_uri(workspace: &Path, path: &str) -> Option<Url> {
    let path = Path::new(path);
    if path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    let absolute: PathBuf = workspace.join(path);
    absolute.strip_prefix(workspace).ok()?;
    Url::from_file_path(absolute).ok()
}

fn urls(line: &str) -> impl Iterator<Item = (usize, &str)> {
    line.match_indices("http").filter_map(|(start, _)| {
        let tail = &line[start..];
        if !tail.starts_with("http://") && !tail.starts_with("https://") {
            return None;
        }
        if line[..start].ends_with(|ch: char| ch.is_ascii_alphanumeric()) {
            return None;
        }
        let end = tail
            .find(|ch: char| {
                ch.is_whitespace() || ch.is_control() || matches!(ch, '<' | '>' | '"' | '`')
            })
            .unwrap_or(tail.len());
        let mut link = tail[..end].trim_end_matches(['.', ',', '!', ';', ':', '…']);
        while link.ends_with(')')
            && link.bytes().filter(|&ch| ch == b')').count()
                > link.bytes().filter(|&ch| ch == b'(').count()
        {
            link = &link[..link.len() - 1];
        }
        Some((start, link))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_keep_balanced_parentheses_and_exclude_surrounding_markup() {
        let line = "Docs (https://example.org/Function_(API)).";
        assert_eq!(
            urls(line).next(),
            Some((6, "https://example.org/Function_(API)"))
        );
    }

    #[test]
    fn file_uri_encodes_path_and_rejects_targets_outside_the_workspace() {
        let workspace = if cfg!(windows) {
            Path::new(r"C:\workspace")
        } else {
            Path::new("/workspace")
        };
        let target = file_uri(workspace, "source file#1.rs").unwrap();
        assert!(target.as_str().ends_with("/source%20file%231.rs"));
        assert!(file_uri(workspace, "../outside").is_none());
    }
}
