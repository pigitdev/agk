//! Plan side pane: layout width rules, `.agenkitty/plans/` store, state, and rendering (RFC-122).

mod adding;
mod agent_view;
mod blink;
mod click;
mod compose;
mod divider;
mod drafting;
mod eval_view;
mod layout;
mod log_tail;
#[cfg(test)]
mod mouse_tests;
mod progress;
mod recipes;
#[cfg(test)]
mod run_tests;
mod run_view;
mod runs;
mod ships;
mod state;
mod store;
#[cfg(test)]
pub(super) mod tests;
mod timeline;
mod trust;
mod view;

pub(crate) use adding::AddLine;
pub(crate) use blink::until_blink;
pub(crate) use click::PaneClick;
pub(crate) use divider::DividerEvent;
pub(crate) use drafting::DraftNews;
pub(crate) use layout::PaneLayout;
pub(crate) use recipes::{RecipesFile, shown_line as recipes_shown_line};
pub(crate) use runs::RunNews;
pub(crate) use ships::{ShipAct, ShipNews, glyph_style as ship_glyph_style};
pub(crate) use state::{PlanKeyAction, PlanPane};
pub(crate) use store::PlanCounts;
pub(crate) use trust::Trust;
pub(crate) use view::{
    group_style, plan_glyph_style, render as render_side_pane, render_divider, running_square_style,
};
