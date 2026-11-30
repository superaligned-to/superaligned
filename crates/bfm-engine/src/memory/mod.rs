//! `bfm-memory`: memory-style recall, layered on the engine's ranking call.
//!
//! The engine ranks; this crate decides what a memory recall makes of the
//! ranking.
//!
//! - Pure over an injected corpus: `recall`, with `recall_sections`,
//!   `recall_budget` and `entity_recall`.
//! - Over a running engine: `service`.

pub(crate) mod ctxpack;
pub mod entity_recall;
pub mod recall;
pub mod recall_budget;
pub mod recall_sections;
pub mod service;

#[cfg(test)]
pub(crate) static FIXTURE: std::sync::LazyLock<crate::core::vocab::Vocabulary> =
    std::sync::LazyLock::new(|| crate::service::ontology::default_ontology().vocab.clone());
