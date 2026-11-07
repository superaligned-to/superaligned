//! Deterministic, seeded workload generation: the benchmark corpus and the
//! synthetic journeys.
//!
//! One seed drives everything: memory ids, namespaces, categories, timestamps,
//! content tokens, structured attributes, query labels. Regenerating with the
//! same seed and the same spec produces the same tree, the same manifest and
//! the same journeys — across machines and languages — which is what makes an
//! A/B comparison between two engines meaningful. The seed is recorded in the
//! manifest and in every journey journal; nothing here reads a clock or an
//! environment variable.
//!
//! Privacy: the corpus is synthetic by construction (word lists and an
//! index-derived token), so a generated tree, manifest or journey can be
//! committed or shared without sanitization. A production-derived replay is
//! opt-in, bounded and off by default.
//!
//! The label rule for the query set is deliberately mechanical: a memory's
//! content ends with a token unique to it (`key k000042`), and its query is
//! that token plus the memory's subject word. The expected answer of a query
//! is exactly the one current memory that carries the token, so a ranking that
//! drops it is a real miss rather than a label disagreement.

use std::path::Path;

use memory_core::content_hash::compute_hash;
use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use memory_server::backend::agent_conv::form_escape;
use memory_store::filesystem::FS_STORAGE_FACTORY;
use memory_store::port::{StorageFactory, StorageLike};

use crate::journal::{Body, Corpus, Entry, Journal, Normalize, Request, Response, Tolerance};

/// The full benchmark workload: 50,000 memories across 25 namespaces, 1,000
/// queries. `Spec::corpus_w()` builds it; tests use `Spec::small()`.
pub const PLAN_MEMORIES: usize = 50_000;
pub const PLAN_NAMESPACES: usize = 25;
pub const PLAN_QUERIES: usize = 1_000;

/// The generation parameters; `seed` is the recorded one.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub seed: u64,
    pub memories: usize,
    pub namespaces: usize,
    pub queries: usize,
}

impl Spec {
    /// The full benchmark workload.
    #[must_use]
    pub fn corpus_w() -> Self {
        Spec {
            seed: 20_261_016,
            memories: PLAN_MEMORIES,
            namespaces: PLAN_NAMESPACES,
            queries: PLAN_QUERIES,
        }
    }

    /// A small corpus with the same shape (a few namespaces, a superseded
    /// fraction, a query per memory) so tests exercise the generator, not its
    /// full size.
    #[must_use]
    pub fn small() -> Self {
        Spec {
            seed: 20_261_016,
            memories: 48,
            namespaces: 4,
            queries: 12,
        }
    }
}

/// The xorshift-free splitmix64 generator: four lines, a fixed definition, and
/// the same sequence in any language that reimplements it (the recorder on the
/// Node side only needs the *seed*, never the sequence, but a reimplementation
/// that wanted to derive the same corpus could).
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    #[must_use]
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in `0..bound` (`bound > 0`).
    #[must_use]
    pub fn below(&mut self, bound: usize) -> usize {
        assert!(bound > 0, "below() needs a positive bound");
        (self.next_u64() % bound as u64) as usize
    }

    #[must_use]
    pub fn pick<'a, T>(&mut self, options: &'a [T]) -> &'a T {
        &options[self.below(options.len())]
    }
}

/// One generated memory: what the writer needs plus what the label set and the
/// manifest read.
#[derive(Clone, Debug, PartialEq)]
pub struct CorpusMemory {
    pub id: String,
    pub namespace: String,
    pub content: String,
    /// The unique token the query set labels from.
    pub token: String,
    pub created: String,
    pub superseded: bool,
}

/// A labelled query: the prompt, the namespace to ask in, the one memory that
/// must be found.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub prompt: String,
    pub namespace: String,
    pub expected_id: String,
}

