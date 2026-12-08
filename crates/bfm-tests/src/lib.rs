#![forbid(unsafe_code)]
#![recursion_limit = "256"]
pub mod http_bridge;
pub mod recall_bench;
pub mod stored_graph;

pub use bfm_engine::store::testing::{TempDir, temp_dir};

#[must_use]
pub fn vocab() -> bfm_engine::core::vocab::Vocabulary {
    bfm_engine::service::ontology::default_ontology()
        .vocab
        .clone()
}
