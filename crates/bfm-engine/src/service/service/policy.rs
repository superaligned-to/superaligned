use std::sync::Arc;

use crate::core::vocab::Vocabulary;

pub(crate) const SEMANTIC_DEDUP_THRESHOLD: f64 = 0.92;

#[derive(Clone, Debug)]
pub struct WritePolicy {
    pub semantic_dedup_threshold: f64,
    pub vocab: Arc<Vocabulary>,
}