const SUBJECTS: [&str; 12] = [
    "deploy",
    "rollout",
    "migration",
    "backup",
    "cache",
    "queue",
    "index",
    "shard",
    "token",
    "digest",
    "ledger",
    "journal",
];
const VERBS: [&str; 6] = [
    "runs on",
    "moved to",
    "depends on",
    "was replaced by",
    "is scheduled for",
    "waits for",
];
const OBJECTS: [&str; 6] = [
    "port 3000",
    "the staging cluster",
    "a nightly window",
    "the second region",
    "the search index",
    "the postgres primary",
];
const REGIONS: [&str; 4] = ["us-east", "us-west", "eu-central", "ap-south"];
const CATEGORIES: [MemoryCategory; 4] = [
    MemoryCategory::Fact,
    MemoryCategory::Decision,
    MemoryCategory::Preference,
    MemoryCategory::Moment,
];

/// The namespace for slot `index`: `default` first, followed by one configured
/// namespace per remaining slot.
#[must_use]
pub fn namespace_name(index: usize) -> String {
    if index == 0 {
        "default".to_owned()
    } else {
        format!("workload-{index:02}")
    }
}

fn timestamp(base_ms: i64, offset_minutes: i64) -> String {
    let millis = base_ms + offset_minutes * 60_000;
    let seconds = millis.div_euclid(1000);
    let millis_part = millis.rem_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3600;
    let minute = (seconds_of_day % 3600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis_part:03}Z")
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm, the same
/// one the `chrono` crate and `Date` use underneath). Hand-rolled so the crate
/// carries no calendar dependency for one formatting call.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month, day)
}

/// The base epoch of every generated timestamp: 2026-01-01T00:00:00.000Z.
pub const BASE_MS: i64 = 1_767_225_600_000;

/// The corpus, in id order, deterministic for a given spec.
#[must_use]
pub fn corpus(spec: &Spec) -> Vec<CorpusMemory> {
    let mut rng = Rng::new(spec.seed);
    (0..spec.memories)
        .map(|index| {
            let namespace = namespace_name(index % spec.namespaces.max(1));
            let subject = rng.pick(&SUBJECTS);
            let verb = rng.pick(&VERBS);
            let object = rng.pick(&OBJECTS);
            let token = format!("k{index:06}");
            let content = format!("the {subject} {verb} {object} (key {token})");
            // One in nine is superseded (a current-truth filter has something
            // to drop); the rest are current.
            let superseded = index % 9 == 4;
            let created = timestamp(BASE_MS, (index % 240) as i64);
            let updated = timestamp(BASE_MS, (index % 240 + 1) as i64);
            CorpusMemory {
                id: format!("w-{index:06}"),
                namespace,
                content,
                token,
                created: if superseded { created } else { updated },
                superseded,
            }
        })
        .collect()
}

/// The labelled query set: one query per `stride`-th current memory in a
/// shared namespace, its expected answer exactly that memory. Private and
/// superseded candidates are skipped (a query that must fail would be a
/// different assertion), so the set can be smaller than `spec.queries` when
/// the corpus is small.
#[must_use]
pub fn queries(spec: &Spec, corpus: &[CorpusMemory]) -> Vec<Query> {
    let wanted = spec.queries.min(corpus.len());
    if wanted == 0 {
        return Vec::new();
    }
    let stride = (corpus.len() / wanted).max(1);
    let mut out = Vec::new();
    let mut index = 0;
    while index < corpus.len() && out.len() < wanted {
        let memory = &corpus[index];
        if !memory.superseded {
            let subject = memory
                .content
                .split(' ')
                .nth(1)
                .unwrap_or("memory")
                .to_owned();
            out.push(Query {
                prompt: format!("{subject} {}", memory.token),
                namespace: memory.namespace.clone(),
                expected_id: memory.id.clone(),
            });
        }
        index += stride;
    }
    out
}

/// Writes the corpus into a store tree through the Rust backend (the writer is
/// verified to be compatible with the Node engine in both directions).
pub async fn write_corpus(
    dir: &Path,
    corpus: &[CorpusMemory],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    write_corpus_with(dir, corpus, false).await
}

/// `write_corpus`, optionally with graph structure (see [`corpus_writes`]).
pub async fn write_corpus_with(
    dir: &Path,
    corpus: &[CorpusMemory],
    graph: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    FS_STORAGE_FACTORY.clear_all_static_caches();
    let storage = FS_STORAGE_FACTORY.create(dir);
    storage.ensure_directories().await?;
    for write in corpus_writes(corpus, graph) {
        storage.write_memory(write).await?;
    }
    Ok(())
}

