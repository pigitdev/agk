use std::ops::Range;

use ratatui::{style::Style, text::Span};

use crate::surface;

/// A case-insensitive subsequence query shared by the terminal pickers.
pub(super) struct Query {
    text: String,
    characters: Vec<char>,
}

pub(super) struct Match {
    pub score: usize,
    positions: Vec<Range<usize>>,
}

impl Match {
    /// Where the match begins in the candidate, in bytes.
    pub fn start(&self) -> Option<usize> {
        self.positions.first().map(|range| range.start)
    }
}

impl Query {
    pub fn new(text: &str) -> Self {
        let text = text.trim().to_lowercase();
        let characters = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        Self { text, characters }
    }

    pub fn find(&self, candidate: &str) -> Option<Match> {
        self.search(candidate, true)
    }

    /// Like [`Query::find`], but only where the query appears whole, as for
    /// long text where scattered letters would match almost anything.
    pub fn find_whole(&self, candidate: &str) -> Option<Match> {
        self.search(candidate, false)
    }

    fn search(&self, candidate: &str, scattered: bool) -> Option<Match> {
        if self.characters.is_empty() {
            return Some(Match {
                score: 0,
                positions: Vec::new(),
            });
        }
        let mut folded = String::new();
        let mut mapping = Vec::new();
        for (index, ch) in candidate.char_indices() {
            let next = index + ch.len_utf8();
            for lower in ch.to_lowercase() {
                mapping.push((folded.len(), lower, index..next));
                folded.push(lower);
            }
        }
        if let Some(start) = folded.find(&self.text) {
            let end = start + self.text.len();
            let positions = mapping
                .into_iter()
                .filter_map(|(index, _, range)| (start <= index && index < end).then_some(range))
                .collect();
            let tier: usize = if start == 0 { 2000 } else { 1000 };
            return Some(Match {
                score: tier - start.min(500),
                positions,
            });
        }
        if !scattered {
            return None;
        }

        let mut positions = Vec::with_capacity(self.characters.len());
        let mut iter = mapping.into_iter();
        for wanted in &self.characters {
            let (_, _, range) = iter.find(|(_, ch, _)| ch == wanted)?;
            positions.push(range);
        }
        let first = positions.first()?.start;
        let last = positions.last()?.end;
        let skipped = last
            - first
            - positions
                .iter()
                .map(|range| range.len())
                .sum::<usize>()
                .min(last - first);
        Some(Match {
            score: 500 - (first + skipped.saturating_mul(3)).min(499),
            positions,
        })
    }

    pub fn score(&self, fields: &[(&str, usize)]) -> Option<usize> {
        fields
            .iter()
            .filter_map(|(field, weight)| self.find(field).map(|found| found.score + weight))
            .max()
    }

    pub fn spans(&self, text: &str, base: Style) -> Vec<Span<'static>> {
        let Some(found) = self.find(text) else {
            return vec![Span::styled(text.to_owned(), base)];
        };
        let mut spans = Vec::new();
        let mut cursor = 0;
        for range in found.positions {
            if range.start < cursor {
                continue;
            }
            if range.start > cursor {
                spans.push(Span::styled(text[cursor..range.start].to_owned(), base));
            }
            spans.push(Span::styled(
                text[range.clone()].to_owned(),
                surface::accent().underlined(),
            ));
            cursor = range.end;
        }
        if cursor < text.len() {
            spans.push(Span::styled(text[cursor..].to_owned(), base));
        }
        spans
    }
}
