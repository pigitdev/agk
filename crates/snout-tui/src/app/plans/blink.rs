//! The blink of a square that means something runs now: a plan at work, or a
//! task its agent is working on. Lit, then faint, each for half a second;
//! still when motion is reduced.

use std::time::Duration;

use ratatui::style::Style;

use crate::surface;

/// How long a running square stays lit, and then faint.
const HALF: u64 = 500;

/// `lit` while the square is lit, and a faint line colour between.
pub(crate) fn blinking(lit: Style) -> Style {
    if surface::motion_reduced() || lit_at(super::run_view::now_ms()) {
        lit
    } else {
        surface::line()
    }
}

/// How long until running squares next change.
pub(crate) fn until_blink() -> Duration {
    Duration::from_millis(HALF - super::run_view::now_ms() % HALF)
}

fn lit_at(now_ms: u64) -> bool {
    (now_ms / HALF).is_multiple_of(2)
}

#[cfg(test)]
mod tests {
    use super::{HALF, lit_at};

    #[test]
    fn a_running_square_is_lit_for_half_a_second_then_faint_for_half() {
        assert!(lit_at(0));
        assert!(lit_at(HALF - 1));
        assert!(!lit_at(HALF));
        assert!(!lit_at(2 * HALF - 1));
        assert!(lit_at(2 * HALF));
    }
}
