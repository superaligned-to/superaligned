//! Source turns that memories cite: the per-namespace turn file and its backfill.

pub mod backfill;
mod store;

pub use store::{
    FILE, MAX_TURN_CHARS, RemovedTurns, append, clean, embed, link_turns, path_for, read, remove,
    remove_collecting_texts, turn_id,
};
