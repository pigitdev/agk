//! Selecting text with the mouse and copying it.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseEvent};
use ratatui::text::Line;

use super::{App, Notice, Panel};
use crate::bindings::Action;
use crate::clipboard::Copied;
use crate::selection::{Gesture, Lines};
use crate::surface;
use crate::transcript::TranscriptRows;

impl App<'_> {
    /// Route a mouse event to a selection being dragged, wherever the
    /// pointer is. Returns whether the event was used: a release that
    /// selected nothing is a click, and goes on to what was clicked.
    pub(super) fn drag_selection(&mut self, event: MouseEvent) -> bool {
        let gesture = if self.plans.selector.is_dragging() {
            let doc = self.plans.doc;
            let gesture = self.plans.selector.mouse(event, doc.area, doc.first);
            if gesture == Gesture::Selected {
                self.pane_pointer.reset();
            }
            gesture
        } else if self.selector.is_dragging() {
            self.conversation_selection(event)
        } else {
            Gesture::Ignored
        };
        matches!(gesture, Gesture::Dragging | Gesture::Selected)
    }

    /// Select in the plan's doc. A drag that selects cancels the click it
    /// started.
    pub(super) fn aside_selection(&mut self, event: MouseEvent) {
        let doc = self.plans.doc;
        match self.plans.selector.mouse(event, doc.area, doc.first) {
            Gesture::Started => self.clear_conversation_selection(),
            Gesture::Selected => self.pane_pointer.reset(),
            _ => {}
        }
    }

    /// Select in the conversation. While something is selected the view
    /// holds still, so new output can't move the text away.
    pub(super) fn conversation_selection(&mut self, event: MouseEvent) -> Gesture {
        let gesture = self
            .selector
            .mouse(event, self.transcript_area, self.transcript_first);
        match gesture {
            Gesture::Started => {
                self.plans.selector.clear();
                if self.selection_base.is_none() {
                    self.selection_followed = !self.scroll.is_away();
                    self.scroll.pin();
                }
                let width = self.transcript_area.width;
                self.selection_base = self
                    .selector
                    .anchor()
                    .and_then(|anchor| self.transcript.viewport(width, false).block_at(anchor.row));
            }
            Gesture::Selected => self.transcript_pointer.reset(),
            Gesture::Clicked => self.clear_conversation_selection(),
            Gesture::Ignored | Gesture::Dragging | Gesture::Copy => {}
        }
        gesture
    }

    /// Paint the conversation's selection on its visible rows. Rows above it
    /// may have moved, such as when an older entry left or a tool opened,
    /// so the selection moves with the entry it started in.
    pub(super) fn draw_conversation_selection(
        selector: &mut crate::selection::Selector,
        base: &mut Option<(usize, usize)>,
        rows: &TranscriptRows,
        visible: &mut [Line<'static>],
        first: usize,
    ) {
        if !selector.is_active() {
            return;
        }
        if let Some((entry, start)) = *base {
            match rows.block_start(entry) {
                Some(now) => {
                    selector.shift(now as isize - start as isize);
                    *base = Some((entry, now));
                }
                None => {
                    selector.clear();
                    *base = None;
                    return;
                }
            }
        }
        let lines = Lines {
            lines: &rows.lines,
            copies: &rows.copies,
        };
        selector.draw(&lines, visible, first, surface::selected());
    }

    fn clear_conversation_selection(&mut self) {
        if self.selector.is_active() || self.selection_base.is_some() {
            self.selector.clear();
            self.selection_base = None;
            if std::mem::take(&mut self.selection_followed) {
                self.scroll.latest();
            }
        }
    }

    pub(super) fn clear_selections(&mut self) {
        self.clear_conversation_selection();
        self.plans.selector.clear();
    }

    /// Keys while something is selected: Ctrl+C or Ctrl+Shift+C copy it and
    /// Esc lets it go. Any other key lets it go and does what it does.
    /// Returns whether the key was used.
    pub(super) fn selection_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press
            || matches!(key.code, KeyCode::Modifier(_))
            || !(self.selector.is_active() || self.plans.selector.is_active())
        {
            return false;
        }
        let text = if self.selector.is_active() {
            self.selector.text()
        } else {
            self.plans.selector.text()
        }
        .to_owned();
        let copy = Action::Quit.matches(key) || Action::CopySelection.matches(key);
        self.clear_selections();
        if copy && !text.is_empty() {
            self.copy_out(text);
            return true;
        }
        key.code == KeyCode::Esc
    }

    /// Copy what a release or a right-click selected, now that it is drawn.
    pub(super) fn copy_drawn_selection(&mut self) {
        let text = match &mut self.panel {
            Panel::Pager { view, .. } | Panel::Help(view) => view.take_copy(),
            _ => None,
        }
        .or_else(|| self.selector.take_copy())
        .or_else(|| self.plans.selector.take_copy());
        if let Some(text) = text {
            self.copy_out(text);
        }
    }

    /// Send `text` to the clipboard. How it went shows in the flash line.
    pub(super) fn copy_out(&mut self, text: String) {
        self.clipboard.copy(text);
    }

    pub(super) fn copied(&mut self, copied: Copied) {
        match copied {
            Copied::System { chars } => self.flash(format!("Copied {}", chars_label(chars))),
            Copied::Unavailable { text, reason } if !text.is_empty() => {
                match crate::terminal::copy_transcript_selection(&text) {
                    Ok(()) => self.flash(format!(
                        "Sent {} to the terminal to copy",
                        chars_label(text.chars().count())
                    )),
                    Err(error) => self.show_notice(Notice::error(&format!(
                        "Copy failed: {reason}; the terminal could not copy either: {error}"
                    ))),
                }
            }
            Copied::Unavailable { reason, .. } => {
                self.show_notice(Notice::error(&format!("Copy failed: {reason}")));
            }
        }
    }

    /// Whether a selection drag is held past an edge, so the view scrolls.
    pub(super) fn edge_scrolling(&self) -> bool {
        let pager = match &self.panel {
            Panel::Pager { view, .. } | Panel::Help(view) => view.is_edge_scrolling(),
            _ => false,
        };
        pager || self.selector.edge() != 0 || self.plans.selector.edge() != 0
    }

    /// Scroll one row toward the edge a selection drag is held past.
    pub(super) fn edge_scroll(&mut self) {
        if let Panel::Pager { view, .. } | Panel::Help(view) = &mut self.panel {
            view.edge_scroll();
            return;
        }
        if self.plans.edge_scroll() {
            return;
        }
        let edge = self.selector.edge();
        if edge != 0 {
            let before = self.scroll.top();
            self.scroll.scroll(edge);
            self.scroll.pin();
            self.selection_followed = false;
            let moved = self.scroll.top() as isize - before as isize;
            self.selector.follow_edge(moved);
        }
    }
}

