//! Correcting stored memories: detection, application and the undo ledger.

pub mod apply;
mod detect;
pub mod ledger;

pub use detect::{
    ApplyRequest, CorrectionDeps, CorrectionMatch, ExtractedCorrection, NowFn, SearchRef,
    apply_correction, correction_snapshot, match_correction_candidates, patch_of,
    provenance_matches, refuse_correction,
};
