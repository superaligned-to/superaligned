#![recursion_limit = "256"]
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use superaligned_engine::core::graph::store::GraphStore;
use superaligned_engine::core::rank::{
    DEFAULT_MIN_RELEVANCE, RankDeps, RankRequest, ScopeIndex, SeedOutcome, rank_seeded, seed_stage,
};
use superaligned_engine::core::search::port::SearchHit;
use superaligned_engine::core::search::vector::VectorHit;
use superaligned_engine::core::types::{MemoryFrontmatter, MemoryWrite};
use superaligned_engine::memory::recall::{mmr_depth, seed_width, weights};
use superaligned_engine::memory::service::{RecallOverrides, graph_options_of, recall_settings};
use superaligned_engine::service::config::{
    DEFAULT_OLLAMA_MODEL, EmbeddingMode, EmbeddingsConfig, default_min_cosine_for,
};
use superaligned_engine::service::embeddings::client::EmbeddingClient;
use superaligned_engine::service::entity_alias::read_alias_table;
use superaligned_engine::service::service::{ArmedSearch, snapshot};
use superaligned_engine::store::port::StorageLike;
use superaligned_tests::{temp_dir, vocab};

const NS: &str = "default";
const AT: &str = "2026-06-01T00:00:00.000Z";
const NOW_MS: f64 = 1_790_000_000_000.0;
const BUDGET_TOKENS: i64 = 4000;
const RRF_K: f64 = 60.0;
const STUB_DIMS: usize = 384;
const BATCH: usize = 64;

struct Doc {
    text: String,
    kind: &'static str,
}

struct Query {
    text: String,
    gold: Vec<usize>,
}

struct Dataset {
    name: &'static str,
    docs: Vec<Doc>,
    queries: Vec<Query>,
}

enum Embedder {
    Stub,
    Remote(EmbeddingClient),
}

struct Lane {
    label: String,
    embedder: Embedder,
    min_cosine: f64,
}

#[derive(Clone, Copy)]
enum Arm {
    Bm25,
    Vector,
    Hybrid,
    Rrf,
}

const ARMS: [Arm; 4] = [Arm::Bm25, Arm::Vector, Arm::Hybrid, Arm::Rrf];

impl Arm {
    const fn name(self) -> &'static str {
        match self {
            Arm::Bm25 => "bm25",
            Arm::Vector => "vector",
            Arm::Hybrid => "hybrid",
            Arm::Rrf => "rrf",
        }
    }
}

#[derive(Default)]
struct Tally {
    gold_q: usize,
    r5: f64,
    r10: f64,
    r20: f64,
    ndcg: f64,
    disp_q: usize,
    displaced: usize,
    trap_q: usize,
    trapped: usize,
    toks: Vec<usize>,
    lat_ms: Vec<f64>,
}

const FIRST: [&str; 40] = [
    "Ana", "Bruno", "Chiara", "Dario", "Elena", "Fabio", "Giulia", "Hugo", "Irene", "Jonas",
    "Karin", "Luca", "Marta", "Nico", "Olga", "Paolo", "Quinn", "Rosa", "Sven", "Tina", "Umberto",
    "Vera", "Walter", "Xenia", "Yuri", "Zoe", "Aldo", "Bianca", "Carlo", "Delia", "Enzo", "Flora",
    "Gino", "Hanna", "Ivo", "Jade", "Kurt", "Lena", "Mario", "Nora",
];

const LAST: [&str; 10] = [
    "Silva", "Rossi", "Berg", "Moreau", "Novak", "Okafor", "Petrov", "Quist", "Ramos", "Tanaka",
];

const ATTRS: [&str; 80] = [
    "quinoa",
    "chess",
    "kayaking",
    "sushi",
    "jazz",
    "tennis",
    "origami",
    "pottery",
    "salsa",
    "hiking",
    "falafel",
    "sudoku",
    "surfing",
    "kimchi",
    "opera",
    "rowing",
    "knitting",
    "tango",
    "curling",
    "ramen",
    "poetry",
    "archery",
    "paella",
    "bouldering",
    "karaoke",
    "fencing",
    "lasagna",
    "birdwatching",
    "skating",
    "tofu",
    "calligraphy",
    "snorkeling",
    "pretzels",
    "astronomy",
    "cycling",
    "mangoes",
    "juggling",
    "sailing",
    "dumplings",
    "gardening",
    "bowling",
    "risotto",
    "beekeeping",
    "skiing",
    "hummus",
    "woodworking",
    "lacrosse",
    "tacos",
    "embroidery",
    "climbing",
    "pierogi",
    "cricket",
    "fondue",
    "taekwondo",
    "croissants",
    "badminton",
    "baklava",
    "parkour",
    "gelato",
    "volleyball",
    "couscous",
    "harmonica",
    "polo",
    "churros",
    "ballet",
    "lentils",
    "rugby",
    "macarons",
    "ukulele",
    "golf",
    "gnocchi",
    "frisbee",
    "tempura",
    "yoga",
    "burritos",
    "squash",
    "cheesecake",
    "accordion",
    "handball",
    "pistachios",
];

const STOP: [&str; 57] = [
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "at", "for", "with", "as", "by", "is",
    "are", "do", "does", "we", "our", "us", "i", "my", "you", "your", "who", "what", "which",
    "where", "when", "how", "into", "it", "be", "use", "used", "should", "did", "that", "this",
    "chi", "il", "la", "lo", "l", "e", "di", "da", "per", "con", "al", "nostro", "nostra", "un",
    "una", "s", "from",
];

