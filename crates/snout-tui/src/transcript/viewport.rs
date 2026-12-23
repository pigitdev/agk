use std::{ops::Range, sync::Arc};

use crate::bindings::Action;
use crossterm::event::{KeyEvent, MouseEventKind};

pub(crate) const WHEEL_ROWS: isize = 3;

/// The wrapped rows contributed by one transcript entry. The identifier is
/// stable across streaming, disclosure changes, and eviction of older entries.
#[derive(Clone, Copy)]
pub(super) struct RowBlock {
    pub(super) entry: usize,
    pub(super) start: usize,
    pub(super) end: usize,
}

#[derive(Clone, Copy)]
struct Anchor {
    entry: usize,
    offset: usize,
}

/// Follow the tail until the reader moves away. An anchor refers to an entry
/// and a wrapped row within it, so updates above and below it cannot drag it.
#[derive(Default)]
pub(crate) struct Viewport {
    anchor: Option<Anchor>,
    blocks: Arc<[RowBlock]>,
    tail: Option<RowBlock>,
    top: usize,
    bottom: usize,
    height: usize,
}

impl Viewport {
    pub(super) fn show(
        &mut self,
        blocks: Arc<[RowBlock]>,
        total: usize,
        height: usize,
        focused: Option<usize>,
    ) -> Range<usize> {
        self.show_with_tail(blocks, None, total, height, focused)
    }

    pub(super) fn show_with_tail(
        &mut self,
        blocks: Arc<[RowBlock]>,
        tail: Option<RowBlock>,
        total: usize,
        height: usize,
        focused: Option<usize>,
    ) -> Range<usize> {
        self.blocks = blocks;
        self.tail = tail;
        self.height = height;
        self.bottom = total.saturating_sub(height);
        let was_at_top = self.top == 0;
        self.top = self.anchor.map_or(self.bottom, |anchor| {
            if self.blocks.is_empty() && self.tail.is_none() {
                return anchor.offset.min(self.bottom);
            }
            let index = self
                .blocks
                .partition_point(|block| block.entry < anchor.entry);
            self.blocks
                .get(index)
                .or_else(|| {
                    self.tail
                        .as_ref()
                        .filter(|block| block.entry >= anchor.entry)
                })
                .map_or(self.bottom, |block| {
                    if block.entry != anchor.entry {
                        // The anchored entry is gone, such as a live block that
                        // settled into a different entry. The reader's position
                        // no longer refers to anything: a reader at the very top
                        // stays there, and any other follows the tail rather
                        // than being stranded at the first surviving row.
                        return if was_at_top { 0 } else { self.bottom };
                    }
                    (block.start + anchor.offset)
                        .min(block.end.saturating_sub(1))
                        .min(self.bottom)
                })
        });
        if let Some(focused) = focused {
            let end = self.top.saturating_add(height);
            if focused < self.top || focused >= end {
                self.top = focused.min(self.bottom);
                self.pin();
            }
        }
        self.top..(self.top + height).min(total)
    }

    pub fn scroll(&mut self, delta: isize) {
        let next = self.top.saturating_add_signed(delta).min(self.bottom);
        if delta >= 0 && next == self.bottom {
            self.latest();
        } else if next != self.top {
            self.top = next;
            self.pin();
        }
    }

    /// Reveal newly opened detail rows while keeping the invocation visible.
    pub(super) fn reveal(&mut self, rows: Range<usize>, total: usize) -> Range<usize> {
        if rows.start < self.top || rows.end > self.top + self.height {
            self.top = rows
                .end
                .saturating_sub(self.height)
                .min(rows.start)
                .min(self.bottom);
            self.pin();
        }
        self.top..(self.top + self.height).min(total)
    }

    pub fn pin(&mut self) {
        let index = self.blocks.partition_point(|block| block.end <= self.top);
        self.anchor = Some(self.blocks.get(index).or(self.tail.as_ref()).map_or(
            Anchor {
                entry: 0,
                offset: self.top,
            },
            |block| Anchor {
                entry: block.entry,
                offset: self.top - block.start,
            },
        ));
    }

    pub fn first(&mut self) {
        self.top = 0;
        self.pin();
    }

