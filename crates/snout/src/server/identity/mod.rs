//! Caller identity supplied by the host application.

mod principal;
mod role;
mod user;

pub use principal::{AuthenticationRequired, Principal};
pub use role::{Permission, Role};
pub use user::AuthUser;