const CONCEPTS: [(&str, &[&str]); 21] = [
    (
        "deploy",
        &[
            "hosting",
            "host",
            "hosted",
            "hosts",
            "platform",
            "deploy",
            "deploys",
            "deployed",
            "deployment",
            "run",
            "runs",
            "fly.io",
            "ship",
        ],
    ),
    ("production", &["production", "prod"]),
    (
        "billing",
        &[
            "billing", "payments", "payment", "checkout", "merchant", "invoice", "invoices",
            "vende", "pays",
        ],
    ),
    (
        "subscription",
        &[
            "subscription",
            "subscriptions",
            "recurring",
            "plans",
            "abbonamento",
        ],
    ),
    ("tax", &["vat", "iva", "tax", "versa"]),
    (
        "archive",
        &["compress", "archive", "tarball", "tarballs", "zip"],
    ),
    (
        "release",
        &["release", "releases", "bundle", "artifact", "artifacts"],
    ),
    ("package", &["pnpm", "npm", "yarn", "package", "packages"]),
    (
        "format",
        &[
            "format",
            "formats",
            "formatter",
            "formatting",
            "biome",
            "rustfmt",
        ],
    ),
    ("backup", &["backup", "backups", "snapshot", "snapshots"]),
    ("storage", &["bucket", "r2", "stored", "storage", "s3"]),
    (
        "embedding",
        &["embedding", "embeddings", "vector", "vectors"],
    ),
    (
        "observe",
        &["tracing", "traces", "signoz", "observability", "telemetry"],
    ),
    (
        "secret",
        &["secret", "secrets", "credentials", "env", "keys"],
    ),
    ("commit", &["commit", "commits"]),
    ("branch", &["branch", "branches"]),
    ("rust", &["rust", "cargo", "rustc", "toolchain"]),
    ("test", &["test", "tests", "testing"]),
    ("database", &["postgres", "postgresql", "database", "db"]),
    ("console", &["console", "dashboard"]),
    ("local", &["ollama", "local", "locally"]),
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn doc(text: &str, kind: &'static str) -> Doc {
    Doc {
        text: text.to_owned(),
        kind,
    }
}

fn query(text: &str, gold: &[usize]) -> Query {
    Query {
        text: text.to_owned(),
        gold: gold.to_vec(),
    }
}

fn limit_set() -> Dataset {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let n = FIRST.len() * LAST.len();
    let likes: Vec<Vec<usize>> = (0..n)
        .map(|_| {
            let mut picked: Vec<usize> = Vec::with_capacity(4);
            while picked.len() < 4 {
                let a = rng.below(ATTRS.len());
                if !picked.contains(&a) {
                    picked.push(a);
                }
            }
            picked
        })
        .collect();
    let docs = likes
        .iter()
        .enumerate()
        .map(|(i, l)| Doc {
            text: format!(
                "{} {} likes {}, {}, {} and {}.",
                FIRST[i % FIRST.len()],
                LAST[i / FIRST.len()],
                ATTRS[l[0]],
                ATTRS[l[1]],
                ATTRS[l[2]],
                ATTRS[l[3]]
            ),
            kind: "fact",
        })
        .collect();
    let who = |want: &[usize]| -> Vec<usize> {
        (0..n)
            .filter(|&i| want.iter().all(|a| likes[i].contains(a)))
            .collect()
    };
    let mut queries: Vec<Query> = (0..40)
        .map(|a| Query {
            text: format!("Who likes {}?", ATTRS[a]),
            gold: who(&[a]),
        })
        .collect();
    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    while seen.len() < 40 {
        let l = &likes[rng.below(n)];
        let (x, y) = (l[rng.below(4)], l[rng.below(4)]);
        if x == y || !seen.insert((x.min(y), x.max(y))) {
            continue;
        }
        queries.push(Query {
            text: format!("Who likes {} and {}?", ATTRS[x], ATTRS[y]),
            gold: who(&[x, y]),
        });
    }
    Dataset {
        name: "limit",
        docs,
        queries,
    }
}

fn paraphrase_set() -> Dataset {
    Dataset {
        name: "paraphrase",
        docs: vec![
            doc(
                "Production services run on Fly.io in Frankfurt.",
                "decision",
            ),
            doc(
                "Release bundle ships as a signed tar.gz artifact on GitHub.",
                "fact",
            ),
            doc(
                "We use Paddle as our Merchant of Record for SaaS checkout and recurring plans.",
                "decision",
            ),
            doc(
                "Product Heroes nostro evento a Milano con ospiti e programma.",
                "fact",
            ),
            doc(
                "Product Heroes posto riservato per il workshop di novembre.",
                "fact",
            ),
            doc(
                "Product Heroes nostro gruppo locale organizza incontri mensili.",
                "fact",
            ),
            doc("Release artifacts ship as tarballs.", "fact"),
        ],
        queries: vec![
            query("Which hosting platform do we ship production to?", &[0]),
            query("Fly.io Frankfurt", &[0]),
            query(
                "who handles our billing, subscriptions, and VAT compliance?",
                &[2],
            ),
            query(
                "chi vende il nostro abbonamento e versa l'IVA al posto nostro",
                &[2],
            ),
            query("Product Heroes workshop di novembre", &[4]),
            query(
                "How do I compress a folder into a tar.gz archive command in bash?",
                &[],
            ),
            query("the doctor said my knee hurts when squatting", &[]),
        ],
    }
}

fn realistic_set() -> Dataset {
    let docs = vec![
        doc(
            "Decision: use pnpm for every JavaScript package in the superaligned repo, never npm or yarn.",
            "decision",
        ),
        doc(
            "Preference: short conventional identifiers like cfg, req, res and ctx over long names.",
            "preference",
        ),
        doc(
            "Preference: no code comments or docstrings unless explicitly requested.",
            "preference",
        ),
        doc(
            "The engine stores memories in PostgreSQL 18; tests read SUPERALIGNED_TEST_DATABASE_URL.",
            "fact",
        ),
        doc(
            "Production deploys go to Fly.io in Frankfurt through the image.yml workflow.",
            "decision",
        ),
        doc(
            "Ollama serves qwen3-embedding:0.6b on port 11434 for local embeddings.",
            "fact",
        ),
        doc(
            "We chose Paddle as merchant of record so it collects VAT on subscriptions.",
            "decision",
        ),
        doc("Coolify hosts the admin console on a Hetzner box.", "fact"),
        doc(
            "Biome formats and lints TypeScript; rustfmt formats Rust.",
            "decision",
        ),
        doc(
            "Release tags are vX.Y.Z and trigger release.yml and image.yml.",
            "fact",
        ),
        doc(
            "Nightly Postgres dumps are uploaded to a Cloudflare R2 bucket.",
            "fact",
        ),
        doc(
            "SigNoz collects OpenTelemetry traces from the worker and the engine.",
            "fact",
        ),
        doc(
            "Never commit .env files, API keys or credentials.",
            "preference",
        ),
        doc(
            "Parallel agents each work in their own git worktree.",
            "decision",
        ),
        doc(
            "The Hermes plugin is published to PyPI by the hermes release workflow.",
            "fact",
        ),
        doc("The OpenClaw plugin shipped version 0.3.3 on npm.", "fact"),
        doc(
            "The Rust toolchain is pinned to 1.98.0 in rust-toolchain.toml.",
            "fact",
        ),
        doc(
            "cargo-deny 0.20.2 checks advisories and licenses in CI.",
            "fact",
        ),
        doc(
            "Commit titles follow type(scope): summary with no body or trailers.",
            "decision",
        ),
        doc(
            "Branch names must look like feat/description or fix/description; the pre-push hook enforces it.",
            "decision",
        ),
        doc(
            "Recall seeds candidates with in-process BM25; embedding vectors are optional.",
            "fact",
        ),
        doc("The MMR diversity lambda defaults to 0.7.", "fact"),
        doc("The recall token budget defaults to 4000 tokens.", "fact"),
        doc(
            "Superlens is the overlay for reviewing live web pages with comments.",
            "fact",
        ),
        doc(
            "The Endurance board tracks tickets and missions for agents.",
            "fact",
        ),
        doc(
            "Prefer functional and procedural code over class-heavy designs.",
            "preference",
        ),
        doc(
            "The shared staging server listens on port 54329; tests must never connect to it.",
            "preference",
        ),
        doc(
            "Embeddings min_cosine defaults to 0.38, or 0.48 for qwen3 models.",
            "fact",
        ),
        doc(
            "DesignKit holds the product mockups and the design system tokens.",
            "fact",
        ),
        doc(
            "The TypeScript SDK is published as @superaligned/sdk.",
            "fact",
        ),
    ];
    let queries = vec![
        query("which package manager do we use for JavaScript?", &[0]),
        query("pnpm", &[0]),
        query("how should variables be named?", &[1]),
        query("should I add comments to the code?", &[2]),
        query("where does production run?", &[4]),
        query("Fly.io", &[4]),
        query("what embedding model runs locally?", &[5, 27]),
        query("who handles payments and sales tax?", &[6]),
        query("Coolify", &[7]),
        query("how do we format typescript code?", &[8]),
        query("where are database backups stored?", &[10]),
        query("which observability tool collects traces?", &[11]),
        query("can I check secrets into git?", &[12]),
        query(
            "how do agents avoid stepping on each other's checkouts?",
            &[13],
        ),
        query("where is the python plugin published?", &[14]),
        query("which rust version do we pin?", &[16]),
        query("commit message format", &[18]),
        query("how should branches be named?", &[19]),
        query("how does recall find candidates?", &[20, 27]),
        query("what is the default recall budget?", &[22]),
        query("Superlens", &[23]),
        query("which port must tests avoid?", &[26]),
        query("what is the cosine threshold for qwen3?", &[27]),
        query("recommend a good pasta recipe", &[]),
        query("what's the weather in Milan tomorrow?", &[]),
    ];
    Dataset {
        name: "realistic",
        docs,
        queries,
    }
}

fn dense_set() -> Dataset {
    let docs = vec![
        doc("The recall token budget defaults to 4000 tokens.", "fact"),
        doc(
            "Recall drops lexical hits below min_relevance 0.42.",
            "fact",
        ),
        doc(
            "Recall walks the graph up to 3 hops with beam width 16.",
            "fact",
        ),
        doc("Recall diversifies results with MMR lambda 0.7.", "fact"),
        doc(
            "Recall excludes memories written in the same session.",
            "fact",
        ),
        doc(
            "Recall reserves part of the budget for playbook channels.",
            "fact",
        ),
        doc(
            "Recall packs transcript source turns into at most half of the budget.",
            "fact",
        ),
        doc(
            "Recall telemetry counts items filtered by budget, workspace and threshold.",
            "fact",
        ),
        doc(
            "The worker injects at most 600 tokens of recalled memories per prompt.",
            "fact",
        ),
        doc(
            "The worker dedups memories already delivered earlier in the session.",
            "fact",
        ),
        doc(
            "The worker curator extracts memories from transcripts after each turn.",
            "fact",
        ),
        doc(
            "The worker runs a recall on every submitted prompt through the hook.",
            "fact",
        ),
        doc(
            "The worker session start hook delivers active playbooks.",
            "fact",
        ),
        doc(
            "The worker reads its BYOK model key from the environment.",
            "fact",
        ),
        doc(
            "Release tags are vX.Y.Z and trigger release.yml and image.yml.",
            "fact",
        ),
        doc(
            "The release prepare script bumps the workspace version and refreshes Cargo.lock.",
            "fact",
        ),
        doc(
            "Release notes are generated with git-cliff from conventional commits.",
            "fact",
        ),
        doc(
            "A release regenerates docs/openapi.json and the SDK contract copies.",
            "fact",
        ),
        doc("Release images are pushed to GHCR by image.yml.", "fact"),
        doc(
            "Tests read SUPERALIGNED_TEST_DATABASE_URL and need PostgreSQL 18.",
            "fact",
        ),
        doc(
            "Tests must never connect to the shared staging server on port 54329.",
            "preference",
        ),
        doc(
            "The recall quality eval is an ignored test run by hand.",
            "fact",
        ),
        doc(
            "Wire tests start the engine server on a random port.",
            "fact",
        ),
        doc("The local engine server listens on port 8787.", "fact"),
        doc(
            "The engine stores memories, edges and events in PostgreSQL.",
            "fact",
        ),
        doc(
            "The engine serves MCP tools and an HTTP API from one binary.",
            "fact",
        ),
        doc(
            "The engine exposes recall, remember, correct and forget as MCP tools.",
            "fact",
        ),
        doc(
            "Playbooks are procedures with ordered steps stored as memories.",
            "fact",
        ),
        doc(
            "Playbook outcomes are reported with report_playbook_outcome.",
            "fact",
        ),
        doc(
            "Duplicate playbooks are created when worker extraction misses an upsert key.",
            "fact",
        ),
        doc(
            "Embeddings min_cosine defaults to 0.38, or 0.48 for qwen3 models.",
            "fact",
        ),
        doc(
            "Ollama serves qwen3-embedding:0.6b on port 11434 for local embeddings.",
            "fact",
        ),
        doc(
            "Branch names must look like feat/description or fix/description.",
            "decision",
        ),
        doc(
            "Commit titles follow type(scope): summary with no body or trailers.",
            "decision",
        ),
        doc(
            "Parallel agents each work in their own git worktree.",
            "decision",
        ),
        doc(
            "Use pnpm for every JavaScript package, never npm or yarn.",
            "decision",
        ),
    ];
    let queries = vec![
        query("what is the default recall token budget?", &[0]),
        query("how deep does recall walk the graph?", &[2]),
        query("which MMR lambda does recall use?", &[3]),
        query("how many tokens does the worker inject per prompt?", &[8]),
        query("which port does the local engine server listen on?", &[23]),
        query("which port must tests never connect to?", &[20]),
        query("how are release notes generated?", &[16]),
        query("where are release images pushed?", &[18]),
        query("why are there duplicate playbooks?", &[29]),
        query("what cosine threshold do qwen3 embeddings use?", &[30]),
        query("how do we cut a release?", &[14, 15, 16, 17, 18]),
        query("what does the worker do?", &[8, 9, 10, 11, 12, 13]),
        query(
            "how does recall filter and pack memories?",
            &[0, 1, 2, 3, 4, 5, 6, 7],
        ),
        query("what do tests need?", &[19, 20, 21, 22]),
        query("recommend a good pasta recipe", &[]),
    ];
    Dataset {
        name: "dense",
        docs,
        queries,
    }
}

const BROAD_WEAK: [&str; 48] = [
    "The python package is published to PyPI from the release workflow",
    "The package index mirror caches wheels for the build farm",
    "Each Debian package carries a signed changelog entry",
    "The package lock is refreshed weekly by the dependency bot",
    "The Homebrew package formula pins the previous tarball checksum",
    "A package rename needs a redirect in the registry metadata",
    "The internal package scope is reserved for platform libraries",
    "The package size budget is enforced in the bundle report",
    "Ana is the engineering manager for the billing team",
    "The password manager holds the shared deploy credentials",
    "The connection manager retries Postgres sockets with backoff",
    "The window manager on the kiosk is configured by Ansible",
    "Bruno replaced Carla as product manager for onboarding",
    "The secrets manager rotates staging tokens every month",
    "The release manager signs off on every hotfix tag",
    "The lease manager expires idle worker claims after fifteen minutes",
    "The free plan allows three graphs per workspace",
    "Lunch is free on Fridays for the whole office",
    "The free tier of the analytics vendor samples events",
    "Contributors get a free license for the profiler",
    "The free trial lasts fourteen days before billing starts",
    "Thursday afternoons are free of meetings for focus work",
    "Feature flags are free for open source projects",
    "The conference ticket was free thanks to the speaker slot",
    "Use two space indentation in YAML files",
    "The office space on the third floor is booked for the offsite",
    "The design space for onboarding is documented in Figma",
    "The vector space uses cosine distance between embeddings",
    "Leave a space after the colon in commit scopes",
    "The co-working space in Milan opens at eight",
    "The parameter space for the ranker sweep has twelve axes",
    "The search space for the planner is pruned by cost",
    "The Mac mini runs the nightly integration builds",
    "The mac keyboard layout swaps the option and command keys",
    "Bianca prefers a mac laptop for design reviews",
    "The mac notarization step needs an Apple developer account",
    "The mac build signs the universal binary with codesign",
    "The mac menu bar app starts on login",
    "The old mac is reserved for Safari regression tests",
    "The mac installer ships as a signed pkg",
    "The disk encryption policy applies to every laptop",
    "The disk quota for shared drives is set per team",
    "The disk benchmark compares NVMe against SATA drives",
    "The disk image for the kiosk is rebuilt every release",
    "A disk alert pages the on-call engineer at ninety percent",
    "The disk layout of the database server uses separate WAL volumes",
    "The disk snapshot job runs before every migration",
    "The disk cache for the CI runner is cleared on toolchain bumps",
];

const BROAD_FILLER: [&str; 12] = [
    "Owners review the change within one working day and leave notes on the ticket.",
    "The runbook links the dashboards, the alert rules and the escalation contacts.",
    "Rollouts go to one region first and widen after an hour without errors.",
    "The weekly sync covers incidents, roadmap changes and hiring updates.",
    "Logs are kept for thirty days and metrics for thirteen months.",
    "Every service exposes a health route that the load balancer polls.",
    "The team writes a short retrospective after each incident.",
    "Interns pair with a mentor for their first two weeks.",
    "The staging environment mirrors production settings except for scale.",
    "Quarterly planning starts with a review of customer requests.",
    "Access to production data needs approval from a second engineer.",
    "Documentation changes ship together with the code they describe.",
];

fn broad_set() -> Dataset {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut docs = vec![
        doc(
            "Always install JavaScript dependencies with pnpm, never npm or yarn.",
            "decision",
        ),
        doc(
            "When the mac runs low on disk, prune docker images and old cargo target dirs.",
            "procedure",
        ),
        doc(
            "Keep at least 8 GB of disk free on the mac before a cargo build.",
            "preference",
        ),
    ];
    for w in BROAD_WEAK {
        let a = BROAD_FILLER[rng.below(BROAD_FILLER.len())];
        let b = BROAD_FILLER[rng.below(BROAD_FILLER.len())];
        let c = BROAD_FILLER[rng.below(BROAD_FILLER.len())];
        let d = BROAD_FILLER[rng.below(BROAD_FILLER.len())];
        docs.push(doc(&format!("{w}. {a} {b} {c} {d}"), "fact"));
    }
    let queries = vec![
        query("what package manager should I use", &[0]),
        query("how do I free disk space on this mac", &[1, 2]),
        query("which package manager do we use?", &[0]),
        query("how much free disk should the mac keep?", &[2, 1]),
    ];
    Dataset {
        name: "broad",
        docs,
        queries,
    }
}

fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '-' || c == ':'))
        .map(|t| t.trim_matches(|c: char| c == '.' || c == '-' || c == ':'))
        .filter(|t| !t.is_empty() && !STOP.contains(t))
        .map(str::to_owned)
        .collect()
}

