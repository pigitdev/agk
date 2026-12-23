//! A repository's recipes at work (RFC-130): who may run them, which of
//! their commands a call of `test` runs, and running those.

mod counts;
mod edit;
mod gate;
mod load;
mod run;
mod trust;

pub(crate) use counts::counts;
pub(crate) use edit::{is_recipes_path, recipes_after};
pub(crate) use gate::{Gate, confined, gate, is_trusted, recipes_hash};
pub(crate) use load::{choose, load};
pub(crate) use run::{Place, run};
pub use trust::RecipeTrust;
