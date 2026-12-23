// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
//! List spacing is a layout policy, not a streaming boundary. Completed redrawable lists use
//! uniform sibling separators; streaming lists stay compact until source-backed consolidation.

use ratatui::text::Line;

use crate::selection::Join;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ListSpacing {
    /// Preserve the historical spacing for terminal-owned scrollback.
    #[default]
    AfterMultiline,
    /// Do not add separators between siblings while an owned transcript streams.
    Compact,
    /// Separate every sibling if any item occupies multiple rendered rows.
    Uniform,
}

#[derive(Default)]
pub(super) struct UniformList {
    pub(super) has_item: bool,
    pub(super) multiline: bool,
    pub(super) separators: Vec<usize>,
}

impl UniformList {
    pub(super) fn finish(self, lines: &mut Vec<Line<'static>>, joins: &mut Vec<Join>) {
        if self.multiline {
            return;
        }
        let Some(&start) = self.separators.first() else {
            return;
        };
        // Only remove this list's provisional separators, preserving source and link metadata.
        let keep = |offset: usize| !self.separators.contains(&(start + offset));
        let tail = lines.split_off(start);
        lines.extend(
            tail.into_iter()
                .enumerate()
                .filter_map(|(offset, line)| keep(offset).then_some(line)),
        );
        let tail = joins.split_off(start.min(joins.len()));
        joins.extend(
            tail.into_iter()
                .enumerate()
                .filter_map(|(offset, join)| keep(offset).then_some(join)),
        );
    }
}
