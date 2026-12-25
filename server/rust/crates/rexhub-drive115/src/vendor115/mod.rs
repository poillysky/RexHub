//! Vendored `driver115` v0.2.2 fork (`dydydd/driver115`, MIT).
//!
//! All HTTP requests in this module are rewritten through the parent `drive115`
//! endpoint map and sent through `crate::client::ClientInner`'s risk gate.

pub mod cipher;
pub mod client;
pub mod driver;
pub mod error;
pub mod open;
pub mod types;

pub use client::Client;
pub use error::{Error, Result};