/// The records `write_corpus_with` stores. With `graph`, each record gets an
/// `entityRef` (one entity per twenty records, shared across namespaces), a
/// `threadId` (four consecutive records of a namespace per thread) and, for
/// every third record, a `supports` link to the previous record of its
/// namespace, so graph traversal has edges to follow.
#[must_use]
pub fn corpus_writes(corpus: &[CorpusMemory], graph: bool) -> Vec<MemoryWrite> {
    let mut last: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
    let mut seen: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    let mut out = Vec::with_capacity(corpus.len());
    for (idx, memory) in corpus.iter().enumerate() {
        let prev = last.insert(memory.namespace.as_str(), memory.id.as_str());
        let nth = seen.entry(memory.namespace.as_str()).or_default();
        *nth += 1;
        let mut frontmatter = MemoryFrontmatter::new(
            memory.id.clone(),
            MemoryCategory::Fact,
            memory.created.clone(),
            memory.created.clone(),
            "workload",
            memory.namespace.clone(),
        );
        let mut rng = Rng::new(spec_mix(&memory.id));
        frontmatter.set("tags", {
            let tag = rng.pick(&["ops", "data", "ui", "infra"]);
            JsonValue::Array(vec![JsonValue::from(*tag)])
        });
        frontmatter.set("importance", {
            let score = (rng.below(100) as f64) / 100.0;
            JsonValue::Object(vec![
                ("score".to_owned(), JsonValue::Number(score)),
                ("level".to_owned(), JsonValue::from("normal")),
            ])
        });
        frontmatter.set(
            "structuredAttributes",
            JsonValue::Object(vec![
                ("region".to_owned(), JsonValue::from(*rng.pick(&REGIONS))),
                ("service".to_owned(), JsonValue::from(*rng.pick(&SUBJECTS))),
            ]),
        );
        frontmatter.set("category", {
            let category = *rng.pick(&CATEGORIES);
            JsonValue::from(category.as_str())
        });
        if graph {
            frontmatter.set("entityRef", format!("svc-{:04}", idx / 20));
            frontmatter.set("threadId", format!("thread-{:05}", (*nth - 1) / 4));
            if let (true, Some(prev)) = (idx % 3 == 0, prev) {
                frontmatter.set(
                    "links",
                    JsonValue::Array(vec![JsonValue::Object(vec![
                        ("kind".to_owned(), JsonValue::from("supports")),
                        ("targetId".to_owned(), JsonValue::from(prev)),
                    ])]),
                );
            }
        }
        if memory.superseded {
            // The status literal is a corpus construction, not a read-path
            // comparison (the guard's negative rule targets comparisons).
            frontmatter.set("status", "superseded");
            frontmatter.set("supersededAt", timestamp(BASE_MS, 240));
        }
        out.push(MemoryWrite {
            frontmatter,
            content: memory.content.clone(),
        });
    }
    out
}

