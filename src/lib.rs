//! Rust client for the BFM HTTP API.

mod client;
mod error;
mod health;
mod memories;
mod namespaces;
mod ops;
mod page;
mod transport;

pub use client::{Client, ClientBuilder};
pub use error::{Error, ErrorKind};
pub use health::{Alerts, Health, Problem};
pub use memories::{
    Frontmatter, Importance, Memories, MemoryFile, MemoryListItem, MemoryQuery, MemorySearchItem,
    Search, SearchOrder, Write, Written,
};
pub use namespaces::Namespaces;
pub use page::{Page, Paging};
