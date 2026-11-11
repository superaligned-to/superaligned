use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};

tokio::task_local! {
    /// Lock ids the current task already holds; the AsyncLocalStorage analog.
    static HELD_LOCKS: RefCell<HashSet<String>>;
}

/// Per-id async gates shared by the memory chains and the state store. Ids are
/// opaque strings; entries are dropped once they settle and nothing waits.
struct LockTable {
    gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl LockTable {
    fn new() -> Self {
        Self {
            gates: Mutex::new(HashMap::new()),
        }
    }

    fn lock_gates(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
        match self.gates.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn held(id: &str) -> bool {
        HELD_LOCKS
            .try_with(|held| held.borrow().contains(id))
            .unwrap_or(false)
    }

    async fn with_lock<T, F, Fut>(&self, id: &str, work: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        if Self::held(id) {
            return work().await;
        }
        let gate = {
            let mut gates = self.lock_gates();
            Arc::clone(gates.entry(id.to_owned()).or_default())
        };
        let guard = gate.lock().await;
        let next = HELD_LOCKS
            .try_with(|held| {
                let mut next = held.borrow().clone();
                next.insert(id.to_owned());
                next
            })
            .unwrap_or_else(|_| {
                let mut set = HashSet::new();
                set.insert(id.to_owned());
                set
            });
        let result = HELD_LOCKS.scope(RefCell::new(next), work()).await;
        drop(guard);
        {
            let mut gates = self.lock_gates();
            // Gate references: this table and our local handle. Anything more
            // is a waiter, and removing the entry under a waiter would let a
            // third caller run concurrently with it.
            if gates
                .get(id)
                .is_some_and(|gate| Arc::strong_count(gate) <= 2)
            {
                gates.remove(id);
            }
        }
        result
    }
}

static LOCKS: std::sync::LazyLock<LockTable> = std::sync::LazyLock::new(LockTable::new);

/// The per-key, task-reentrant in-process lock the SQLite store serializes on.
pub(crate) async fn with_key_lock<T, F, Fut>(id: &str, work: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    LOCKS.with_lock(id, work).await
}