/// A per-id seed for the attribute draw, so attributes are stable per memory
/// and independent of the corpus order.
fn spec_mix(id: &str) -> u64 {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for byte in id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

/// The manifest: the spec, the seed, per-namespace counts and a content digest
/// over every record. Two runs with the same spec must produce identical
/// manifests; the lane asserts exactly that.
#[must_use]
pub fn manifest(spec: &Spec, corpus: &[CorpusMemory], queries: &[Query]) -> JsonValue {
    let mut namespace_counts: Vec<(String, usize)> = Vec::new();
    for memory in corpus {
        match namespace_counts
            .iter_mut()
            .find(|(name, _)| *name == memory.namespace)
        {
            Some((_, count)) => *count += 1,
            None => namespace_counts.push((memory.namespace.clone(), 1)),
        }
    }
    namespace_counts.sort_by(|left, right| left.0.cmp(&right.0));
    let namespaces = JsonValue::Array(
        namespace_counts
            .iter()
            .map(|(name, count)| {
                JsonValue::Object(vec![
                    ("name".to_owned(), JsonValue::from(name.as_str())),
                    ("records".to_owned(), JsonValue::Number(*count as f64)),
                ])
            })
            .collect(),
    );
    JsonValue::Object(vec![
        (
            "generatedBy".to_owned(),
            JsonValue::from("crates/memory-bench/src/workload.rs"),
        ),
        ("seed".to_owned(), JsonValue::Number(spec.seed as f64)),
        (
            "spec".to_owned(),
            JsonValue::Object(vec![
                (
                    "memories".to_owned(),
                    JsonValue::Number(spec.memories as f64),
                ),
                (
                    "namespaces".to_owned(),
                    JsonValue::Number(spec.namespaces as f64),
                ),
                ("queries".to_owned(), JsonValue::Number(spec.queries as f64)),
            ]),
        ),
        ("records".to_owned(), JsonValue::Number(corpus.len() as f64)),
        (
            "superseded".to_owned(),
            JsonValue::Number(corpus.iter().filter(|m| m.superseded).count() as f64),
        ),
        (
            "queries".to_owned(),
            JsonValue::Number(queries.len() as f64),
        ),
        ("namespaces".to_owned(), namespaces),
        ("digest".to_owned(), JsonValue::from(digest(corpus))),
    ])
}

/// A digest over `id`, namespace and content hash of every record, in order.
#[must_use]
pub fn digest(corpus: &[CorpusMemory]) -> String {
    let lines: Vec<String> = corpus
        .iter()
        .map(|memory| {
            format!(
                "{}\t{}\t{}",
                memory.id,
                memory.namespace,
                compute_hash(&memory.content)
            )
        })
        .collect();
    compute_hash(&lines.join("\n"))
}

/// The normalization every journey response uses: clock-derived fields are
/// volatile (the two engines read the clock at their own instants) and ranked
/// scores carry the plan's one-ULP tolerance (V8's `Math.log` against the
/// platform libm). Everything else — ids, counts, order, text — is asserted.
#[must_use]
pub fn journey_normalize() -> Normalize {
    Normalize {
        volatile: vec![
            "lastAccessed".to_owned(),
            "items[*].lastAccessed".to_owned(),
            "memories[*].lastAccessed".to_owned(),
            "results[*].lastAccessed".to_owned(),
        ],
        unordered: Vec::new(),
        tolerance: vec![
            Tolerance {
                path: "trace[*].score".to_owned(),
                ulp: 1,
            },
            Tolerance {
                path: "items[*].score".to_owned(),
                ulp: 1,
            },
            Tolerance {
                path: "results[*].score".to_owned(),
                ulp: 1,
            },
        ],
    }
}

fn request(method: &str, path: &str, body: Option<JsonValue>) -> Request {
    Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers: vec![("accept".to_owned(), "application/json".to_owned())],
        body,
    }
}

