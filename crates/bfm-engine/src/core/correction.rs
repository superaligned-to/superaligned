//! Correction candidate types.

use crate::core::types::MemoryFile;

#[derive(Clone, Debug, PartialEq)]
pub struct CorrectionCandidate {
    pub file: MemoryFile,
    pub score: f64,
}
