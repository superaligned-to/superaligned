//! The ingest log: entries, the retention sweep and the stats read from it.

pub mod stats;
mod store;
pub mod sweep;

pub use store::{
    BUFFER_VERDICTS, BufferInput, ExtractionInput, LOG_STAGES, LOG_VERDICTS, LogEntry, LogMatch,
    ObservedInput, PersistInput, REJECT_REASONS, RefusedFields, TextRetention, append_log_entry,
    buffer_entry, dropped_append_path_for, extraction_entry, log_matches, log_path_for,
    observed_entry, persist_entry, read_dropped_appends, read_log, read_log_since, read_log_tail,
    record_dropped, retain_text, scrub_ingest_log, select_log_entries, set_clock,
    stage_error_entry, stamp, swept_path_for,
};
