use std::collections::VecDeque;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use self::paste_burst::{CharDecision, FlushResult, PasteBurst};
use self::rows::VisualRows;

pub(crate) mod paste_burst;
mod rows;
mod wrapping;

const DRAFT_LIMIT: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Composer {
    draft: String,
    cursor: usize,
    editor_width: usize,
    scroll: usize,
    preferred_column: Option<usize>,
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
        self.after_edit();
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
                    self.after_edit();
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

        if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.preferred_column = None;
        }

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
                self.scroll = 0;
                return Some(std::mem::take(&mut self.draft));
            }
            KeyCode::Left
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
            {
                self.cursor = self.previous_word();
                self.align_caret();
            }
            KeyCode::Right
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
            {
                self.cursor = self.next_word();
                self.align_caret();
            }
            KeyCode::Left => self.cursor = self.previous_boundary(),
            KeyCode::Right => self.cursor = self.next_boundary(),
            KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => self.line_edge(true),
            KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => self.line_edge(false),
            KeyCode::Home => self.line_edge(true),
            KeyCode::End => self.line_edge(false),
            KeyCode::Backspace => self.delete(self.previous_boundary(), self.cursor),
            KeyCode::Delete => self.delete(self.cursor, self.next_boundary()),
            KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                self.delete(self.previous_word(), self.cursor);
            }
            KeyCode::Up => self.move_vertical(true),
            KeyCode::Down => self.move_vertical(false),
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
        self.cursor = if older { 0 } else { self.draft.len() };
        self.preferred_column = None;
    }

    pub fn viewport(&mut self, width: usize, max_height: usize) -> (Vec<String>, (usize, usize)) {
        self.editor_width = width.max(1);
        let rows = self.visual_rows();
        let (row, column) = rows.cursor(&self.draft, self.cursor);
        let visible = rows.len().min(max_height.max(1));
        self.scroll = self.scroll.clamp(
            row.saturating_sub(visible - 1),
            row.min(rows.len() - visible),
        );
        (
            rows.display(&self.draft, self.scroll, visible),
            (row - self.scroll, column),
        )
    }

    fn visual_rows(&self) -> VisualRows {
        VisualRows::new(&self.draft, self.editor_width.max(1))
    }

    fn move_vertical(&mut self, up: bool) {
        let edge = if up { 0 } else { self.draft.len() };
        if self.cursor == edge {
            self.move_history(up);
            return;
        }
        let rows = self.visual_rows();
        let (row, column) = rows.cursor(&self.draft, self.cursor);
        let target = if up {
            row.checked_sub(1)
        } else {
            (row + 1 < rows.len()).then_some(row + 1)
        };
        if let Some(target) = target {
            let column = *self.preferred_column.get_or_insert(column);
            self.cursor = rows.offset(&self.draft, target, column);
        } else {
            self.cursor = edge;
            self.preferred_column = None;
        }
    }

    fn line_edge(&mut self, start: bool) {
        let rows = self.visual_rows();
        let (row, _) = rows.cursor(&self.draft, self.cursor);
        let column = if start { 0 } else { usize::MAX };
        self.cursor = rows.offset(&self.draft, row, column);
    }

    fn previous_word(&self) -> usize {
        self.draft[..self.cursor]
            .unicode_word_indices()
            .next_back()
            .map_or(0, |(start, _)| start)
    }

    fn next_word(&self) -> usize {
        self.draft[self.cursor..]
            .unicode_word_indices()
            .next()
            .map_or(self.draft.len(), |(start, word)| {
                self.cursor + start + word.len()
            })
    }

    fn delete(&mut self, start: usize, end: usize) {
        self.draft.drain(start..end);
        self.cursor = start;
        self.after_edit();
    }

    fn after_edit(&mut self) {
        self.preferred_column = None;
        self.align_caret();
    }

    fn align_caret(&mut self) {
        // Editing can join text on either side of the caret into a new grapheme.
        let mut caret = GraphemeCursor::new(self.cursor, self.draft.len(), true);
        if caret.is_boundary(&self.draft, 0) == Ok(false) {
            self.cursor = caret
                .next_boundary(&self.draft, 0)
                .ok()
                .flatten()
                .unwrap_or(self.draft.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_keys_move_through_wrapped_draft_before_history() {
        let mut editor = Composer::default();
        editor.remember("earlier");
        editor.replace("alpha beta\nx\nlast line");
        assert_eq!(editor.viewport(7, 2).1, (1, 4));

        editor.key(KeyCode::Up.into(), false);
        assert_eq!(editor.viewport(7, 2).1, (0, 4));
        editor.key(KeyCode::Up.into(), false);
        assert_eq!(&editor.draft[..editor.cursor], "alpha beta\nx");
        editor.key(KeyCode::Up.into(), false);
        assert_eq!(&editor.draft[..editor.cursor], "alpha beta");
        editor.key(KeyCode::Up.into(), false);
        assert_eq!(&editor.draft[..editor.cursor], "alph");
        editor.key(KeyCode::Up.into(), false);
        assert_eq!(editor.cursor, 0);
        editor.key(KeyCode::Up.into(), false);
        assert_eq!(editor.text(), "earlier");
        editor.key(KeyCode::Down.into(), false);
        editor.key(KeyCode::Down.into(), false);
        assert_eq!(editor.text(), "alpha beta\nx\nlast line");
    }

    #[test]
    fn insertion_keeps_cursor_on_grapheme_boundary() {
        let mut editor = Composer::default();
        editor.replace("👩👩");
        editor.key(KeyCode::Left.into(), false);
        editor.explicit_paste("\u{200d}");
        assert_eq!(editor.text(), "👩‍👩");
        assert_eq!(editor.cursor, editor.draft.len());
        editor.key(KeyCode::Backspace.into(), false);
        assert!(editor.text().is_empty());
    }
}
