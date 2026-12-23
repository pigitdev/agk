//! Composable terminal components for Snout's panels.
//!
//! Each component turns plain data into ratatui spans or lines in the active
//! palette, so screens are assembled from them instead of formatting text.

pub(crate) mod chart;
pub(crate) mod field;
pub(crate) mod gauge;
pub(crate) mod keys;
pub(crate) mod lamp;
pub(crate) mod number;
pub(crate) mod pane;
pub(crate) mod section;
pub(crate) mod stacked;
pub(crate) mod table;
pub(crate) mod tabs;
