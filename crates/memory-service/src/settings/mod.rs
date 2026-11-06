//! The runtime-editable engine settings and their audit trail.
//!
//! Config remains immutable; this store layers over it and is re-read on
//! refresh. The settings file preserves insertion order, and writes validate,
//! lock, merge, check cross-key invariants, persist, then audit.

mod schema;
mod store;

pub use schema::{
    AUDIT_TAIL, EXTRACTION_INSTRUCTION_MAX, NEVER_STORE_MAX, NEVER_STORE_PATTERN_MAX,
    READ_ONLY_KEYS, SECRET_KEYS, SettingsError, StoreEntries, WRITABLE_SECRET_KEYS, editable_keys,
    parse_patch,
};
pub use store::{
    AuditEntry, SETTINGS_RESOURCE, SYSTEMD_TIMER_NOTE, SettingsStore, SettingsView, Source,
    WriteOutcome, append_audit, append_audit_strict, audit_path, describe_settings, effective_get,
    janitor_narrative, narrative, now_epoch_ms, open_settings, read_audit_tail, read_store,
    read_store_async, resolve, seed_store, settings_path, store_defaults, sweep_audit,
    update_store_with, write_store,
};
