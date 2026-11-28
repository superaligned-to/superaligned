//! The ingest log: entries and retention sweep.

mod store;
pub mod sweep;

pub use store::{
    LogEntry, ObservedInput, TextRetention, append_log_entry, dropped_append_path_for,
    log_path_for, observed_entry, read_log, record_dropped, retain_text, scrub_ingest_log,
    set_clock, stamp, swept_path_for,
};
