use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use memory_core::js_json::JsonValue;

use super::eff::{n, obj, s};
use super::probe_set::Probe;
use crate::sha1::sha1_hex;

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

#[derive(Clone, Debug, PartialEq)]
pub struct SweepScore {
    pub id: String,
    pub selected: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SweepSummary {
    pub combinations: Vec<SweepScore>,
    pub winner: Option<String>,
}

pub type SweepFn = Arc<dyn Fn(String) -> BoxFut<Result<SweepSummary, String>> + Send + Sync>;

pub struct ProbeJobStart {
    pub namespace: String,
    pub probes: Vec<Probe>,
    pub sweep: SweepFn,
}

#[derive(Clone, Debug, PartialEq)]
struct PerProbe {
    probe: String,
    winner: Option<String>,
    scores: Vec<SweepScore>,
}

#[derive(Clone, Debug, PartialEq)]
struct Job {
    id: String,
    namespace: String,
    state: &'static str,
    started_at: String,
    probes_total: usize,
    per_probe: Vec<PerProbe>,
    aggregate: Option<Vec<(String, usize)>>,
    error: Option<String>,
}

impl Job {
    fn to_json(&self) -> JsonValue {
        let per = self
            .per_probe
            .iter()
            .map(|p| {
                let mut f = vec![("probe", s(p.probe.clone()))];
                if let Some(w) = &p.winner {
                    f.push(("winner", s(w.clone())));
                }
                f.push((
                    "scores",
                    JsonValue::Array(
                        p.scores
                            .iter()
                            .map(|c| {
                                obj(vec![
                                    ("id", s(c.id.clone())),
                                    ("selected", n(c.selected as f64)),
                                ])
                            })
                            .collect(),
                    ),
                ));
                obj(f)
            })
            .collect();
        let mut f = vec![
            ("id", s(self.id.clone())),
            ("namespace", s(self.namespace.clone())),
            ("state", s(self.state)),
            ("startedAt", s(self.started_at.clone())),
            ("probesTotal", n(self.probes_total as f64)),
            ("probesDone", n(self.per_probe.len() as f64)),
            ("perProbe", JsonValue::Array(per)),
        ];
        if let Some(a) = &self.aggregate {
            f.push((
                "aggregate",
                JsonValue::Array(
                    a.iter()
                        .map(|(id, wins)| {
                            obj(vec![("id", s(id.clone())), ("wins", n(*wins as f64))])
                        })
                        .collect(),
                ),
            ));
        }
        if let Some(e) = &self.error {
            f.push(("error", s(e.clone())));
        }
        obj(f)
    }
}

const MAX_JOBS: usize = 32;

type Jobs = Arc<Mutex<Vec<(String, Arc<Mutex<Job>>)>>>;

pub struct ProbeJobs {
    concurrency: usize,
    now: Arc<dyn Fn() -> String + Send + Sync>,
    jobs: Jobs,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

async fn run(job: Arc<Mutex<Job>>, opts: ProbeJobStart, concurrency: usize) {
    let width = concurrency.max(1);
    let mut failure: Option<String> = None;
    'outer: for chunk in opts.probes.chunks(width) {
        let mut set = tokio::task::JoinSet::new();
        for (i, probe) in chunk.iter().enumerate() {
            let sweep = Arc::clone(&opts.sweep);
            let prompt = probe.prompt.clone();
            let id = probe.id.clone();
            set.spawn(async move { (i, id, sweep(prompt).await) });
        }
        let mut results = Vec::new();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(r) => results.push(r),
                Err(e) => {
                    failure = Some(e.to_string());
                    break 'outer;
                }
            }
        }
        results.sort_by_key(|r| r.0);
        for (_, id, res) in results {
            match res {
                Ok(report) => lock(&job).per_probe.push(PerProbe {
                    probe: id,
                    winner: report.winner,
                    scores: report.combinations,
                }),
                Err(e) => {
                    failure.get_or_insert(e);
                }
            }
        }
        if failure.is_some() {
            break;
        }
    }
    let mut m = lock(&job);
    if let Some(e) = failure {
        m.state = "failed";
        m.error = Some(e);
        return;
    }
    let mut tally: Vec<(String, usize)> = Vec::new();
    for p in &m.per_probe {
        if let Some(w) = &p.winner {
            match tally.iter_mut().find(|(id, _)| id == w) {
                Some(slot) => slot.1 += 1,
                None => tally.push((w.clone(), 1)),
            }
        }
    }
    tally.sort_by_key(|e| std::cmp::Reverse(e.1));
    m.aggregate = Some(tally);
    m.state = "done";
}

impl ProbeJobs {
    pub fn new(concurrency: usize, now: Arc<dyn Fn() -> String + Send + Sync>) -> Self {
        Self {
            concurrency,
            now,
            jobs: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn start(&self, opts: ProbeJobStart) -> (String, usize) {
        let digest = sha1_hex(format!("{} {}", opts.namespace, (self.now)()).as_bytes());
        let id = format!("prb_{}", &digest[..12]);
        let started_at = (self.now)();
        let job = Arc::new(Mutex::new(Job {
            id: id.clone(),
            namespace: opts.namespace.clone(),
            state: "running",
            started_at,
            probes_total: opts.probes.len(),
            per_probe: Vec::new(),
            aggregate: None,
            error: None,
        }));
        let total = opts.probes.len();
        {
            let mut jobs = lock(&self.jobs);
            match jobs.iter_mut().find(|(k, _)| *k == id) {
                Some(slot) => slot.1 = Arc::clone(&job),
                None => jobs.push((id.clone(), Arc::clone(&job))),
            }
            if jobs.len() > MAX_JOBS {
                jobs.remove(0);
            }
        }
        tokio::spawn(run(job, opts, self.concurrency));
        (id, total)
    }

    pub fn get(&self, id: &str) -> Option<JsonValue> {
        let jobs = lock(&self.jobs);
        let (_, job) = jobs.iter().find(|(k, _)| k == id)?;
        Some(lock(job).to_json())
    }
}
