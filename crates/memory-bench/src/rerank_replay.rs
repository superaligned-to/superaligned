use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::time::Instant;

use memory_core::frontmatter::parse_memory;
use memory_core::js_json::JsonValue;
use memory_core::recall::{Ranked, diversify};
use memory_core::recall_sections::estimate_tokens;
use memory_core::temporal::parse_instant;
use memory_core::types::MemoryFile;
use memory_service::decide::DecisionModel;
use memory_service::decide::rerank;

use crate::recall_bench::pct;

#[derive(Clone, Debug, PartialEq)]
pub struct Rec {
    pub at: String,
    pub at_ms: f64,
    pub session: Option<String>,
    pub prompt: String,
    pub ranked: Vec<(String, f64)>,
    pub selected: Vec<String>,
    pub packed: f64,
    pub budget: f64,
    pub limit: f64,
    pub lambda: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    Notification,
    Empty,
    Short,
    Subagent,
    Real,
}

impl Class {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Notification => "notification",
            Self::Empty => "empty",
            Self::Short => "short",
            Self::Subagent => "subagent",
            Self::Real => "real",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Notification,
            Self::Empty,
            Self::Short,
            Self::Subagent,
            Self::Real,
        ]
        .into_iter()
        .find(|c| c.as_str() == s)
    }
}

pub const SHORT_CHARS: usize = 20;
pub const BRIEF_CHARS: usize = 500;

fn strs(v: Option<&JsonValue>) -> Vec<String> {
    v.and_then(JsonValue::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub fn read_recalls(path: &Path) -> Result<Vec<Rec>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let e = crate::json_value(line)?;
        let Some(prompt) = e.get("prompt").and_then(JsonValue::as_str) else {
            continue;
        };
        let at = e
            .get("at")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        let param = |k: &str| {
            e.get("params")
                .and_then(|p| p.get(k))
                .and_then(JsonValue::as_f64)
        };
        let ranked = e
            .get("scores")
            .and_then(JsonValue::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_f64().map(|s| (k.clone(), s)))
                    .collect()
            })
            .unwrap_or_default();
        out.push(Rec {
            at_ms: parse_instant(&at).unwrap_or(0.0),
            at,
            session: e
                .get("sessionKey")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            prompt: prompt.to_owned(),
            ranked,
            selected: strs(e.get("selectedIds")),
            packed: e
                .get("packedTokens")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            budget: param("budgetTokens").unwrap_or(2000.0),
            limit: param("limit").unwrap_or(20.0),
            lambda: param("mmrLambda").unwrap_or(0.7),
        });
    }
    out.sort_by(|a, b| a.at_ms.total_cmp(&b.at_ms));
    Ok(out)
}

pub type Turns = HashMap<String, Vec<(f64, String)>>;

pub fn read_user_turns(path: &Path) -> Result<Turns, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out: Turns = HashMap::new();
    for line in std::io::BufReader::new(f).lines() {
        let line = line.map_err(|e| e.to_string())?;
        if !line.contains("\"role\":\"user\"") {
            continue;
        }
        let Ok(e) = crate::json_value(&line) else {
            continue;
        };
        let get = |k: &str| e.get(k).and_then(JsonValue::as_str);
        if get("stage") != Some("observed") || get("role") != Some("user") {
            continue;
        }
        let (Some(key), Some(text), Some(at)) = (get("sessionKey"), get("text"), get("at")) else {
            continue;
        };
        out.entry(key.to_owned())
            .or_default()
            .push((parse_instant(at).unwrap_or(0.0), text.to_owned()));
    }
    for v in out.values_mut() {
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    Ok(out)
}

#[must_use]
pub fn recent_for(turns: &Turns, r: &Rec, n: usize) -> Vec<String> {
    let Some(v) = r.session.as_ref().and_then(|k| turns.get(k)) else {
        return Vec::new();
    };
    let p = r.prompt.trim();
    let prior: Vec<&String> = v
        .iter()
        .filter(|(at, t)| *at <= r.at_ms && t.trim() != p)
        .map(|(_, t)| t)
        .collect();
    prior[prior.len().saturating_sub(n)..]
        .iter()
        .map(|t| (*t).clone())
        .collect()
}

