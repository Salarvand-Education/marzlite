//! Two pieces, both free of database and HTTP concerns:
//! * [`XrayApi`]: add and remove users on a running Xray and read traffic counters.
//! * [`Core`]: run the Xray process.
//!
//! See `README.md` for guarantees and limits.
mod api;
mod core;
mod proto;

pub use crate::api::{Account, Error, XrayApi};
pub use crate::core::{Core, CoreError};
