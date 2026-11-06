use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;
use tokio::task::JoinSet;

use super::abort::Abort;
use super::select_items::SelectionResult;

struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug)]
pub(crate) struct AccountingWorkers {
    active: Arc<AtomicUsize>,
    limit: usize,
    tasks: Mutex<JoinSet<()>>,
}

impl AccountingWorkers {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            limit,
            tasks: Mutex::new(JoinSet::new()),
        }
    }

    fn tasks(&self) -> MutexGuard<'_, JoinSet<()>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) async fn run(
        &self,
        work: impl Future<Output = SelectionResult> + Send + 'static,
        signal: &Abort,
    ) -> Option<SelectionResult> {
        if signal.aborted() {
            return Some(SelectionResult::Blocked("count_aborted"));
        }

        let admitted = self
            .active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.limit).then_some(n + 1)
            });
        if admitted.is_err() {
            return Some(SelectionResult::Blocked("accounting_capacity"));
        }

        let slot = Slot(Arc::clone(&self.active));
        let (tx, rx) = oneshot::channel();
        {
            let mut tasks = self.tasks();
            while tasks.try_join_next().is_some() {}
            tasks.spawn(async move {
                let _slot = slot;
                let _ = tx.send(work.await);
            });
        }

        tokio::select! {
            biased;
            () = signal.wait() => Some(SelectionResult::Blocked("count_aborted")),
            res = rx => res.ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn reason(res: Option<SelectionResult>) -> &'static str {
        match res {
            Some(SelectionResult::Blocked(reason)) => reason,
            _ => panic!("expected a blocked selection"),
        }
    }

    #[tokio::test]
    async fn aborted_waiter_retains_slot_until_underlying_settlement_then_capacity_recovers() {
        let pool = AccountingWorkers::new(1);
        let signal = Abort::default();
        let (job_tx, job) = oneshot::channel::<SelectionResult>();
        let first = pool.run(async move { job.await.unwrap() }, &signal);
        tokio::pin!(first);
        tokio::select! {
            biased;
            _ = &mut first => panic!("job settled before release"),
            () = tokio::task::yield_now() => {}
        }
        signal.abort();
        assert_eq!(reason(first.await), "count_aborted");

        let idle = Abort::default();
        let ran = || async { SelectionResult::Blocked("ran") };
        assert_eq!(reason(pool.run(ran(), &idle).await), "accounting_capacity");

        job_tx.send(SelectionResult::Blocked("settled")).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(reason(pool.run(ran(), &idle).await), "ran");
    }
}
