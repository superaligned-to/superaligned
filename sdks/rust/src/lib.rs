#![doc = include_str!("../README.md")]

mod client;
#[cfg(test)]
mod contract;
mod error;
mod graph;
mod health;
mod ingest;
mod memories;
mod ops;
mod page;
mod recalls;
mod transport;
mod turns;

pub use client::{Client, ClientBuilder};
pub use error::{Error, ErrorKind};
pub use graph::{Graph, GraphEdge, GraphNode};
pub use health::{Alerts, Health, Problem};
pub use ingest::{Ingest, IngestResult, Item, ItemResult, ItemStatus, Kind};
pub use memories::{
    AttributeEdit, AttributesPatch, Frontmatter, Importance, Link, LinkKind, Memories, MemoryFile,
    MemoryListItem, MemoryQuery, MemorySearchItem, Search, SearchOrder, Source, StoredLink,
    StoredSource, Write, Written,
};
pub use page::{Page, Paging};
pub use recalls::{
    Feedback, FeedbackResult, IncludedMemory, Recall, RecallLogItem, RecallQuery, RecallResult,
    RecallSettings, RecalledMemory, Recalls, ScoredId, Surface, Trace, Verdict,
};
pub use turns::{Role, Turn, TurnResult, Turns};
