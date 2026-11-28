//! Source turns cited by nodes: per-graph turn storage and linking.

mod store;

pub use store::{
    FILE, MAX_TURN_CHARS, RemovedTurns, append, clean, embed, link_turns, path_for, read, remove,
    remove_collecting_texts, turn_id,
};