/// The synthetic journeys: the same requests sent to two engines, no recorded
/// responses. Bounded by `max_entries` so a lane can keep it small; the
/// generator's default covers a list, a recall, a search, a get, a count and
/// an MCP initialize per covered namespace.
#[must_use]
pub fn journeys(
    spec: &Spec,
    corpus: &[CorpusMemory],
    queries: &[Query],
    max_entries: usize,
) -> Journal {
    let normalize = journey_normalize();
    let mut entries: Vec<Entry> = Vec::new();
    let mut push = |name: String, request: Request| {
        entries.push(Entry {
            name,
            request,
            response: None,
            normalize: normalize.clone(),
        });
    };

    push("GET /healthz".to_owned(), request("GET", "/healthz", None));

    let namespaces: Vec<String> = {
        let mut names: Vec<String> = Vec::new();
        for memory in corpus {
            if !names.contains(&memory.namespace) {
                names.push(memory.namespace.clone());
            }
        }
        names
    };
    let covered = namespaces.len().min(4);

    for namespace in namespaces.iter().take(covered) {
        push(
            format!("GET /v1/memories?namespace={namespace}"),
            request(
                "GET",
                &format!("/v1/memories?namespace={namespace}&limit=20"),
                None,
            ),
        );
    }
    for query in queries {
        push(
            format!("POST /v1/recalls {}", query.expected_id),
            request(
                "POST",
                &format!("/v1/recalls?namespace={}", query.namespace),
                Some(JsonValue::Object(vec![(
                    "prompt".to_owned(),
                    JsonValue::from(query.prompt.as_str()),
                )])),
            ),
        );
    }
    for memory in corpus
        .iter()
        .filter(|memory| !memory.superseded)
        .take(covered * 2)
    {
        push(
            format!("GET /v1/memories/{}", memory.id),
            request(
                "GET",
                &format!("/v1/memories/{}?namespace={}", memory.id, memory.namespace),
                None,
            ),
        );
    }
    for query in queries.iter().take(covered * 2) {
        push(
            format!("GET /v1/memories?q= {}", query.expected_id),
            request(
                "GET",
                &format!(
                    "/v1/memories?namespace={}&q={}",
                    query.namespace,
                    form_escape(&query.prompt)
                ),
                None,
            ),
        );
    }
    for namespace in namespaces.iter().take(covered) {
        push(
            format!("GET /v1/memories/counts?namespace={namespace}"),
            request(
                "GET",
                &format!("/v1/memories/counts?namespace={namespace}&groupBy=category"),
                None,
            ),
        );
    }
    push(
        "POST /mcp initialize".to_owned(),
        request(
            "POST",
            "/mcp",
            Some(JsonValue::Object(vec![
                ("jsonrpc".to_owned(), JsonValue::from("2.0")),
                ("id".to_owned(), JsonValue::Number(1.0)),
                ("method".to_owned(), JsonValue::from("initialize")),
                (
                    "params".to_owned(),
                    JsonValue::Object(vec![
                        ("protocolVersion".to_owned(), JsonValue::from("2025-06-18")),
                        ("capabilities".to_owned(), JsonValue::Object(Vec::new())),
                        (
                            "clientInfo".to_owned(),
                            JsonValue::Object(vec![
                                ("name".to_owned(), JsonValue::from("memory-bench")),
                                ("version".to_owned(), JsonValue::from("0.1.0")),
                            ]),
                        ),
                    ]),
                ),
            ])),
        ),
    );

    entries.truncate(max_entries.max(1));
    Journal {
        version: crate::journal::JOURNAL_VERSION,
        generated_by: "crates/memory-bench/src/workload.rs".to_owned(),
        scenario: "workload-journeys".to_owned(),
        oracle: crate::journal::Oracle::default(),
        corpus: Corpus {
            name: Some("workload".to_owned()),
            seed: Some(spec.seed as f64),
            records: Some(corpus.len() as f64),
        },
        entries,
    }
}

