//! Plan side pane: layout width rules, `.agenkitty/plans/` store, state, and rendering (RFC-122).

mod compose;
mod layout;
mod state;
mod store;
#[cfg(test)]
mod tests;
mod view;

pub(crate) use layout::PaneLayout;
pub(crate) use state::{PlanKeyAction, PlanPane};
pub(crate) use store::PlanCounts;
pub(crate) use view::{plan_glyph_style, render as render_side_pane, render_divider};
