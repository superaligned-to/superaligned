//! `bfm-memory`: memory-style recall, layered on the engine's ranking call.
//!
//! The engine ranks; this crate decides what a memory recall makes of the
//! ranking.
//!
//! - Pure over an injected corpus: `recall`, with `recall_sections`,
//!   `recall_budget`, `recall_bind` and `entity_recall`.
//! - Over a running engine: `service`.

#![forbid(unsafe_code)]

pub mod entity_recall;
pub mod recall;
pub mod recall_bind;
pub mod recall_budget;
pub mod recall_sections;
pub mod service;

#[cfg(test)]
pub(crate) static FIXTURE: std::sync::LazyLock<bfm_core::vocab::Vocabulary> =
    std::sync::LazyLock::new(|| {
        bfm_service::profile::compile(bfm_service::profile::default_profile())
            .unwrap_or_else(|err| panic!("{err}"))
    });
