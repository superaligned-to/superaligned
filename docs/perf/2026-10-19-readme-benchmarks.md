# README benchmarks, 2026-10-19

Measured numbers behind the README's "fast, deterministic memory graph" line. Result: startup and idle memory are clearly better on the Rust engine. Recall latency is at parity with the Node engine, not better, and rises with corpus size. Determinism failed for Rust at 1,000 memories (one of 3 queries) in the original run; the cause was found and fixed (see Determinism).

Regenerate everything: `scripts/bench-readme.sh` (builds, generates corpora, runs both engines, prints the tables below, writes `docs/internal/perf/readme-bench-raw.json`). Env knobs: `BENCH_SIZES` (default `1000,10000`), `BENCH_ROUNDS` (3), `BENCH_COUNT` (500), `BENCH_WARMUP` (200), `BENCH_STARTS` (10), `BENCH_REPEAT` (100), `SKIP_BUILD=1`. Exact invocation for this run:

```
export CARGO_TARGET_DIR=/Users/rhighs/.cache/nevermem-target CARGO_INCREMENTAL=0
SKIP_BUILD=1 scripts/bench-readme.sh
```

## Host

Apple M4, 10 cores, 16 GiB, macOS 26.5.2 (arm64), rustc 1.98.0, Node v22.22.0. Measured at commit `4c5c6284e5e16caf99a34666e915d0748cd60a4f` (branch `exec/readme-bench`, clean tree; later commits add only this document and the raw JSON). The machine was not idle: other agents were compiling and running tools during the runs. That is the likely source of the wide max and p99 values and of the one noisy Node round at 10,000. Treat tails as indicative.

## Method

- Corpus: `nevermem-bench workload --seed 20261019 --memories N --namespaces 5 --queries 1000 --graph 1 --queries-out FILE`. Synthetic text only. Every record has an `entityRef` (one entity per 20 records, shared across namespaces) and every third record a `supports` link to the previous record of its namespace, so graph traversal runs. One in nine records is superseded. Two of the five namespaces are private tier; queries target the shared ones (the private namespace is not in the server config).
- Server: filesystem storage in a temp dir, `embeddingDriver: none`, graph on, loopback, no provider or LLM calls, tokenless local mode. Same data directory and config for both engines, each started fresh per measurement. Rust: `target/release/nevermem serve`. Node: `node apps/server/bin/nevermem.mjs serve` on the TypeScript sources (no built `dist/`).
- Recall latency: `nevermem-bench recall` posts `POST /v1/recall {"prompt","namespace"}` from the generated query set (cycled), 200 warm-up requests discarded, then 500 timed requests, sequential (concurrency 1). Two modes: `keepalive` (one reused connection) and `fresh_conn` (new TCP connection per request, closer to a spawned hook). 3 rounds per engine, alternating engine order between rounds; each table cell is the median across rounds of that round's percentile, with the round range in brackets. Percentiles are nearest-rank. Response bodies were about 3.6 KB.
- Startup: wall time from process spawn to the first `GET /healthz` 200, polled every 5 ms, 10 runs per engine alternating. Idle RSS: `ps -o rss` one second after healthy. RSS after load: after the 1,000 timed requests of one round.
- Determinism: for 3 queries (first, middle, last of the set), 100 identical recall requests against one server, SHA-256 of each body; then restart the server on the same directory and compare the hash of one more request to the earlier last-request hash.

## Results

### Recall latency, ms (median of 3 rounds; range in brackets)

| Corpus | Engine | Mode | p50 | p95 | p99 | max |
|---|---|---|---|---|---|---|
| 1,000 | Rust | keepalive | 11.83 (10.89-11.87) | 31.15 (25.71-32.74) | 38.61 (33.59-40.38) | 67.31 (43.84-121.94) |
| 1,000 | Node | keepalive | 10.20 (9.87-10.25) | 32.06 (26.99-32.53) | 40.13 (33.91-52.63) | 53.65 (38.87-60.59) |
| 1,000 | Rust | fresh conn | 11.68 (10.95-11.84) | 30.18 (13.40-32.20) | 39.91 (20.31-39.95) | 59.24 (52.14-96.48) |
| 1,000 | Node | fresh conn | 10.83 (10.29-14.27) | 28.36 (27.25-34.02) | 40.29 (37.85-46.57) | 52.05 (41.33-67.14) |
| 10,000 | Rust | keepalive | 33.59 (32.83-34.61) | 63.69 (58.11-64.34) | 72.53 (70.20-76.57) | 101.43 (75.73-112.74) |
| 10,000 | Node | keepalive | 30.55 (12.56-50.52) | 72.28 (15.01-147.07) | 121.79 (40.94-246.30) | 165.95 (57.38-698.92) |
| 10,000 | Rust | fresh conn | 33.85 (32.73-35.79) | 60.34 (59.16-63.26) | 73.91 (72.91-96.32) | 134.80 (106.67-141.62) |
| 10,000 | Node | fresh conn | 28.44 (12.71-29.88) | 60.52 (15.60-67.35) | 158.69 (20.87-162.67) | 263.45 (92.03-327.13) |

Reading: no latency win for Rust. Median recall is about 10-12 ms at 1,000 memories and about 30-34 ms at 10,000 for both engines; Node's p50 is 1-3 ms lower in most cells. Node's 10,000 rounds are very unstable (p50 from 12.6 to 50.5 ms across rounds), so no ordering between the engines at 10,000 is supported. Within a run the p95 is 2-3 times the p50 for both engines; the cause was not investigated (recall appends to a per-namespace journal file and a background janitor runs, both observed, neither isolated).

