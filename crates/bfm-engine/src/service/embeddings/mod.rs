pub mod client;
pub mod indexer;
#[cfg(test)]
mod tests;

pub use client::EmbeddingClient;
pub use indexer::{EmbeddingRuntime, EmbeddingsStatus};
