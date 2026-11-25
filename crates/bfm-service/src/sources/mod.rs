//! Source turns that memories cite: the per-namespace turn file and its backfill.

pub mod backfill;
mod store;

pub use store::{
    FILE, MAX_TURN_CHARS, append, clean, embed, link_turns, path_for, read, remove, turn_id,
    vector_namespace,
};
