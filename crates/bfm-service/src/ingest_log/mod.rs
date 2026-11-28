//! The ingest log: entries and retention sweep.

mod store;
pub mod sweep;

pub use store::{
    BufferInput, ExtractionInput, LogEntry, ObservedInput, PersistInput, REJECT_REASONS,
    RefusedFields, TextRetention, append_log_entry, buffer_entry, dropped_append_path_for,
    extraction_entry, log_path_for, observed_entry, persist_entry, read_log, read_log_since,
    read_log_tail, record_dropped, retain_text, scrub_ingest_log, set_clock, stage_error_entry,
    stamp, swept_path_for,
};
