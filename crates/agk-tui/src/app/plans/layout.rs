use ratatui::layout::Rect;

/// Minimum width of the plan side pane when split.
pub(crate) const MIN_SIDE_WIDTH: u16 = 36;
/// Minimum width of the main conversation pane when split.
pub(crate) const MIN_MAIN_WIDTH: u16 = 64;
/// Narrower than both panes and the divider together, there is no split:
/// the focused side fills the screen, so neither pane drops below its width.
pub(crate) const MIN_SPLIT_WIDTH: u16 = MIN_SIDE_WIDTH + 1 + MIN_MAIN_WIDTH;

/// How the terminal frame is divided between the main conversation and the plan
/// side pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneLayout {
    MainOnly(Rect),
    SideOnly(Rect),
    Split {
        main: Rect,
        divider: Rect,
        side: Rect,
    },
}

impl PaneLayout {
    /// Compute the layout for `screen` given whether the plan pane is open,
    /// focused, and zoomed.
    pub(crate) fn compute(screen: Rect, open: bool, focused: bool, zoomed: bool) -> Self {
        if !open {
            return Self::MainOnly(screen);
        }
        if zoomed {
            return Self::SideOnly(screen);
        }
        if screen.width < MIN_SPLIT_WIDTH {
            return if focused {
                Self::SideOnly(screen)
            } else {
                Self::MainOnly(screen)
            };
        }
        let divider_width = 1u16;
        let available = screen.width.saturating_sub(divider_width);
        let max_side = available.saturating_sub(MIN_MAIN_WIDTH);
        let side_width = (screen.width / 3).max(MIN_SIDE_WIDTH).min(max_side);
        let main_width = available.saturating_sub(side_width);

        let main = Rect::new(screen.x, screen.y, main_width, screen.height);
        let divider = Rect::new(
            screen.x + main_width,
            screen.y,
            divider_width,
            screen.height,
        );
        let side = Rect::new(
            screen.x + main_width + divider_width,
            screen.y,
            side_width,
            screen.height,
        );
        Self::Split {
            main,
            divider,
            side,
        }
    }
}