fn chars_label(chars: usize) -> String {
    if chars == 1 {
        "1 char".to_owned()
    } else {
        format!("{chars} chars")
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{
        Event, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    use super::*;
    use crate::app::tests::test_app;
    use crate::app::view;
    use crate::terminal::links::Links;

    fn draw(app: &mut App<'_>, width: u16, height: u16) -> Vec<String> {
        let mut terminal =
            Terminal::new(TestBackend::new(width, height)).expect("a test terminal opens");
        terminal
            .draw(|frame| view::draw(frame, app, &mut Links::default()))
            .expect("the app draws");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        })
    }

    async fn send(app: &mut App<'_>, event: Event) {
        app.event(event).await.expect("the event is handled");
    }

    /// The screen position of the first `needle`.
    fn find(rows: &[String], needle: &str) -> (u16, u16) {
        rows.iter()
            .enumerate()
            .find_map(|(y, row)| {
                row.find(needle).map(|byte| {
                    let x = crate::text::width::display_width(&row[..byte]);
                    (x as u16, y as u16)
                })
            })
            .unwrap_or_else(|| panic!("{needle:?} is not on screen:\n{}", rows.join("\n")))
    }

    const ANSWER: &str = "The answer wraps across several rows of this narrow \
        window, and copying it gives back one line.\n\nA second paragraph.";

    fn answered_app() -> App<'static> {
        let mut app = test_app();
        app.transcript.submit("Explain it");
        app.transcript.update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": ANSWER},
        }));
        app.transcript.finish();
        app
    }

    #[tokio::test]
    async fn a_drag_in_the_conversation_copies_the_answer_as_written() {
        let mut app = answered_app();
        let rows = draw(&mut app, 40, 24);
        let (x, y) = find(&rows, "The answer");
        let (_, end) = find(&rows, "A second");
        let left = MouseButton::Left;
        let none = KeyModifiers::NONE;
        send(&mut app, mouse(MouseEventKind::Down(left), x, y, none)).await;
        send(&mut app, mouse(MouseEventKind::Drag(left), 39, end, none)).await;
        send(&mut app, mouse(MouseEventKind::Up(left), 39, end, none)).await;
        draw(&mut app, 40, 24);
        assert_eq!(
            app.selector.text(),
            "The answer wraps across several rows of this narrow window, and copying it \
             gives back one line.\n\nA second paragraph."
        );
        app.copy_drawn_selection();
        let chars = app.selector.text().chars().count();
        assert_eq!(app.clipboard.next().await, Copied::System { chars });
        app.copied(Copied::System { chars });
        assert_eq!(
            app.flash.as_ref().map(|flash| flash.text.as_str()),
            Some(format!("Copied {chars} chars").as_str())
        );
    }

    #[tokio::test]
    async fn a_double_click_takes_a_word_and_shift_click_extends_it() {
        let mut app = answered_app();
        let rows = draw(&mut app, 40, 24);
        let (x, y) = find(&rows, "answer");
        let left = MouseButton::Left;
        let none = KeyModifiers::NONE;
        for _ in 0..2 {
            send(&mut app, mouse(MouseEventKind::Down(left), x + 1, y, none)).await;
            send(&mut app, mouse(MouseEventKind::Up(left), x + 1, y, none)).await;
        }
        draw(&mut app, 40, 24);
        assert_eq!(app.selector.text(), "answer");
        let (x, y) = find(&rows, "several");
        let shift = KeyModifiers::SHIFT;
        send(&mut app, mouse(MouseEventKind::Down(left), x + 6, y, shift)).await;
        send(&mut app, mouse(MouseEventKind::Up(left), x + 6, y, shift)).await;
        draw(&mut app, 40, 24);
        assert_eq!(app.selector.text(), "answer wraps across several");
    }

    #[tokio::test]
    async fn ctrl_c_copies_a_selection_and_interrupts_without_one() {
        let mut app = answered_app();
        let rows = draw(&mut app, 40, 24);
        let (x, y) = find(&rows, "A second");
        let left = MouseButton::Left;
        let none = KeyModifiers::NONE;
        send(&mut app, mouse(MouseEventKind::Down(left), x, y, none)).await;
        send(&mut app, mouse(MouseEventKind::Drag(left), x + 7, y, none)).await;
        draw(&mut app, 40, 24);
        assert!(app.selector.is_dragging());
        let control_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        send(&mut app, Event::Key(control_c)).await;
        assert!(!app.selector.is_active());
        assert_eq!(app.clipboard.next().await, Copied::System { chars: 8 });
        assert!(app.quit_deadline.is_none());
        // With nothing selected, Ctrl+C asks to quit as before.
        send(&mut app, Event::Key(control_c)).await;
        assert!(app.quit_deadline.is_some());
    }

    #[tokio::test]
    async fn esc_lets_a_selection_go_and_the_view_follows_again() {
        let mut app = answered_app();
        let rows = draw(&mut app, 40, 24);
        let (x, y) = find(&rows, "The answer");
        let left = MouseButton::Left;
        let none = KeyModifiers::NONE;
        send(&mut app, mouse(MouseEventKind::Down(left), x, y, none)).await;
        send(&mut app, mouse(MouseEventKind::Up(left), x + 5, y, none)).await;
        assert!(app.selector.is_active());
        assert!(app.selection_followed);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        send(&mut app, Event::Key(esc)).await;
        assert!(!app.selector.is_active());
        assert!(!app.scroll.is_away());
    }

    #[tokio::test]
    async fn a_click_without_a_drag_selects_and_copies_nothing() {
        let mut app = answered_app();
        let rows = draw(&mut app, 40, 24);
        let (x, y) = find(&rows, "The answer");
        let left = MouseButton::Left;
        let none = KeyModifiers::NONE;
        send(&mut app, mouse(MouseEventKind::Down(left), x, y, none)).await;
        send(&mut app, mouse(MouseEventKind::Up(left), x, y, none)).await;
        assert!(!app.selector.is_active());
        draw(&mut app, 40, 24);
        app.copy_drawn_selection();
        assert!(!app.clipboard.is_copying());
    }
}