#[must_use]
pub fn classify(recs: &[Rec]) -> Vec<Class> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    recs.iter()
        .map(|r| {
            let p = r.prompt.trim();
            let first = r.session.as_deref().is_none_or(|k| seen.insert(k));
            if p.is_empty() {
                Class::Empty
            } else if p.starts_with("<task-notification") {
                Class::Notification
            } else if p.chars().count() <= SHORT_CHARS {
                Class::Short
            } else if first && p.chars().count() >= BRIEF_CHARS {
                Class::Subagent
            } else {
                Class::Real
            }
        })
        .collect()
}

pub struct Corpus {
    index: HashMap<String, PathBuf>,
    cache: HashMap<String, Option<MemoryFile>>,
}

impl Corpus {
    pub fn open(memories: &Path) -> Result<Self, String> {
        let mut index = HashMap::new();
        let mut stack = vec![memories.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
                let p = e.map_err(|e| e.to_string())?.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Some(id) = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".md"))
                {
                    index.insert(id.to_owned(), p);
                }
            }
        }
        Ok(Self {
            index,
            cache: HashMap::new(),
        })
    }

    pub fn get(&mut self, id: &str) -> Option<&MemoryFile> {
        if !self.cache.contains_key(id) {
            let f = self.index.get(id).and_then(|p| {
                let raw = std::fs::read_to_string(p).ok()?;
                let m = parse_memory(&raw).ok()?;
                Some(MemoryFile {
                    locator: p.to_string_lossy().into_owned(),
                    frontmatter: m.frontmatter,
                    content: m.content,
                })
            });
            self.cache.insert(id.to_owned(), f);
        }
        self.cache.get(id).and_then(Option::as_ref)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Packed {
    pub ids: Vec<String>,
    pub tokens: i64,
}

pub fn simulate(c: &mut Corpus, r: &Rec, keep: Option<&BTreeSet<String>>) -> Packed {
    let pool: Vec<Ranked> = r
        .ranked
        .iter()
        .filter(|(id, _)| keep.is_none_or(|k| k.contains(id)))
        .filter_map(|(id, s)| {
            c.get(id).map(|f| Ranked {
                file: f.clone(),
                score: *s,
            })
        })
        .collect();
    let mut out = Packed::default();
    for x in diversify(&pool, r.lambda, r.limit as i64) {
        let t = estimate_tokens(&format!("- {}", x.file.content));
        if out.tokens + t > r.budget as i64 {
            continue;
        }
        out.tokens += t;
        out.ids
            .push(x.file.frontmatter.id().unwrap_or_default().to_owned());
    }
    out
}

#[must_use]
pub fn jaccard(a: &[String], b: &[String]) -> f64 {
    let (x, y): (BTreeSet<&String>, BTreeSet<&String>) = (a.iter().collect(), b.iter().collect());
    let u = x.union(&y).count();
    if u == 0 {
        return 1.0;
    }
    x.intersection(&y).count() as f64 / u as f64
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Drift {
    pub missing: usize,
    pub edited: usize,
    pub checked: usize,
}

pub fn drift(c: &mut Corpus, r: &Rec, k: usize) -> Drift {
    let mut d = Drift::default();
    for (id, _) in r.ranked.iter().take(k) {
        d.checked += 1;
        match c.get(id) {
            None => d.missing += 1,
            Some(f) => {
                let upd = f
                    .frontmatter
                    .get("updated")
                    .and_then(JsonValue::as_str)
                    .and_then(parse_instant)
                    .unwrap_or(0.0);
                if upd > r.at_ms {
                    d.edited += 1;
                }
            }
        }
    }
    d
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdicts {
    pub outcome: &'static str,
    pub latency_ms: f64,
    pub ids: Vec<String>,
    pub probs: Vec<Option<f64>>,
    pub error: Option<String>,
}

pub async fn decide_arm(
    model: &dyn DecisionModel,
    c: &mut Corpus,
    r: &Rec,
    recent: &[String],
    salt: &str,
    k: usize,
    deadline_ms: u64,
) -> Verdicts {
    let files: Vec<MemoryFile> = r
        .ranked
        .iter()
        .take(k)
        .filter_map(|(id, _)| c.get(id).cloned())
        .collect();
    let ids: Vec<String> = files
        .iter()
        .map(|f| f.frontmatter.id().unwrap_or_default().to_owned())
        .collect();
    let refs: Vec<&MemoryFile> = files.iter().collect();
    let req = rerank::request(&r.prompt, recent, &refs, salt, deadline_ms);
    let (res, latency_ms) = rerank::judge(model, &req, deadline_ms).await;
    match res {
        Ok(d) => Verdicts {
            outcome: "applied",
            latency_ms,
            probs: rerank::probs(&d),
            ids,
            error: None,
        },
        Err(e) => Verdicts {
            outcome: rerank::outcome(&e),
            latency_ms,
            probs: Vec::new(),
            ids,
            error: Some(e.to_string()),
        },
    }
}

pub async fn cross_arm(
    http: &reqwest::Client,
    url: &str,
    c: &mut Corpus,
    r: &Rec,
    k: usize,
    deadline_ms: u64,
) -> Verdicts {
    let files: Vec<MemoryFile> = r
        .ranked
        .iter()
        .take(k)
        .filter_map(|(id, _)| c.get(id).cloned())
        .collect();
    let ids: Vec<String> = files
        .iter()
        .map(|f| f.frontmatter.id().unwrap_or_default().to_owned())
        .collect();
    let body = JsonValue::Object(vec![
        ("query".to_owned(), JsonValue::String(r.prompt.clone())),
        (
            "texts".to_owned(),
            JsonValue::Array(
                files
                    .iter()
                    .map(|f| JsonValue::String(f.content.clone()))
                    .collect(),
            ),
        ),
        ("truncate".to_owned(), JsonValue::Bool(true)),
    ]);
    let t = Instant::now();
    let call = async {
        let res = http
            .post(url)
            .header("content-type", "application/json")
            .body(body.to_json_string())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}: {text}"));
        }
        let v = crate::json_value(&text)?;
        let mut probs = vec![None; ids.len()];
        for x in v.as_array().unwrap_or_default() {
            let i = x.get("index").and_then(JsonValue::as_f64);
            let s = x.get("score").and_then(JsonValue::as_f64);
            if let (Some(i), Some(s)) = (i, s)
                && let Some(slot) = probs.get_mut(i as usize)
            {
                *slot = Some(s);
            }
        }
        Ok(probs)
    };
    let res = tokio::time::timeout(std::time::Duration::from_millis(deadline_ms), call).await;
    let latency_ms = (t.elapsed().as_secs_f64() * 1000.0).round();
    match res {
        Ok(Ok(probs)) => Verdicts {
            outcome: "applied",
            latency_ms,
            ids,
            probs,
            error: None,
        },
        Ok(Err(e)) => Verdicts {
            outcome: "error",
            latency_ms,
            ids,
            probs: Vec::new(),
            error: Some(e),
        },
        Err(_) => Verdicts {
            outcome: "timeout",
            latency_ms,
            ids,
            probs: Vec::new(),
            error: None,
        },
    }
}

#[must_use]
pub fn kept_of(v: &Verdicts, floor: usize) -> Option<BTreeSet<String>> {
    (v.outcome == "applied").then(|| rerank::keep(&v.ids, &v.probs, floor))
}

#[derive(Default)]
pub struct Tally {
    pub n: usize,
    pub applied: usize,
    pub timeout: usize,
    pub error: usize,
    pub latency: Vec<f64>,
    pub kept: Vec<f64>,
    pub judged: Vec<f64>,
    pub floor_only: usize,
    pub tokens: Vec<f64>,
    pub base_tokens: Vec<f64>,
    pub overlap: Vec<f64>,
}

impl Tally {
    pub fn push(&mut self, v: &Verdicts, floor: usize, arm: &Packed, base: &Packed) {
        self.n += 1;
        match v.outcome {
            "applied" => self.applied += 1,
            "timeout" => self.timeout += 1,
            _ => self.error += 1,
        }
        self.latency.push(v.latency_ms);
        if let Some(k) = kept_of(v, floor) {
            self.kept.push(k.len() as f64);
            self.judged.push(v.ids.len() as f64);
            if k.len() <= floor.min(v.ids.len()) {
                self.floor_only += 1;
            }
        }
        self.tokens.push(arm.tokens as f64);
        self.base_tokens.push(base.tokens as f64);
        self.overlap.push(jaccard(&arm.ids, &base.ids));
    }

    #[must_use]
    pub fn render(&self, name: &str) -> String {
        let s = |xs: &[f64]| {
            let mut v = xs.to_vec();
            v.sort_by(f64::total_cmp);
            v
        };
        let mean = |xs: &[f64]| xs.iter().sum::<f64>() / xs.len().max(1) as f64;
        let (lat, tok, base) = (s(&self.latency), s(&self.tokens), s(&self.base_tokens));
        format!(
            "{name:<28} n={:<4} applied={:<4} timeout={:<4} error={:<4} lat p50/p95/p99={:.0}/{:.0}/{:.0} ms  kept/judged={:.1}/{:.1}  floor-only={}  tokens mean/p95={:.0}/{:.0} (sim baseline {:.0}/{:.0})  overlap={:.2}\n",
            self.n,
            self.applied,
            self.timeout,
            self.error,
            pct(&lat, 50.0),
            pct(&lat, 95.0),
            pct(&lat, 99.0),
            mean(&self.kept),
            mean(&self.judged),
            self.floor_only,
            mean(&tok),
            pct(&tok, 95.0),
            mean(&base),
            pct(&base, 95.0),
            mean(&self.overlap),
        )
    }
}

#[must_use]
pub fn agreement(a: &Verdicts, b: &Verdicts) -> Option<(usize, usize, f64)> {
    if a.outcome != "applied" || b.outcome != "applied" {
        return None;
    }
    let mut same = 0;
    let mut n = 0;
    let mut delta = 0.0;
    for (x, y) in a.probs.iter().zip(&b.probs) {
        if let (Some(x), Some(y)) = (x, y) {
            n += 1;
            delta += (x - y).abs();
            if (*x >= rerank::PASS) == (*y >= rerank::PASS) {
                same += 1;
            }
        }
    }
    Some((same, n, delta))
}

#[must_use]
pub fn verdicts_json(v: &Verdicts, floor: usize, p: &Packed) -> JsonValue {
    let num = JsonValue::Number;
    let mut o = vec![
        (
            "outcome".to_owned(),
            JsonValue::String(v.outcome.to_owned()),
        ),
        ("latencyMs".to_owned(), num(v.latency_ms)),
        (
            "probs".to_owned(),
            JsonValue::Object(
                v.ids
                    .iter()
                    .zip(v.probs.iter().copied().chain(std::iter::repeat(None)))
                    .map(|(id, p)| (id.clone(), p.map_or(JsonValue::Null, num)))
                    .collect(),
            ),
        ),
        (
            "kept".to_owned(),
            num(kept_of(v, floor).map_or(0.0, |k| k.len() as f64)),
        ),
        ("packed".to_owned(), packed_json(p)),
    ];
    if let Some(e) = &v.error {
        o.push(("error".to_owned(), JsonValue::String(e.clone())));
    }
    JsonValue::Object(o)
}

#[must_use]
pub fn packed_json(p: &Packed) -> JsonValue {
    JsonValue::Object(vec![
        (
            "ids".to_owned(),
            JsonValue::Array(p.ids.iter().cloned().map(JsonValue::String).collect()),
        ),
        ("tokens".to_owned(), JsonValue::Number(p.tokens as f64)),
    ])
}

pub fn class_counts(classes: &[Class]) -> BTreeMap<Class, usize> {
    let mut m = BTreeMap::new();
    for c in classes {
        *m.entry(*c).or_insert(0) += 1;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_support::temp_dir;

    fn rec(prompt: &str, session: &str, at: &str) -> Rec {
        Rec {
            at: at.to_owned(),
            at_ms: parse_instant(at).unwrap_or(0.0),
            session: Some(session.to_owned()),
            prompt: prompt.to_owned(),
            ranked: Vec::new(),
            selected: Vec::new(),
            packed: 0.0,
            budget: 2000.0,
            limit: 20.0,
            lambda: 0.7,
        }
    }

    #[test]
    fn prompts_fall_into_one_published_class() {
        let long = "x".repeat(BRIEF_CHARS);
        let recs = [
            rec(&long, "a", "2026-10-13T00:00:00.000Z"),
            rec(&long, "a", "2026-10-13T00:00:01.000Z"),
            rec("go on", "a", "2026-10-13T00:00:02.000Z"),
            rec("<task-notification>x", "a", "2026-10-13T00:00:03.000Z"),
            rec("  ", "b", "2026-10-13T00:00:04.000Z"),
        ];
        assert_eq!(
            classify(&recs),
            [
                Class::Subagent,
                Class::Real,
                Class::Short,
                Class::Notification,
                Class::Empty
            ]
        );
    }

    #[test]
    fn recent_turns_are_the_user_turns_before_the_recall() {
        let mut turns: Turns = HashMap::new();
        turns.insert(
            "a".to_owned(),
            vec![
                (1.0, "one".to_owned()),
                (2.0, "two".to_owned()),
                (3.0, "three".to_owned()),
                (9.0, "later".to_owned()),
            ],
        );
        let mut r = rec("three", "a", "x");
        r.at_ms = 5.0;
        assert_eq!(recent_for(&turns, &r, 2), ["one", "two"]);
        r.session = Some("z".to_owned());
        assert!(recent_for(&turns, &r, 2).is_empty());
    }

    #[test]
    fn the_journal_and_memories_load_from_an_export_shape() {
        let dir = temp_dir("memory-rerank-replay-");
        let mem = dir.path().join("memories").join("2026-10-13");
        std::fs::create_dir_all(&mem).unwrap_or_else(|e| panic!("{e}"));
        for (id, body) in [("mem-a", "alpha body"), ("mem-b", "beta body")] {
            std::fs::write(
                mem.join(format!("{id}.md")),
                format!("---\ncategory: \"fact\"\ncreated: \"2026-10-12T00:00:00.000Z\"\nid: \"{id}\"\nnamespace: \"team\"\nsource: \"test\"\nstatus: \"active\"\nupdated: \"2026-10-14T00:00:00.000Z\"\n---\n\n{body}\n"),
            )
            .unwrap_or_else(|e| panic!("{e}"));
        }
        let journal = dir.path().join("recall-journal.jsonl");
        std::fs::write(
            &journal,
            "{\"at\":\"2026-10-13T00:00:00.000Z\",\"sessionKey\":\"s\",\"prompt\":\"alpha\",\"params\":{\"budgetTokens\":2000,\"limit\":5,\"mmrLambda\":0.7},\"scores\":{\"mem-a\":1.5,\"mem-b\":1.2,\"mem-gone\":1.0},\"selectedIds\":[\"mem-a\",\"mem-b\"],\"packedTokens\":12}\n{\"at\":\"2026-10-13T00:00:01.000Z\",\"promptHash\":\"h\"}\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let recs = read_recalls(&journal).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].ranked.len(), 3);
        let mut c = Corpus::open(&dir.path().join("memories")).unwrap_or_else(|e| panic!("{e}"));
        let d = drift(&mut c, &recs[0], 40);
        assert_eq!((d.checked, d.missing, d.edited), (3, 1, 2));
        let base = simulate(&mut c, &recs[0], None);
        assert_eq!(base.ids, ["mem-a", "mem-b"]);
        assert!((jaccard(&base.ids, &recs[0].selected) - 1.0).abs() < 1e-9);
        let only: BTreeSet<String> = ["mem-b".to_owned()].into();
        assert_eq!(simulate(&mut c, &recs[0], Some(&only)).ids, ["mem-b"]);
    }

    #[test]
    fn two_runs_agree_by_verdict() {
        let v = |ps: Vec<Option<f64>>| Verdicts {
            outcome: "applied",
            latency_ms: 1.0,
            ids: vec!["a".to_owned(), "b".to_owned()],
            probs: ps,
            error: None,
        };
        let got = agreement(
            &v(vec![Some(0.9), Some(0.2)]),
            &v(vec![Some(0.6), Some(0.7)]),
        );
        let (same, n, delta) = got.unwrap_or_default();
        assert_eq!((same, n), (1, 2));
        assert!((delta - 0.8).abs() < 1e-9);
    }
}