fn concept(tok: &str) -> &str {
    CONCEPTS
        .iter()
        .find(|(_, words)| words.contains(&tok))
        .map_or(tok, |(c, _)| c)
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn stub_vector(text: &str) -> Vec<f32> {
    let mut v = vec![0.0_f32; STUB_DIMS];
    for t in tokens(text) {
        v[(fnv(concept(&t)) % STUB_DIMS as u64) as usize] += 1.0;
    }
    v
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut na, mut nb) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (x, y) in a.iter().zip(b) {
        dot += f64::from(*x) * f64::from(*y);
        na += f64::from(*x) * f64::from(*x);
        nb += f64::from(*y) * f64::from(*y);
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

async fn embed_docs(e: &Embedder, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
    match e {
        Embedder::Stub => Ok(texts.iter().map(|t| stub_vector(t)).collect()),
        Embedder::Remote(client) => {
            let mut out = Vec::with_capacity(texts.len());
            for chunk in texts.chunks(BATCH) {
                out.extend(client.embed_batch(chunk).await?);
            }
            Ok(out)
        }
    }
}

async fn embed_query(e: &Embedder, text: &str) -> Result<Vec<f32>, String> {
    match e {
        Embedder::Stub => Ok(stub_vector(text)),
        Embedder::Remote(client) => client.embed_query(text).await,
    }
}

fn lanes() -> Vec<Lane> {
    let mut out = vec![Lane {
        label: format!("stub (hashed bag-of-concepts, {STUB_DIMS} dims)"),
        embedder: Embedder::Stub,
        min_cosine: default_min_cosine_for(EmbeddingMode::Openai, "stub"),
    }];
    let remote = |mode: EmbeddingMode, url: &str, model: &str, key: Option<String>| {
        let cfg = EmbeddingsConfig {
            enabled: true,
            mode,
            base_url: Some(url.to_owned()),
            model: model.to_owned(),
            api_key: key,
            timeout_ms: Some(60_000),
            min_cosine: default_min_cosine_for(mode, model),
            ..EmbeddingsConfig::default()
        };
        EmbeddingClient::from_config(&cfg)
            .map(|client| Lane {
                label: format!("{} {model}", mode.as_str()),
                embedder: Embedder::Remote(client),
                min_cosine: cfg.min_cosine,
            })
            .unwrap_or_else(|e| panic!("{e}"))
    };
    match std::env::var("OPENAI_API_KEY") {
        Ok(key) if !key.trim().is_empty() => out.push(remote(
            EmbeddingMode::Openai,
            "https://api.openai.com/v1",
            "text-embedding-3-small",
            Some(key.trim().to_owned()),
        )),
        _ => println!("OPENAI_API_KEY unset: skipping the text-embedding-3-small lane"),
    }
    if let Ok(url) = std::env::var("SUPERALIGNED_EVAL_OLLAMA_URL") {
        let model = std::env::var("SUPERALIGNED_EVAL_OLLAMA_MODEL")
            .unwrap_or_else(|_| DEFAULT_OLLAMA_MODEL.to_owned());
        out.push(remote(EmbeddingMode::Ollama, &url, &model, None));
    }
    out
}

fn vector_hits(
    qv: &[f32],
    dvs: &[Vec<f32>],
    ids: &[String],
    limit: usize,
    floor: f64,
) -> Vec<VectorHit> {
    let mut hits: Vec<VectorHit> = dvs
        .iter()
        .zip(ids)
        .map(|(dv, id)| VectorHit {
            id: id.clone(),
            cosine: cosine(qv, dv),
        })
        .filter(|h| h.cosine >= floor)
        .collect();
    hits.sort_by(|a, b| {
        b.cosine
            .partial_cmp(&a.cosine)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    hits.truncate(limit);
    hits
}

fn fuse_rank_only(lex: &[SearchHit], vec: &[VectorHit]) -> Vec<SearchHit> {
    let mut scores: HashMap<&str, f64> = HashMap::new();
    let ranked = lex
        .iter()
        .map(|h| h.id.as_str())
        .enumerate()
        .chain(vec.iter().map(|h| h.id.as_str()).enumerate());
    for (i, id) in ranked {
        *scores.entry(id).or_insert(0.0) += 1.0 / (RRF_K + (i + 1) as f64);
    }
    let mut out: Vec<SearchHit> = scores
        .into_iter()
        .map(|(id, s)| SearchHit::new(id, s))
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn rrf_seed(seed: &SeedOutcome, vec: &[VectorHit], min_cos: f64) -> SeedOutcome {
    let lex_floor = min_cos * 0.78;
    let lex: Vec<SearchHit> = seed
        .lexical
        .iter()
        .filter(|h| h.relevance.is_none_or(|r| r >= DEFAULT_MIN_RELEVANCE))
        .filter(|h| {
            seed.lexical_cosines
                .get(&h.id)
                .is_none_or(|&c| c >= lex_floor)
        })
        .cloned()
        .collect();
    SeedOutcome {
        lexical: fuse_rank_only(&lex, vec),
        vector: Vec::new(),
        lexical_cosines: HashMap::new(),
        entity_vector: Vec::new(),
        min_cosine: 0.0,
        vector_used: false,
        vector_degraded: false,
        dropped: seed.dropped.clone(),
        as_of_ms: seed.as_of_ms,
    }
}

fn recall_at(got: &[usize], gold: &HashSet<usize>, k: usize) -> f64 {
    let hit = got.iter().take(k).filter(|i| gold.contains(i)).count();
    hit as f64 / gold.len() as f64
}

fn ndcg10(got: &[usize], gold: &HashSet<usize>) -> f64 {
    let dcg: f64 = got
        .iter()
        .take(10)
        .enumerate()
        .filter(|(_, i)| gold.contains(i))
        .map(|(r, _)| 1.0 / ((r + 2) as f64).log2())
        .sum();
    let ideal: f64 = (0..gold.len().min(10))
        .map(|r| 1.0 / ((r + 2) as f64).log2())
        .sum();
    dcg / ideal
}

fn doc_id(i: usize) -> String {
    format!("mem-{i:08x}")
}

struct Report {
    tallies: Vec<Tally>,
    parity_diff: usize,
    queries: usize,
}

async fn run(ds: &Dataset, lane: &Lane) -> Report {
    let dir = temp_dir("recall-eval-");
    let storage = dir.storage();
    let ids: Vec<String> = (0..ds.docs.len()).map(doc_id).collect();
    for (d, id) in ds.docs.iter().zip(&ids) {
        let mut fm = MemoryFrontmatter::new(id.clone(), d.kind, AT, AT, "eval", NS);
        fm.set("status", "active");
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: d.text.clone(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let texts: Vec<String> = ds.docs.iter().map(|d| d.text.clone()).collect();
    let dvs = embed_docs(&lane.embedder, &texts)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", lane.label));
    let mut qvs: Vec<Vec<f32>> = Vec::with_capacity(ds.queries.len());
    for q in &ds.queries {
        qvs.push(
            embed_query(&lane.embedder, &q.text)
                .await
                .unwrap_or_else(|e| panic!("{}: {e}", lane.label)),
        );
    }
    let snap = snapshot(&storage, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let aliases = read_alias_table(&storage, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let index: HashMap<&str, usize> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();

    let vocab = vocab();
    let mut store = GraphStore::new(&snap, Some(aliases.clone()), &vocab);
    let view = store.view(NS);
    let scope = ScopeIndex::from_corpus(&snap, NS, Some(&view), Some(&aliases));
    let settings = recall_settings(&RecallOverrides::default());
    let mut search = ArmedSearch::new(&snap);
    let mut deps = RankDeps {
        source: &snap,
        search: &mut search,
        now_ms: NOW_MS,
        graph: Some(&view),
        aliases: Some(&aliases),
        scope_index: Some(&scope),
    };
    let width = seed_width(None, BUDGET_TOKENS);
    let min_cos = lane.min_cosine;
    let mut tallies: Vec<Tally> = ARMS.iter().map(|_| Tally::default()).collect();
    let mut parity_diff = 0;

    for (q, qv) in ds.queries.iter().zip(&qvs) {
        let req = RankRequest {
            prompt: q.text.clone(),
            namespace: NS.to_owned(),
            as_of_ms: None,
            width,
            depth: mmr_depth(None, BUDGET_TOKENS),
            include_derived: false,
            include_archived: false,
            filter_candidates: true,
            suppress_contradictions: true,
            workspace: None,
            strict_workspace: settings.strict_workspace,
            min_relevance: settings.min_relevance,
            principal: None,
            saved_turns: superaligned_engine::core::rank::SavedTurns::Keep,
            graph: Some(graph_options_of(&settings, None)),
            weights: weights(settings.mmr_lambda, None),
        };
        let seed_started = Instant::now();
        let seed = seed_stage(&mut deps, &req).unwrap_or_else(|e| panic!("{e}"));
        let seed_ms = seed_started.elapsed().as_secs_f64() * 1000.0;
        let vec = vector_hits(qv, &dvs, &ids, (width.max(1) as usize) * 2, min_cos);
        let mut hybrid = seed.clone();
        hybrid.vector = vec.clone();
        hybrid.lexical_cosines = seed
            .lexical
            .iter()
            .filter_map(|h| {
                index
                    .get(h.id.as_str())
                    .map(|&i| (h.id.clone(), cosine(qv, &dvs[i])))
            })
            .collect();
        hybrid.min_cosine = min_cos;
        hybrid.vector_used = true;
        let vector_only = SeedOutcome {
            lexical: Vec::new(),
            lexical_cosines: HashMap::new(),
            ..hybrid.clone()
        };
        let rrf = rrf_seed(&hybrid, &vec, min_cos);
        let empty = SeedOutcome {
            vector: Vec::new(),
            lexical_cosines: HashMap::new(),
            min_cosine: min_cos,
            vector_used: true,
            ..seed.clone()
        };
        let order = |s: SeedOutcome| -> (Vec<usize>, f64) {
            let t0 = Instant::now();
            let picked = rank_seeded(&deps, &req, s)
                .picked
                .iter()
                .filter_map(|r| {
                    r.file
                        .frontmatter
                        .id()
                        .and_then(|id| index.get(id).copied())
                })
                .collect();
            (picked, t0.elapsed().as_secs_f64() * 1000.0)
        };
        let arm_runs: Vec<(Vec<usize>, f64)> = vec![
            order(seed.clone()),
            order(vector_only),
            order(hybrid),
            order(rrf),
        ];
        if order(empty).0 != arm_runs[0].0 {
            parity_diff += 1;
        }
        let gold: HashSet<usize> = q.gold.iter().copied().collect();
        let bm25_top: HashSet<usize> = arm_runs[0]
            .0
            .iter()
            .take(10)
            .filter(|i| gold.contains(i))
            .copied()
            .collect();
        for (t, (got, rank_ms)) in tallies.iter_mut().zip(&arm_runs) {
            t.toks.push(packed_tokens(got, &ds.docs));
            t.lat_ms.push(seed_ms + *rank_ms);
            if gold.is_empty() {
                t.trap_q += 1;
                t.trapped += usize::from(!got.is_empty());
                continue;
            }
            t.gold_q += 1;
            t.r5 += recall_at(got, &gold, 5);
            t.r10 += recall_at(got, &gold, 10);
            t.r20 += recall_at(got, &gold, 20);
            t.ndcg += ndcg10(got, &gold);
            if !bm25_top.is_empty() {
                t.disp_q += 1;
                let top: Vec<usize> = got.iter().take(10).copied().collect();
                let lost = bm25_top.iter().any(|i| !top.contains(i));
                let intruder = top.iter().any(|i| !gold.contains(i));
                t.displaced += usize::from(lost && intruder);
            }
        }
    }
    Report {
        tallies,
        parity_diff,
        queries: ds.queries.len(),
    }
}

fn packed_tokens(got: &[usize], docs: &[Doc]) -> usize {
    let mut used = 0;
    for &i in got {
        let n = docs[i].text.chars().count().div_ceil(4);
        if used + n > BUDGET_TOKENS as usize {
            break;
        }
        used += n;
    }
    used
}

fn median(xs: &[usize]) -> usize {
    let mut v = xs.to_vec();
    v.sort_unstable();
    v.get(v.len() / 2).copied().unwrap_or(0)
}

fn percentile_f64(xs: &[f64], p: f64) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    let mut v = xs.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((p * v.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(v.len() - 1);
    v[idx]
}

fn ratio(n: usize, d: usize) -> String {
    if d == 0 {
        return "-".to_owned();
    }
    format!("{:.2}", n as f64 / d as f64)
}

fn mean(x: f64, d: usize) -> String {
    if d == 0 {
        return "-".to_owned();
    }
    format!("{:.3}", x / d as f64)
}

#[tokio::test]
#[ignore = "retrieval-quality eval: needs SUPERALIGNED_TEST_DATABASE_URL, run by hand"]
async fn recall_quality_eval() {
    let sets = [
        limit_set(),
        paraphrase_set(),
        realistic_set(),
        dense_set(),
        broad_set(),
    ];
    for lane in lanes() {
        let started = Instant::now();
        println!(
            "\nembedder: {} | min_cosine {:.2} | min_relevance {:.2}",
            lane.label, lane.min_cosine, DEFAULT_MIN_RELEVANCE
        );
        println!(
            "{:<11} {:<7} {:>4} {:>6} {:>6} {:>6} {:>7} {:>6} {:>6} {:>6} {:>7} {:>7}",
            "dataset",
            "arm",
            "q",
            "r@5",
            "r@10",
            "r@20",
            "ndcg10",
            "disp",
            "trap",
            "tok50",
            "p50ms",
            "p95ms"
        );
        let mut parity: Vec<String> = Vec::new();
        let mut diff = 0;
        let mut lane_bm25_ms: Vec<f64> = Vec::new();
        let mut lane_hybrid_ms: Vec<f64> = Vec::new();
        for ds in &sets {
            let rep = run(ds, &lane).await;
            lane_bm25_ms.extend_from_slice(&rep.tallies[0].lat_ms);
            lane_hybrid_ms.extend_from_slice(&rep.tallies[2].lat_ms);
            for (arm, t) in ARMS.iter().zip(&rep.tallies) {
                println!(
                    "{:<11} {:<7} {:>4} {:>6} {:>6} {:>6} {:>7} {:>6} {:>6} {:>6} {:>7.2} {:>7.2}",
                    ds.name,
                    arm.name(),
                    t.gold_q,
                    mean(t.r5, t.gold_q),
                    mean(t.r10, t.gold_q),
                    mean(t.r20, t.gold_q),
                    mean(t.ndcg, t.gold_q),
                    ratio(t.displaced, t.disp_q),
                    ratio(t.trapped, t.trap_q),
                    median(&t.toks),
                    percentile_f64(&t.lat_ms, 0.50),
                    percentile_f64(&t.lat_ms, 0.95),
                );
            }
            diff += rep.parity_diff;
            parity.push(format!(
                "{}: {}/{} differ",
                ds.name, rep.parity_diff, rep.queries
            ));
        }
        let bm25_p50 = percentile_f64(&lane_bm25_ms, 0.50);
        let bm25_p95 = percentile_f64(&lane_bm25_ms, 0.95);
        let hybrid_p50 = percentile_f64(&lane_hybrid_ms, 0.50);
        let hybrid_p95 = percentile_f64(&lane_hybrid_ms, 0.95);
        println!(
            "recall latency (seed+rank): bm25 p50 {bm25_p50:.2}ms p95 {bm25_p95:.2}ms | hybrid p50 {hybrid_p50:.2}ms p95 {hybrid_p95:.2}ms (n={})",
            lane_hybrid_ms.len()
        );
        assert!(
            bm25_p95 < 5_000.0 && hybrid_p95 < 5_000.0,
            "lane {} seed+rank p95 exceeded 5s sanity guard: bm25={bm25_p95:.2}ms hybrid={hybrid_p95:.2}ms",
            lane.label
        );
        println!(
            "empty-vector parity (hybrid with no vector over the floor vs bm25): {} -> {}",
            parity.join(", "),
            if diff > 0 {
                "XFAIL, known on main, fixed on feat/pgvector-hnsw"
            } else {
                "PASS"
            }
        );
        println!("elapsed {:.1}s", started.elapsed().as_secs_f64());
    }
}

struct ScopedDoc {
    text: &'static str,
    kind: &'static str,
    workspace: &'static str,
    about: Option<&'static str>,
}

struct ReachQuery {
    text: &'static str,
    gold: &'static [usize],
    excluded: &'static [usize],
}

const REACH_TARGET: &str = "superaligned";

const REACH_DOCS: [ScopedDoc; 7] = [
    ScopedDoc {
        text: "Always install javascript dependencies with pnpm, never with npm or yarn.",
        kind: "preference",
        workspace: "scratch",
        about: None,
    },
    ScopedDoc {
        text: "Correction: the release branch is cut on Tuesdays, not on Fridays.",
        kind: "correction",
        workspace: "rhighs",
        about: None,
    },
    ScopedDoc {
        text: "Keep pull requests small and reviewable instead of batching unrelated changes.",
        kind: "principle",
        workspace: "scratch",
        about: None,
    },
    ScopedDoc {
        text: "Hook recall keeps strict workspace scoping enabled by default.",
        kind: "decision",
        workspace: "scratch",
        about: Some("project:superaligned"),
    },
    ScopedDoc {
        text: "The prototype webhook receiver listens on port 4123.",
        kind: "fact",
        workspace: "scratch",
        about: None,
    },
    ScopedDoc {
        text: "Orbit telemetry exports traces through the otlp collector sidecar.",
        kind: "decision",
        workspace: "scratch",
        about: Some("project:orbit"),
    },
    ScopedDoc {
        text: "The memory server listens on port 8787 for MCP traffic.",
        kind: "fact",
        workspace: "superaligned",
        about: None,
    },
];

const REACH_QUERIES: [ReachQuery; 6] = [
    ReachQuery {
        text: "which tool installs javascript dependencies pnpm npm yarn",
        gold: &[0],
        excluded: &[],
    },
    ReachQuery {
        text: "what day is the release branch cut",
        gold: &[1],
        excluded: &[],
    },
    ReachQuery {
        text: "small reviewable pull requests",
        gold: &[2],
        excluded: &[],
    },
    ReachQuery {
        text: "strict workspace scoping default for hook recall",
        gold: &[3],
        excluded: &[],
    },
    ReachQuery {
        text: "webhook receiver port",
        gold: &[],
        excluded: &[4],
    },
    ReachQuery {
        text: "otlp collector sidecar traces telemetry",
        gold: &[],
        excluded: &[5],
    },
];

async fn reach(strict: bool) -> Vec<HashSet<usize>> {
    let dir = temp_dir("recall-reach-");
    let storage = dir.storage();
    let ids: Vec<String> = (0..REACH_DOCS.len()).map(doc_id).collect();
    for (d, id) in REACH_DOCS.iter().zip(&ids) {
        let mut fm = MemoryFrontmatter::new(id.clone(), d.kind, AT, AT, "eval", NS);
        fm.set("status", "active");
        fm.set("workspace", d.workspace);
        if let Some(about) = d.about {
            fm.set("entityRef", about);
        }
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: d.text.to_owned(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let snap = snapshot(&storage, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let aliases = read_alias_table(&storage, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let index: HashMap<&str, usize> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let vocab = vocab();
    let mut store = GraphStore::new(&snap, Some(aliases.clone()), &vocab);
    let view = store.view(NS);
    let scope = ScopeIndex::from_corpus(&snap, NS, Some(&view), Some(&aliases));
    let settings = recall_settings(&RecallOverrides::default());
    let mut search = ArmedSearch::new(&snap);
    let mut deps = RankDeps {
        source: &snap,
        search: &mut search,
        now_ms: NOW_MS,
        graph: Some(&view),
        aliases: Some(&aliases),
        scope_index: Some(&scope),
    };
    let mut out = Vec::with_capacity(REACH_QUERIES.len());
    for q in &REACH_QUERIES {
        let req = RankRequest {
            prompt: q.text.to_owned(),
            namespace: NS.to_owned(),
            as_of_ms: None,
            width: seed_width(None, BUDGET_TOKENS),
            depth: mmr_depth(None, BUDGET_TOKENS),
            include_derived: false,
            include_archived: false,
            filter_candidates: true,
            suppress_contradictions: true,
            workspace: Some(REACH_TARGET.to_owned()),
            strict_workspace: strict,
            min_relevance: settings.min_relevance,
            principal: None,
            saved_turns: superaligned_engine::core::rank::SavedTurns::Keep,
            graph: Some(graph_options_of(&settings, None)),
            weights: weights(settings.mmr_lambda, None),
        };
        let seed = seed_stage(&mut deps, &req).unwrap_or_else(|e| panic!("{e}"));
        out.push(
            rank_seeded(&deps, &req, seed)
                .picked
                .iter()
                .filter_map(|r| {
                    r.file
                        .frontmatter
                        .id()
                        .and_then(|id| index.get(id).copied())
                })
                .collect(),
        );
    }
    out
}

fn reached(got: &[HashSet<usize>], pick: fn(&ReachQuery) -> &'static [usize]) -> usize {
    REACH_QUERIES
        .iter()
        .zip(got)
        .map(|(q, g)| pick(q).iter().filter(|i| g.contains(i)).count())
        .sum()
}

#[tokio::test]
async fn scoped_reach_matches_unscoped_for_user_level_kinds_and_project_decisions() {
    let scoped = reach(true).await;
    let unscoped = reach(false).await;
    let gold: usize = REACH_QUERIES.iter().map(|q| q.gold.len()).sum();
    let off: usize = REACH_QUERIES.iter().map(|q| q.excluded.len()).sum();
    let (sg, ug) = (reached(&scoped, |q| q.gold), reached(&unscoped, |q| q.gold));
    let (sx, ux) = (
        reached(&scoped, |q| q.excluded),
        reached(&unscoped, |q| q.excluded),
    );
    println!(
        "workspace {REACH_TARGET} reach: scoped {sg}/{gold} unscoped {ug}/{gold} | off-workspace: scoped {sx}/{off} unscoped {ux}/{off}"
    );
    assert_eq!(ug, gold, "unscoped recall must reach every gold memory");
    assert_eq!(sg, ug, "scoped reach must equal unscoped reach");
    assert_eq!(
        ux, off,
        "unscoped recall must reach the off-workspace memories"
    );
    assert_eq!(sx, 0, "strict scoping must exclude off-workspace memories");
}

const NARROW_QUERY: &str = "which rust toolchain does superaligned pin";

const NARROW_DOCS: [&str; 5] = [
    "Superaligned pin: rust toolchain 1.98.0 via rust-toolchain.toml so every laptop, runner and docker image builds identical binaries.",
    "Cargo builds superaligned crates in release mode on CI runners nightly.",
    "Superaligned rustc warnings fail the nightly lint job on main today.",
    "The superaligned cargo workspace holds four crates and two plugins now.",
    "Weekly standup notes about frontend CSS spacing.",
];

#[tokio::test]
async fn stub_vector_narrow_query_cuts_the_near_floor_tail() {
    let dir = temp_dir("recall-narrow-");
    let storage = dir.storage();
    let ids: Vec<String> = (0..NARROW_DOCS.len()).map(doc_id).collect();
    for (text, id) in NARROW_DOCS.iter().zip(&ids) {
        let mut fm = MemoryFrontmatter::new(id.clone(), "fact", AT, AT, "eval", NS);
        fm.set("status", "active");
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: (*text).to_owned(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let snap = snapshot(&storage, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let aliases = read_alias_table(&storage, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let vocab = vocab();
    let mut store = GraphStore::new(&snap, Some(aliases.clone()), &vocab);
    let view = store.view(NS);
    let scope = ScopeIndex::from_corpus(&snap, NS, Some(&view), Some(&aliases));
    let settings = recall_settings(&RecallOverrides::default());
    let mut search = ArmedSearch::new(&snap);
    let mut deps = RankDeps {
        source: &snap,
        search: &mut search,
        now_ms: NOW_MS,
        graph: Some(&view),
        aliases: Some(&aliases),
        scope_index: Some(&scope),
    };
    let min_cos = default_min_cosine_for(EmbeddingMode::Openai, "stub");
    let qv = stub_vector(NARROW_QUERY);
    let dvs: Vec<Vec<f32>> = NARROW_DOCS.iter().map(|t| stub_vector(t)).collect();
    let vec = vector_hits(&qv, &dvs, &ids, 20, min_cos);
    assert_eq!(vec.len(), 4, "the tail must clear min_cosine: {vec:?}");
    let req = RankRequest {
        prompt: NARROW_QUERY.to_owned(),
        namespace: NS.to_owned(),
        as_of_ms: None,
        width: seed_width(None, BUDGET_TOKENS),
        depth: mmr_depth(None, BUDGET_TOKENS),
        include_derived: false,
        include_archived: false,
        filter_candidates: true,
        suppress_contradictions: true,
        workspace: None,
        strict_workspace: settings.strict_workspace,
        min_relevance: settings.min_relevance,
        principal: None,
        saved_turns: superaligned_engine::core::rank::SavedTurns::Keep,
        graph: Some(graph_options_of(&settings, None)),
        weights: weights(settings.mmr_lambda, None),
    };
    let seed = seed_stage(&mut deps, &req).unwrap_or_else(|e| panic!("{e}"));
    let vector_only = SeedOutcome {
        lexical: Vec::new(),
        vector: vec.clone(),
        lexical_cosines: HashMap::new(),
        min_cosine: min_cos,
        vector_used: true,
        ..seed.clone()
    };
    let hybrid = SeedOutcome {
        vector: vec,
        min_cosine: min_cos,
        vector_used: true,
        ..seed
    };
    let picked = |s: SeedOutcome| -> Vec<String> {
        rank_seeded(&deps, &req, s)
            .picked
            .iter()
            .filter_map(|r| r.file.frontmatter.id().map(str::to_owned))
            .collect()
    };
    assert_eq!(picked(vector_only), [ids[0].clone()]);
    assert_eq!(picked(hybrid).first(), Some(&ids[0]));
}

#[test]
fn metrics_and_stub_embedder_behave() {
    let gold: HashSet<usize> = [1, 2].into_iter().collect();
    assert!((recall_at(&[1, 9, 2], &gold, 2) - 0.5).abs() < 1e-9);
    assert!((ndcg10(&[1, 2], &gold) - 1.0).abs() < 1e-9);
    assert!(ndcg10(&[9, 1, 2], &gold) < 1.0);
    let fly = stub_vector("Production services run on Fly.io in Frankfurt.");
    let para = stub_vector("Which hosting platform do we ship production to?");
    let trap = stub_vector("the doctor said my knee hurts when squatting");
    assert!(cosine(&fly, &para) > 0.6);
    assert!(cosine(&fly, &trap) < 0.2);
    let lex = vec![SearchHit::new("a", 9.0), SearchHit::new("b", 1.0)];
    let vec = vec![VectorHit {
        id: "b".to_owned(),
        cosine: 0.9,
    }];
    let fused = fuse_rank_only(&lex, &vec);
    assert_eq!(fused[0].id, "b");
    assert!((percentile_f64(&[40.0, 10.0, 30.0, 20.0], 0.50) - 20.0).abs() < 1e-9);
    assert!((percentile_f64(&[40.0, 10.0, 30.0, 20.0], 0.95) - 40.0).abs() < 1e-9);
    assert!((percentile_f64(&[], 0.50) - 0.0).abs() < 1e-9);
}

#[tokio::test]
async fn expired_one_off_task_instructions_are_absent_while_durable_merge_preference_remains() {
    use superaligned_engine::core::temporal::parse_instant;
    use superaligned_engine::core::write_envelope::{
        EnvelopeContext, MemoryWriteInput, compose_memory_envelope_in, sealed_to_memory_write,
    };

    let dir = temp_dir("recall-task-ttl-");
    let storage = dir.storage();
    let vocab = vocab();
    let ctx = EnvelopeContext {
        now: AT.to_owned(),
        session_key: "sess-release".to_owned(),
    };

    let one_offs = [
        (
            "mem-task-1",
            "After CI passes, merge Acme PRs #24 and #26, then cut a release.",
            "task:pr#24",
        ),
        (
            "mem-task-2",
            "After PR #84 merges, release v0.6.14.",
            "task:pr#84",
        ),
        (
            "mem-task-3",
            "Push all changes to main and reinstall.",
            "task:session-release",
        ),
        ("mem-task-4", "Merge ORB-785 PR.", "task:orb-785"),
    ];

    for (id, text, tag) in one_offs {
        let sealed = compose_memory_envelope_in(
            &MemoryWriteInput {
                id: Some(id.to_owned()),
                content: text.to_owned(),
                category: "fact".to_owned(),
                source: "eval".to_owned(),
                namespace: NS.to_owned(),
                scope: Some("task".to_owned()),
                tags: Some(vec![tag.to_owned()]),
                ..MemoryWriteInput::default()
            },
            &ctx,
            &vocab,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            sealed.frontmatter.invalid_at(),
            Some("2026-06-04T00:00:00.000Z")
        );
        storage
            .write_memory(sealed_to_memory_write(&sealed))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    let durable_id = "mem-durable-merge";
    let durable = compose_memory_envelope_in(
        &MemoryWriteInput {
            id: Some(durable_id.to_owned()),
            content:
                "The user wants to merge completed PR work to main and push the release branch."
                    .to_owned(),
            category: "preference".to_owned(),
            source: "eval".to_owned(),
            namespace: NS.to_owned(),
            scope: Some("user".to_owned()),
            ..MemoryWriteInput::default()
        },
        &ctx,
        &vocab,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(durable.frontmatter.invalid_at(), None);
    storage
        .write_memory(sealed_to_memory_write(&durable))
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let snap = snapshot(&storage, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let aliases = read_alias_table(&storage, NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut store = GraphStore::new(&snap, Some(aliases.clone()), &vocab);
    let view = store.view(NS);
    let scope = ScopeIndex::from_corpus(&snap, NS, Some(&view), Some(&aliases));
    let settings = recall_settings(&RecallOverrides::default());
    let mut search = ArmedSearch::new(&snap);
    let mut deps = RankDeps {
        source: &snap,
        search: &mut search,
        now_ms: NOW_MS,
        graph: Some(&view),
        aliases: Some(&aliases),
        scope_index: Some(&scope),
    };

    let req = RankRequest {
        prompt: "merge the PR and push the release branch".to_owned(),
        namespace: NS.to_owned(),
        as_of_ms: None,
        width: seed_width(None, BUDGET_TOKENS),
        depth: mmr_depth(None, BUDGET_TOKENS),
        include_derived: false,
        include_archived: false,
        filter_candidates: true,
        suppress_contradictions: true,
        workspace: None,
        strict_workspace: settings.strict_workspace,
        min_relevance: settings.min_relevance,
        principal: None,
        saved_turns: superaligned_engine::core::rank::SavedTurns::Keep,
        graph: Some(graph_options_of(&settings, None)),
        weights: weights(settings.mmr_lambda, None),
    };
    let seed = seed_stage(&mut deps, &req).unwrap_or_else(|e| panic!("{e}"));
    let picked: Vec<String> = rank_seeded(&deps, &req, seed)
        .picked
        .iter()
        .filter_map(|r| r.file.frontmatter.id().map(str::to_owned))
        .collect();

    for (id, _, _) in one_offs {
        assert!(
            !picked.iter().any(|got| got == id),
            "expired one-off {id} must be absent past TTL: {picked:?}"
        );
    }
    assert!(
        picked.iter().any(|got| got == durable_id),
        "durable merge preference must be present: {picked:?}"
    );

    let unfloored_req = RankRequest {
        min_relevance: 0.0,
        ..req.clone()
    };
    let unfloored_seed = seed_stage(&mut deps, &unfloored_req).unwrap_or_else(|e| panic!("{e}"));
    let unfloored_picked: Vec<String> = rank_seeded(&deps, &unfloored_req, unfloored_seed)
        .picked
        .iter()
        .filter_map(|r| r.file.frontmatter.id().map(str::to_owned))
        .collect();
    for (id, _, _) in one_offs {
        assert!(
            !unfloored_picked.iter().any(|got| got == id),
            "expired one-off {id} must be absent past TTL even at zero min_relevance: {unfloored_picked:?}"
        );
    }
    assert!(
        unfloored_picked.iter().any(|got| got == durable_id),
        "durable merge preference must be present: {unfloored_picked:?}"
    );

    let inside_ttl_ms =
        parse_instant("2026-06-02T00:00:00.000Z").unwrap_or_else(|| panic!("invalid test instant"));
    let live_req = RankRequest {
        as_of_ms: Some(inside_ttl_ms),
        min_relevance: 0.0,
        ..req
    };
    let live_seed = seed_stage(&mut deps, &live_req).unwrap_or_else(|e| panic!("{e}"));
    let live_picked: Vec<String> = rank_seeded(&deps, &live_req, live_seed)
        .picked
        .iter()
        .filter_map(|r| r.file.frontmatter.id().map(str::to_owned))
        .collect();
    for (id, _, _) in one_offs {
        assert!(
            live_picked.iter().any(|got| got == id),
            "in-TTL query should recall {id} before expiry: {live_picked:?}"
        );
    }
}
