use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::task::JoinHandle;

use super::abort::Abort;
use super::host_contract::ProviderBinding;
use crate::client::{
    ClientState, ConfigurationError, ContextClient, ContextFailure, FailureOrigin, ListenerKey,
    ResolveOutcome,
};
use crate::protocol::{ChangeParams, Counter, Id};

#[derive(Debug)]
pub(crate) struct SessionEntry {
    pub(crate) alive: bool,
    pub(crate) busy: bool,
    pub(crate) sequence: Counter,
    pub(crate) lifetime: Abort,
}

#[derive(Default)]
pub(crate) struct HostState {
    pub(crate) closed: bool,
    pub(crate) providers: Vec<Provider>,
    pub(crate) session_ids: HashSet<Id>,
    pub(crate) sessions: HashMap<Id, SessionEntry>,
    pub(crate) next_controller: u64,
}

impl HostState {
    pub(crate) fn alive(&self, session_id: &Id) -> bool {
        self.sessions.get(session_id).is_some_and(|s| s.alive)
    }

    pub(crate) fn cleanup(&mut self, session_id: &Id) {
        self.sessions.remove(session_id);
        for p in &mut self.providers {
            p.generations.remove(session_id);
        }
    }
}

pub(crate) type SharedState = Arc<Mutex<HostState>>;

pub(crate) fn lock(state: &Mutex<HostState>) -> MutexGuard<'_, HostState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Subscription {
    client: Arc<ContextClient>,
    listener: ListenerKey,
    watcher: JoinHandle<()>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.client.off_changed(self.listener);
        self.watcher.abort();
    }
}

pub(crate) struct Provider {
    pub(crate) binding: ProviderBinding,
    pub(crate) client_gen: u64,
    pub(crate) epoch: u64,
    pub(crate) revoked: bool,
    pub(crate) auth_required: bool,
    pub(crate) generations: HashMap<Id, Counter>,
    pub(crate) controllers: HashMap<u64, Abort>,
    pub(crate) subscription: Option<Subscription>,
}

impl Provider {
    pub(crate) fn new(binding: ProviderBinding) -> Self {
        Self {
            binding,
            client_gen: 0,
            epoch: 0,
            revoked: false,
            auth_required: false,
            generations: HashMap::new(),
            controllers: HashMap::new(),
            subscription: None,
        }
    }

    pub(crate) fn client(&self) -> &Arc<ContextClient> {
        &self.binding.client
    }

    pub(crate) fn ready(&self) -> bool {
        self.client().state() == ClientState::Ready
    }

    pub(crate) fn down(&self) -> bool {
        self.revoked || self.auth_required || !self.ready()
    }

    pub(crate) fn note_auth_failure(&mut self, outcome: &ResolveOutcome) {
        let failure = match outcome {
            ResolveOutcome::Failed { failure, .. } | ResolveOutcome::NotIssued { failure } => {
                failure
            }
            ResolveOutcome::Resolved { .. } => return,
        };
        if matches!(failure, ContextFailure::AuthRequired(_)) {
            self.auth_required = true;
            self.epoch = self.epoch.wrapping_add(1);
        }
    }

    pub(crate) fn fence(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        for c in self.controllers.values() {
            c.abort();
        }
    }
}

pub(crate) fn is_abandoned(outcome: &ResolveOutcome) -> bool {
    matches!(
        outcome,
        ResolveOutcome::Failed {
            origin: FailureOrigin::Local,
            failure: ContextFailure::Timeout
                | ContextFailure::Cancelled
                | ContextFailure::Stale
                | ContextFailure::Transport(_),
            ..
        }
    )
}

pub(crate) fn subscribe(
    state: &SharedState,
    idx: usize,
    p: &mut Provider,
) -> Result<(), ConfigurationError> {
    let generation = p.client_gen;
    let weak = Arc::downgrade(state);
    let listener = p.client().on_changed(move |change| {
        let Some(state) = weak.upgrade() else {
            return ControlFlow::Continue(());
        };
        on_change(&mut lock(&state), idx, generation, change)
    })?;

    let client = Arc::clone(p.client());
    let weak = Arc::downgrade(state);
    let watcher = tokio::spawn(async move {
        client.closed().await;
        let Some(state) = weak.upgrade() else {
            return;
        };
        let mut st = lock(&state);
        if let Some(p) = st.providers.get_mut(idx)
            && p.client_gen == generation
        {
            p.fence();
        }
    });

    p.subscription = Some(Subscription {
        client: Arc::clone(p.client()),
        listener,
        watcher,
    });
    Ok(())
}

fn on_change(
    st: &mut HostState,
    idx: usize,
    generation: u64,
    change: &ChangeParams,
) -> ControlFlow<()> {
    if st.session_ids.contains(&change.session_id) && !st.alive(&change.session_id) {
        return ControlFlow::Continue(());
    }

    let Some(p) = st.providers.get_mut(idx) else {
        return ControlFlow::Continue(());
    };
    if p.client_gen != generation {
        return ControlFlow::Continue(());
    }

    let Some(generation) = p.generations.get_mut(&change.session_id) else {
        return ControlFlow::Break(());
    };
    match generation.increment().and_then(|g| Counter::new(g.get())) {
        Ok(next) => {
            *generation = next;
            ControlFlow::Continue(())
        }
        Err(_) => {
            p.fence();
            ControlFlow::Break(())
        }
    }
}