    pub fn latest(&mut self) {
        self.top = self.bottom;
        self.anchor = None;
    }

    /// The row at the top of the view.
    pub fn top(&self) -> usize {
        self.top
    }

    pub fn is_away(&self) -> bool {
        self.top < self.bottom
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub(super) fn progress(&self) -> usize {
        self.top
            .saturating_mul(100)
            .checked_div(self.bottom)
            .unwrap_or(100)
    }

    pub fn key(&mut self, key: KeyEvent) -> bool {
        let page = self.height.saturating_sub(1).max(1) as isize;
        if Action::PageUp.matches(key) {
            self.scroll(-page);
        } else if Action::PageDown.matches(key) {
            self.scroll(page);
        } else if Action::First.matches(key) {
            self.first();
        } else if Action::Latest.matches(key) {
            self.latest();
        } else {
            return false;
        }
        true
    }

    pub fn wheel(&mut self, event: MouseEventKind) -> bool {
        let rows = match event {
            MouseEventKind::ScrollUp => -WHEEL_ROWS,
            MouseEventKind::ScrollDown => WHEEL_ROWS,
            _ => return false,
        };
        self.scroll(rows);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(lengths: &[usize]) -> (Arc<[RowBlock]>, usize) {
        let mut end = 0;
        let blocks = lengths
            .iter()
            .enumerate()
            .map(|(entry, len)| {
                let start = end;
                end += len;
                RowBlock { entry, start, end }
            })
            .collect();
        (blocks, end)
    }

    #[test]
    fn viewport_tracks_an_entry_through_growth_and_reflow_and_can_follow_again() {
        let mut view = Viewport::default();
        let (first, len) = blocks(&[4, 5, 8]);
        assert_eq!(view.show(first.clone(), len, 5, None), 12..17);
        view.scroll(-6);
        assert_eq!(view.show(first, len, 5, None), 6..11);
        let (changed, len) = blocks(&[8, 5, 8, 4]);
        assert_eq!(view.show(changed.clone(), len, 5, None), 10..15);
        view.latest();
        assert_eq!(view.show(changed, len, 5, None), 20..25);
    }

    #[test]
    fn viewport_keeps_its_entry_when_the_entries_above_it_go() {
        let mut view = Viewport::default();
        let (first, len) = blocks(&[4, 5, 8]);
        view.show(first, len, 5, None);
        view.scroll(-2);
        assert_eq!(view.top, 10);
        assert!(view.is_away());
        // Entries 0 and 1 go; entry 2, which the reader is in, is now at
        // row 0, and the reader stays on the same row of it.
        let retained = [RowBlock {
            entry: 2,
            start: 0,
            end: 8,
        }];
        assert_eq!(view.show(Arc::from(retained), 8, 5, None), 1..6);
        assert!(view.is_away());
    }

    #[test]
    fn viewport_follows_the_tail_once_its_entry_is_gone() {
        let mut view = Viewport::default();
        let (first, len) = blocks(&[4, 5, 8]);
        view.show(first, len, 5, None);
        view.scroll(-9);
        assert_eq!(view.top, 3);
        // The reader was in entry 0, which is gone.
        let retained = [RowBlock {
            entry: 2,
            start: 0,
            end: 8,
        }];
        assert_eq!(view.show(Arc::from(retained), 8, 5, None), 3..8);
        assert!(!view.is_away());
    }

    #[test]
    fn viewport_recovers_after_its_anchor_is_evicted() {
        let mut view = Viewport::default();
        let (first, len) = blocks(&[4, 5]);
        view.show(first, len, 3, None);
        view.first();
        let retained = [RowBlock {
            entry: 1,
            start: 0,
            end: 5,
        }];
        // The reader was at the very top, so the fallback still lands there.
        assert_eq!(view.show(Arc::from(retained), 5, 3, None), 0..3);
    }

    #[test]
    fn opening_details_reveals_the_body_and_leaves_the_tool_header_visible() {
        let mut view = Viewport::default();
        let (layout, len) = blocks(&[14, 8, 4]);
        view.show(layout, len, 6, None);
        view.first();
        assert_eq!(view.reveal(14..22, len), 14..20);
        assert_eq!(view.reveal(22..26, len), 20..26);
    }
}
