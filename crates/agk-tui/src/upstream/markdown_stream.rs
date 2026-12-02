// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted for AGK. See THIRD_PARTY.md in this crate.

/// Keep streaming Markdown source intact for reflow and syntax highlighting.
#[derive(Default)]
pub(crate) struct MarkdownStreamCollector {
    buffer: String,
}

impl MarkdownStreamCollector {
    pub fn push_delta(&mut self, delta: &str) {
        self.buffer.push_str(delta);
    }

    pub fn source(&self) -> &str {
        &self.buffer
    }

    pub fn finalize_and_take_source(&mut self) -> String {
        std::mem::take(&mut self.buffer)
    }
}
