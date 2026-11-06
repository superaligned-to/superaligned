use std::future::Future;
use std::sync::Arc;

use tokio::sync::watch;

#[derive(Debug, Clone)]
pub(crate) struct Abort(Arc<watch::Sender<bool>>);

impl Default for Abort {
    fn default() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }
}

impl Abort {
    pub(crate) fn abort(&self) {
        self.0.send_replace(true);
    }

    pub(crate) fn aborted(&self) -> bool {
        *self.0.borrow()
    }

    pub(crate) fn wait(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut rx = self.0.subscribe();
        async move {
            let _ = rx.wait_for(|v| *v).await;
        }
    }
}
