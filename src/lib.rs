//! Rust client for the BFM HTTP API.

mod client;
mod error;
mod health;
mod ops;
mod page;
mod transport;

pub use client::{Client, ClientBuilder};
pub use error::{Error, ErrorKind};
pub use health::{Alerts, Health, Problem};
pub use page::{Page, Paging};
