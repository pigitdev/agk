use std::collections::VecDeque;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

use crate::upstream::paste_burst::{CharDecision, FlushResult, PasteBurst};
use crate::upstream::width::display_width;

const DRAFT_LIMIT: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Composer {
    draft: String,
    cursor: usize,
    history: VecDeque<String>,
    recall: Option<usize>,
    before_recall: String,
    paste: PasteBurst,
}

impl Composer {
    pub fn text(&self) -> &str {
        &self.draft
    }

    pub fn replace(&mut self, text: &str) {
        self.paste.clear_after_explicit_paste();
        self.draft.clear();
        self.cursor = 0;
        self.recall = None;
        self.before_recall.clear();
        self.insert(text);
    }

    pub fn active(&self) -> bool {
        self.paste.is_active()
    }

    pub fn tick(&mut self) {
        match self.paste.flush_if_due(Instant::now()) {
            FlushResult::Paste(text) => self.insert(&text),
            FlushResult::Typed(ch) => self.insert(ch.encode_utf8(&mut [0; 4])),
            FlushResult::None => {}
        }
    }

    pub fn explicit_paste(&mut self, text: &str) {
        self.flush();
        self.paste.clear_after_explicit_paste();
        self.insert(text);
    }

    fn flush(&mut self) {
        if let Some(text) = self.paste.flush_before_modified_input() {
            self.insert(&text);
        }
    }

    fn insert(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let available = DRAFT_LIMIT - self.draft.len();
        let mut retained = String::new();
        for ch in text
            .chars()
            .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        {
            if retained.len() + ch.len_utf8() > available {
                break;
            }
            retained.push(ch);
        }
        self.draft.insert_str(self.cursor, &retained);
        self.cursor += retained.len();
    }

    fn insert_char(&mut self, ch: char, now: Instant) {
        if self.draft.len() + self.paste.buffered_bytes() + ch.len_utf8() > DRAFT_LIMIT {
            return;
        }
        let decision = if ch.is_ascii() {
            Some(self.paste.on_plain_char(ch, now))
        } else {
            self.paste.on_plain_char_no_hold(now)
        };
        match decision {
            Some(CharDecision::RetainFirstChar) => {}
            Some(CharDecision::BufferAppend | CharDecision::BeginBufferFromPending) => {
                self.paste.append_char_to_buffer(ch, now);
            }
            Some(CharDecision::BeginBuffer { retro_chars }) => {
                if let Some(grab) = self.paste.decide_begin_buffer(
                    now,
                    &self.draft[..self.cursor],
                    usize::from(retro_chars),
                ) {
                    self.draft
                        .drain(grab.start_byte..grab.start_byte + grab.grabbed.len());
                    self.cursor = grab.start_byte;
                    self.paste.append_char_to_buffer(ch, now);
                } else {
                    self.insert(ch.encode_utf8(&mut [0; 4]));
                }
            }
            None => self.insert(ch.encode_utf8(&mut [0; 4])),
        }
    }

    pub fn key(&mut self, key: KeyEvent, allow_submit: bool) -> Option<String> {
        let now = Instant::now();
        self.tick();
        if let KeyCode::Char(ch) = key.code
            && !ch.is_control()
            && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
        {
            self.insert_char(ch, now);
            return None;
        }
        if key.code == KeyCode::Enter
            && key.modifiers == KeyModifiers::NONE
            && self.paste.append_control_char_if_active('\n', now)
        {
            return None;
        }
        let burst = self.paste.newline_should_insert_instead_of_submit(now);
        self.flush();
        self.paste.clear_window_after_non_char();

        match key.code {
            KeyCode::Enter
                if burst
                    || key
                        .modifiers
                        .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.insert("\n");
            }
            KeyCode::Enter if allow_submit && !self.draft.trim().is_empty() => {
                self.cursor = 0;
                self.recall = None;
                self.before_recall.clear();
                return Some(std::mem::take(&mut self.draft));
            }
            KeyCode::Left => self.cursor = self.previous_boundary(),
            KeyCode::Right => self.cursor = self.next_boundary(),
            KeyCode::Home => {
                self.cursor = self.draft[..self.cursor]
                    .rfind('\n')
                    .map_or(0, |index| index + 1)
            }
            KeyCode::End => {
                self.cursor = self.draft[self.cursor..]
                    .find('\n')
                    .map_or(self.draft.len(), |index| self.cursor + index)
            }
            KeyCode::Backspace => {
                let start = self.previous_boundary();
                self.draft.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Delete => {
                self.draft.drain(self.cursor..self.next_boundary());
            }
            KeyCode::Up => self.move_history(true),
            KeyCode::Down => self.move_history(false),
            _ => {}
        }
        None
    }

    fn previous_boundary(&self) -> usize {
        self.draft[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self) -> usize {
        self.cursor
            + self.draft[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    pub fn remember(&mut self, prompt: &str) {
        if self.history.back().is_none_or(|last| last != prompt) {
            self.history.push_back(prompt.to_owned());
            if self.history.len() > 100 {
                self.history.pop_front();
            }
        }
    }

    fn move_history(&mut self, older: bool) {
        let next = match (older, self.recall) {
            (true, Some(index)) => Some(index.saturating_sub(1)),
            (true, None) => {
                if self.history.is_empty() {
                    return;
                }
                self.before_recall = self.draft.clone();
                Some(self.history.len() - 1)
            }
            (false, Some(index)) => (index + 1 < self.history.len()).then_some(index + 1),
            (false, None) => return,
        };
        self.recall = next;
        self.draft = match next {
            Some(index) => self.history[index].clone(),
            None => std::mem::take(&mut self.before_recall),
        };
        self.cursor = self.draft.len();
    }

    pub fn rows(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let mut rows = Vec::new();
        let mut line = String::new();
        let mut column = 0;
        let mut caret = None;
        for (index, glyph) in self.draft.grapheme_indices(true) {
            let display = if glyph == "\t" { "    " } else { glyph };
            let char_width = display_width(display);
            if column > 0 && column + char_width > width {
                rows.push(std::mem::take(&mut line));
                column = 0;
            }
            if index >= self.cursor && caret.is_none() {
                caret = Some((rows.len(), column));
            }
            if glyph == "\n" {
                rows.push(std::mem::take(&mut line));
                column = 0;
            } else {
                line.push_str(display);
                column += char_width;
            }
        }
        rows.push(line);
        if column >= width && caret.is_none() {
            rows.push(String::new());
            column = 0;
        }
        let caret = caret.unwrap_or((rows.len() - 1, column));
        (rows, caret)
    }
}
