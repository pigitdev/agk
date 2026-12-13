//! Dragging the divider between the conversation and the side pane.

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::layout::side_width_bounds;
use super::state::PlanPane;

/// A drag of the divider in progress. The side pane follows the pointer;
/// releasing the button keeps the width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DividerDrag {
    press_x: u16,
    initial: u16,
    width: u16,
    screen_width: u16,
}

/// What a mouse event did to the divider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DividerEvent {
    /// The event was not about the divider.
    Ignored,
    /// A drag started or moved; nothing else should see the event.
    Dragging,
    /// A drag ended with the side pane taking this share of the screen.
    Released(f64),
}

impl PlanPane {
    /// The side width to draw with on a screen `width` columns wide: the
    /// width being dragged, then the saved share, then the layout's default.
    pub(crate) fn preferred_width(&self, width: u16) -> Option<u16> {
        if let Some(drag) = self.drag
            && drag.screen_width == width
        {
            return Some(drag.width);
        }
        self.width_share.map(|share| width_for_share(share, width))
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Follow the pointer over the divider. `divider` is where the divider was
    /// drawn and `side` where the side pane was, both from the last frame;
    /// they are empty when the panes are not side by side.
    pub(crate) fn divider_mouse(
        &mut self,
        event: MouseEvent,
        divider: Rect,
        side: Rect,
    ) -> DividerEvent {
        let position = Position::new(event.column, event.row);
        self.divider_hover = divider.contains(position);
        let Some(drag) = self.drag else {
            if event.kind == MouseEventKind::Down(MouseButton::Left)
                && event.modifiers.is_empty()
                && self.divider_hover
            {
                self.drag = Some(DividerDrag {
                    press_x: event.column,
                    initial: side.width,
                    width: side.width,
                    screen_width: side.right(),
                });
                return DividerEvent::Dragging;
            }
            return DividerEvent::Ignored;
        };
        match event.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some((min, max)) = side_width_bounds(drag.screen_width) else {
                    return DividerEvent::Dragging;
                };
                // Moving left widens the side pane.
                let moved = i32::from(drag.press_x) - i32::from(event.column);
                let width = (i32::from(drag.initial) + moved).clamp(i32::from(min), i32::from(max));
                self.drag = Some(DividerDrag {
                    width: u16::try_from(width).unwrap_or(drag.width),
                    ..drag
                });
                DividerEvent::Dragging
            }
            // A move without the button, or another press, means the release
            // happened where the terminal didn't report it, such as outside
            // the window.
            MouseEventKind::Up(_) | MouseEventKind::Moved | MouseEventKind::Down(_) => {
                self.finish_drag()
            }
            _ => DividerEvent::Dragging,
        }
    }

    /// End a drag where it is. Returns the share to save.
    pub(crate) fn finish_drag(&mut self) -> DividerEvent {
        let Some(drag) = self.drag.take() else {
            return DividerEvent::Ignored;
        };
        if drag.width == drag.initial {
            return DividerEvent::Ignored;
        }
        let share = f64::from(drag.width) / f64::from(drag.screen_width);
        self.width_share = Some(share);
        DividerEvent::Released(share)
    }

    /// The screen changed size, so the drag no longer matches it. The pane
    /// keeps the width it had before the drag.
    pub(crate) fn cancel_drag(&mut self) {
        self.drag = None;
        self.divider_hover = false;
    }
}

/// The side width for a saved `share` of a screen `width` columns wide.
pub(crate) fn width_for_share(share: f64, width: u16) -> u16 {
    let columns = (share.clamp(0.0, 1.0) * f64::from(width)).round();
    // The clamp keeps the product within 0..=width, so it fits a u16.
    columns as u16
}
