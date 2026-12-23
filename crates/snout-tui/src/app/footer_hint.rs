// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted for Snout. See THIRD_PARTY.md in this crate.

use ratatui::text::Line;

/// Choose a complete hint variant so narrow surfaces never display half a shortcut.
pub(crate) fn first_fitting_line(
    candidates: impl IntoIterator<Item = Line<'static>>,
    width: u16,
) -> Line<'static> {
    candidates
        .into_iter()
        .find(|line| line.width() <= usize::from(width))
        .unwrap_or_default()
}
