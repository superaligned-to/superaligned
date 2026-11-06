use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::protocol::Id;

static SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn fresh_id() -> Id {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let state = RandomState::new();
    let hi = state.hash_one((seq, 0u8));
    let lo = state.hash_one((seq, 1u8));
    Id::new(format!("{hi:016x}{lo:016x}")).expect("32 hex digits form a valid ID")
}