/// Renders a journal as the JSON text the runner reads (and the recorder's
/// Node side writes; keys are camelCase like every other fixture).
#[must_use]
pub fn journal_json(journal: &Journal) -> JsonValue {
    let entries = JsonValue::Array(
        journal
            .entries
            .iter()
            .map(|entry| {
                let mut object = vec![
                    ("name".to_owned(), JsonValue::from(entry.name.as_str())),
                    (
                        "request".to_owned(),
                        JsonValue::Object(vec![
                            (
                                "method".to_owned(),
                                JsonValue::from(entry.request.method.as_str()),
                            ),
                            (
                                "path".to_owned(),
                                JsonValue::from(entry.request.path.as_str()),
                            ),
                            (
                                "headers".to_owned(),
                                JsonValue::Array(
                                    entry
                                        .request
                                        .headers
                                        .iter()
                                        .map(|(name, value)| {
                                            JsonValue::Array(vec![
                                                JsonValue::from(name.as_str()),
                                                JsonValue::from(value.as_str()),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                            (
                                "body".to_owned(),
                                entry.request.body.clone().unwrap_or(JsonValue::Null),
                            ),
                        ]),
                    ),
                ];
                if let Some(response) = &entry.response {
                    object.push(("response".to_owned(), response_json(response)));
                }
                if entry.normalize != Normalize::default() {
                    let mut normalize = Vec::new();
                    if !entry.normalize.volatile.is_empty() {
                        normalize.push((
                            "volatile".to_owned(),
                            JsonValue::Array(
                                entry
                                    .normalize
                                    .volatile
                                    .iter()
                                    .map(|path| JsonValue::from(path.as_str()))
                                    .collect(),
                            ),
                        ));
                    }
                    if !entry.normalize.unordered.is_empty() {
                        normalize.push((
                            "unordered".to_owned(),
                            JsonValue::Array(
                                entry
                                    .normalize
                                    .unordered
                                    .iter()
                                    .map(|path| JsonValue::from(path.as_str()))
                                    .collect(),
                            ),
                        ));
                    }
                    if !entry.normalize.tolerance.is_empty() {
                        normalize.push((
                            "tolerance".to_owned(),
                            JsonValue::Array(
                                entry
                                    .normalize
                                    .tolerance
                                    .iter()
                                    .map(|rule| {
                                        JsonValue::Object(vec![
                                            (
                                                "path".to_owned(),
                                                JsonValue::from(rule.path.as_str()),
                                            ),
                                            ("ulp".to_owned(), JsonValue::Number(rule.ulp as f64)),
                                        ])
                                    })
                                    .collect(),
                            ),
                        ));
                    }
                    object.push(("normalize".to_owned(), JsonValue::Object(normalize)));
                }
                JsonValue::Object(object)
            })
            .collect(),
    );
    let mut root = vec![
        (
            "version".to_owned(),
            JsonValue::Number(f64::from(journal.version)),
        ),
        (
            "generatedBy".to_owned(),
            JsonValue::from(journal.generated_by.as_str()),
        ),
        (
            "scenario".to_owned(),
            JsonValue::from(journal.scenario.as_str()),
        ),
    ];
    let corpus = &journal.corpus;
    if corpus.name.is_some() || corpus.seed.is_some() || corpus.records.is_some() {
        let mut object = Vec::new();
        if let Some(name) = &corpus.name {
            object.push(("name".to_owned(), JsonValue::from(name.as_str())));
        }
        if let Some(seed) = corpus.seed {
            object.push(("seed".to_owned(), JsonValue::Number(seed)));
        }
        if let Some(records) = corpus.records {
            object.push(("records".to_owned(), JsonValue::Number(records)));
        }
        root.push(("corpus".to_owned(), JsonValue::Object(object)));
    }
    root.push(("requests".to_owned(), entries));
    JsonValue::Object(root)
}

fn response_json(response: &Response) -> JsonValue {
    let body = match &response.body {
        Body::Empty => JsonValue::Object(vec![("type".to_owned(), JsonValue::from("empty"))]),
        Body::Json(value) => JsonValue::Object(vec![
            ("type".to_owned(), JsonValue::from("json")),
            ("value".to_owned(), value.clone()),
        ]),
        Body::Text(text) => JsonValue::Object(vec![
            ("type".to_owned(), JsonValue::from("text")),
            ("value".to_owned(), JsonValue::from(text.as_str())),
        ]),
    };
    JsonValue::Object(vec![
        (
            "status".to_owned(),
            JsonValue::Number(f64::from(response.status)),
        ),
        (
            "headers".to_owned(),
            JsonValue::Array(
                response
                    .headers
                    .iter()
                    .map(|(name, value)| {
                        JsonValue::Array(vec![
                            JsonValue::from(name.as_str()),
                            JsonValue::from(value.as_str()),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("body".to_owned(), body),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_seed_generates_the_same_corpus_digest() {
        let first = corpus(&Spec::small());
        let second = corpus(&Spec::small());
        assert_eq!(first, second);
        assert_eq!(digest(&first), digest(&second));

        let mut other = Spec::small();
        other.seed += 1;
        assert_ne!(
            digest(&first),
            digest(&corpus(&other)),
            "the seed must change the corpus"
        );
    }

    #[test]
    fn the_corpus_carries_its_shape() {
        let spec = Spec::small();
        let corpus = corpus(&spec);
        assert_eq!(corpus.len(), spec.memories);
        assert!(corpus.iter().any(|memory| memory.superseded));
        assert!(
            corpus.iter().any(|memory| memory.namespace == "default"),
            "the default namespace is covered"
        );
        assert!(
            corpus
                .iter()
                .any(|memory| memory.namespace.starts_with("workload-")),
            "a non-default namespace is covered"
        );
        for memory in &corpus {
            assert!(memory.content.contains(&memory.token));
        }
    }

    #[test]
    fn queries_label_the_one_memory_carrying_the_token() {
        let spec = Spec::small();
        let corpus = corpus(&spec);
        let queries = queries(&spec, &corpus);
        assert!(!queries.is_empty());
        for query in &queries {
            let token = query
                .prompt
                .split(' ')
                .next_back()
                .unwrap_or_default()
                .to_owned();
            let matches: Vec<&CorpusMemory> = corpus
                .iter()
                .filter(|memory| memory.token == token && !memory.superseded)
                .collect();
            assert_eq!(
                matches.len(),
                1,
                "token {token} must label exactly one memory"
            );
            assert_eq!(matches[0].id, query.expected_id);
            assert_eq!(matches[0].namespace, query.namespace);
        }
    }

    #[test]
    fn the_manifest_records_the_seed_and_the_counts() {
        let spec = Spec::small();
        let corpus = corpus(&spec);
        let queries = queries(&spec, &corpus);
        let manifest = manifest(&spec, &corpus, &queries);
        assert_eq!(
            manifest.get("seed").and_then(JsonValue::as_f64),
            Some(spec.seed as f64)
        );
        assert_eq!(
            manifest.get("records").and_then(JsonValue::as_f64),
            Some(corpus.len() as f64)
        );
        assert!(manifest.get("digest").and_then(JsonValue::as_str).is_some());
        let namespaces = manifest
            .get("namespaces")
            .and_then(JsonValue::as_array)
            .unwrap_or_default();
        let total: f64 = namespaces
            .iter()
            .filter_map(|entry| entry.get("records").and_then(JsonValue::as_f64))
            .sum();
        assert_eq!(total, corpus.len() as f64);
    }

    #[test]
    fn journeys_are_requests_without_responses_and_reparse() {
        let spec = Spec::small();
        let corpus = corpus(&spec);
        let queries = queries(&spec, &corpus);
        let full = journeys(&spec, &corpus, &queries, usize::MAX);
        assert!(full.entries.len() >= 20, "{}", full.entries.len());
        assert!(full.entries.iter().all(|entry| entry.response.is_none()));
        let text = journal_json(&full).to_json_string();
        let reparsed = Journal::from_json_str(&text).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(reparsed.entries.len(), full.entries.len());
        let recall = reparsed
            .entries
            .iter()
            .find(|entry| entry.request.path.starts_with("/v1/recalls"))
            .unwrap_or_else(|| panic!("no recall entry"));
        assert!(!recall.normalize.tolerance.is_empty());
        assert!(recall.request.body.is_some());
    }

    #[test]
    fn the_journey_entry_limit_is_respected() {
        let spec = Spec::small();
        let corpus = corpus(&spec);
        let queries = queries(&spec, &corpus);
        assert_eq!(journeys(&spec, &corpus, &queries, 3).entries.len(), 3);
        // A zero limit still yields a usable journal (the health check).
        assert_eq!(journeys(&spec, &corpus, &queries, 0).entries.len(), 1);
    }

    #[test]
    fn timestamps_are_iso_and_move_with_the_offset() {
        assert_eq!(timestamp(BASE_MS, 0), "2026-01-01T00:00:00.000Z");
        assert_eq!(timestamp(BASE_MS, 60), "2026-01-01T01:00:00.000Z");
        assert_eq!(timestamp(BASE_MS, 24 * 60), "2026-01-02T00:00:00.000Z");
        assert_eq!(timestamp(BASE_MS, -1), "2025-12-31T23:59:00.000Z");
        assert!(crate::journal::is_iso_timestamp(&timestamp(BASE_MS, 12345)));
    }

    #[tokio::test]
    async fn a_written_corpus_reads_back_with_its_records() {
        let dir = crate::tests_support::temp_dir("memory-workload-");
        let spec = Spec {
            memories: 12,
            namespaces: 3,
            ..Spec::small()
        };
        let corpus = corpus(&spec);
        write_corpus(dir.path(), &corpus)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        FS_STORAGE_FACTORY.clear_all_static_caches();
        let storage = FS_STORAGE_FACTORY.create(dir.path());
        let read = storage
            .read_all_memories(None)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(read.len(), corpus.len());
        let ids: Vec<String> = read
            .iter()
            .map(|memory| memory.frontmatter.id().unwrap_or_default().to_owned())
            .collect();
        assert!(ids.contains(&corpus[0].id));
    }
}
