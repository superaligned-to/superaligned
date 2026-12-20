use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::core::json::num;
use crate::store::schema::DEFAULT_GRAPH;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupState {
    Starting,
    Ready,
    Failed,
}

impl StartupState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultState {
    Starting,
    Ready,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OntologyStatus {
    Pending,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitOntologyError {
    Warming,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartupPhase {
    pub name: String,
    pub ms: f64,
}

struct StartupInner {
    state: StartupState,
    default_state: DefaultState,
    phases: Vec<StartupPhase>,
    warming: BTreeSet<String>,
    error: Option<String>,
}

pub struct Startup {
    inner: Mutex<StartupInner>,
    ontology_tx: watch::Sender<OntologyStatus>,
    ontology_rx: watch::Receiver<OntologyStatus>,
}

impl Default for Startup {
    fn default() -> Self {
        Self::new()
    }
}

fn round_ms(ms: f64) -> f64 {
    if !ms.is_finite() || ms < 0.0 {
        return 0.0;
    }
    (ms * 10.0).round() / 10.0
}

impl Startup {
    #[must_use]
    pub fn new() -> Self {
        Self::with_default_graph(DEFAULT_GRAPH)
    }

    #[must_use]
    pub fn with_default_graph(default_graph: impl Into<String>) -> Self {
        let mut warming = BTreeSet::new();
        warming.insert(default_graph.into());
        let (ontology_tx, ontology_rx) = watch::channel(OntologyStatus::Pending);
        Self {
            inner: Mutex::new(StartupInner {
                state: StartupState::Starting,
                default_state: DefaultState::Starting,
                phases: Vec::new(),
                warming,
                error: None,
            }),
            ontology_tx,
            ontology_rx,
        }
    }

    pub fn set_warming_default(&self, name: impl Into<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.state == StartupState::Starting {
            guard.warming.clear();
            guard.warming.insert(name.into());
        }
    }

    pub fn record_phase(&self, name: impl Into<String>, ms: f64) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.phases.push(StartupPhase {
            name: name.into(),
            ms: round_ms(ms),
        });
    }

    pub fn mark_ontology_ready(&self) {
        let _ = self.ontology_tx.send(OntologyStatus::Ready);
    }

    pub fn mark_default_ready(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.default_state == DefaultState::Starting {
            guard.default_state = DefaultState::Ready;
        }
    }

    pub fn mark_ready(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.warming.clear();
        if guard.state == StartupState::Starting {
            guard.state = StartupState::Ready;
        }
        if guard.default_state == DefaultState::Starting {
            guard.default_state = DefaultState::Ready;
        }
    }

    pub fn mark_failed(&self, err: impl Into<String>) {
        let msg = err.into();
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.state = StartupState::Failed;
            guard.default_state = DefaultState::Failed;
            guard.warming.clear();
            guard.error = Some(msg.clone());
        }
        if matches!(*self.ontology_rx.borrow(), OntologyStatus::Pending) {
            let _ = self.ontology_tx.send(OntologyStatus::Failed(msg));
        }
    }

    #[must_use]
    pub fn default_state(&self) -> DefaultState {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .default_state
    }

    #[must_use]
    pub fn error(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .error
            .clone()
    }

    pub async fn wait_ontology_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<(), WaitOntologyError> {
        match &*self.ontology_rx.borrow() {
            OntologyStatus::Ready => return Ok(()),
            OntologyStatus::Failed(msg) => return Err(WaitOntologyError::Failed(msg.clone())),
            OntologyStatus::Pending => {}
        }
        let mut rx = self.ontology_rx.clone();
        match tokio::time::timeout_at(
            deadline,
            rx.wait_for(|status| !matches!(status, OntologyStatus::Pending)),
        )
        .await
        {
            Ok(Ok(status)) => match &*status {
                OntologyStatus::Ready => Ok(()),
                OntologyStatus::Failed(msg) => Err(WaitOntologyError::Failed(msg.clone())),
                OntologyStatus::Pending => Err(WaitOntologyError::Warming),
            },
            Ok(Err(_)) => Err(WaitOntologyError::Failed(
                self.error()
                    .unwrap_or_else(|| "startup cancelled".to_owned()),
            )),
            Err(_) => Err(WaitOntologyError::Warming),
        }
    }

    #[must_use]
    pub fn to_json(&self, extra_warming: &[String]) -> Value {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut warming = guard.warming.clone();
        for name in extra_warming {
            warming.insert(name.clone());
        }
        let phases: Vec<Value> = guard
            .phases
            .iter()
            .map(|p| {
                let mut m = Map::new();
                m.insert("name".to_owned(), Value::String(p.name.clone()));
                m.insert("ms".to_owned(), num(p.ms));
                Value::Object(m)
            })
            .collect();
        let warming_vals: Vec<Value> = warming.into_iter().map(Value::String).collect();
        let mut out = Map::new();
        out.insert(
            "state".to_owned(),
            Value::String(guard.state.as_str().to_owned()),
        );
        out.insert("phases".to_owned(), Value::Array(phases));
        out.insert("warming".to_owned(), Value::Array(warming_vals));
        if let Some(err) = &guard.error {
            out.insert("error".to_owned(), Value::String(err.clone()));
        }
        Value::Object(out)
    }
}