### Startup and memory

| Corpus | Engine | Startup to /healthz, median (min-max, n=10) | Idle RSS median | RSS after 1,000 recalls |
|---|---|---|---|---|
| 1,000 | Rust | 9 ms (8-55) | 13.3 MB | 109.8 MB |
| 1,000 | Node | 193 ms (157-304) | 122.2 MB | 222.7 MB |
| 10,000 | Rust | 8 ms (8-8) | 13.2 MB | 134.4 MB |
| 10,000 | Node | 166 ms (157-360) | 122.6 MB | 313.2 MB |

Rust is about 20 times faster to healthy and idles at about a tenth of the memory. Startup is flat across corpus size for both engines, which suggests the corpus is read lazily on first use rather than at startup (not verified). Under recall load Rust's RSS grew roughly 8-10 times from idle (13 MB to 110-134 MB) and stays below Node's 223-313 MB.

### Determinism (3 queries x 100 requests per cell)

| Corpus | Engine | 100 identical bodies | Identical across restart |
|---|---|---|---|
| 1,000 | Rust | FAIL: 2 of 3 queries gave 1 distinct body; the third gave 3 distinct bodies in 100 requests (its first response also differed from the second) | pass |
| 1,000 | Node | pass | pass |
| 10,000 | Rust | pass | pass |
| 10,000 | Node | pass | pass |

The table above is the original run at `4c5c628`, before the fix below. The Rust failure was real: recall ranked on `accessCount` (weight 0.2, saturating at 10 reads), and every recall increments `accessCount` on each memory it returns. Each recall therefore changed the store the next recall ranked on, so near-tied memories swapped places over the first ten or so recalls of a query (the Related entities order follows seed order, so cards moved with them). A query only looked stable once its memories had saturated, which is why the full run, after thousands of warmup recalls, showed 1 of 3 queries unstable and 10,000 passed. The Node engine has the same term and the same effect; it passed by the same luck.

### Fix and re-run

The relevance boost no longer reads `accessCount` (Rust `boost` in `crates/nevermem-core/src/recall/mod.rs`, Node `boost` in `apps/server/src/recall.ts`); importance and recency stay. `accessCount` is still recorded and still feeds governance. Regression test: `counting_an_access_does_not_change_the_next_recall` (fails before: order `c,b,a` vs `a,b,c`). The recorded Node oracle fixtures `fixtures/service/service-cases.json` and `fixtures/wire/http-golden-cases.json` were regenerated from the patched Node server; the only differences are the scores that carried the access term and the oracle commit stamp.

Before the fix, 14 identical recalls of one query on a fresh server (1,000 memories, janitor settled) produced up to 4 distinct bodies in a row (`fec6 c29e ... c10a`); after it, 14 of 14 identical for each of 5 queries probed, including the 3 the benchmark picks.

Re-run after the fix, at `ec81377` plus the uncommitted fix, reduced knobs for the non-determinism parts (`BENCH_STARTS=1 BENCH_ROUNDS=1 BENCH_COUNT=100 BENCH_WARMUP=50`, `BENCH_REPEAT=100`, `SKIP_BUILD=1`; latency from this run is not comparable with the tables above and is not reported):

| Corpus | Engine | 100 identical bodies (3 queries) | First response equals later ones | Identical across restart |
|---|---|---|---|---|
| 1,000 | Rust | pass (1 distinct body per query) | pass (0 of 3 differ) | pass |
| 1,000 | Node | pass | pass | pass |
| 10,000 | Rust | pass | pass | pass |
| 10,000 | Node | pass | pass | pass |

Remaining non-determinism, not fixed here: on a data directory that has never been served, the first start runs the daily janitor catch-up immediately, and it supersedes memories (`status: superseded`) while the first recalls are in flight. Those first recalls can see the pre-maintenance store. This is maintenance writing to the store, like any write, and the benchmark does not hit it because earlier starts have already fired the day's janitor run. "Same store, same prompt, same recall" holds; recall alone no longer changes the store it ranks on.

## Not measured

- Embeddings (all runs have them off), PostgreSQL, Redis, any LLM or provider path, the observe/write path.
- Concurrency above 1 (no throughput numbers), the CLI hook process spawn cost (fresh-connection mode only approximates it), the MCP path.
- A 2 vCPU / 4 GiB Linux host; one host only, shared with other work.
- The 50,000-memory corpus W from the plan; only 1,000 and 10,000.
- Node from a built `dist/` (it ran from TypeScript sources and may start faster).
- Recall quality: the label set was not scored here.
- A Node/Rust output comparison (the bodies were not diffed between engines).

## Commands per number

- All tables: `scripts/bench-readme.sh` (driver `scripts/bench-readme.py`, raw results `docs/internal/perf/readme-bench-raw.json`).
- Corpus: `nevermem-bench workload ...` as above (`crates/nevermem-bench/src/main.rs`, `workload.rs` gained `--graph` and `--queries-out`).
- Latency driver alone: `nevermem-bench recall --target http://127.0.0.1:PORT --queries FILE --warmup 200 --count 500 [--fresh-conn 1]`.
- Smaller smoke run: `BENCH_SIZES=1000 BENCH_ROUNDS=1 BENCH_COUNT=50 BENCH_STARTS=2 BENCH_REPEAT=5 scripts/bench-readme.sh`.
