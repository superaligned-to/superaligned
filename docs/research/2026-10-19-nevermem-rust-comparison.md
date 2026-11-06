# Nevermem Node and Rust engine comparison (partial)

Captured 2026-10-19. Status: **partial.** Two of the
ten scenarios are measured, on one host and a tiny store. Everything else is
listed as unmeasured with its reason. No result here supports a claim about the
production shape, and none supports a win from the language.

## Subjects

| | Node engine | Rust engine |
|---|---|---|
| Commit | `29c7c5d6c1f1355afb0425d02042e78724d39f6f` (`exec/end-1099-u13`; the Node sources under `apps/server` are the frozen ones) | same commit; `nevermem` release binary built from `crates/` |
| How it ran | `node apps/server/bin/nevermem.mjs serve` on the checkout's TypeScript sources (Node strips types at load; no `dist/` build) | `target/release/nevermem serve` (`cargo build --release --locked`, Rust 1.98.0), 25.2 MB |

The Node subject ran from sources, as its entry point prefers, not from a built
`dist/`. A built `dist/` may start faster. That was not measured.

## Host

Apple M4, 10 CPUs, 16 GiB, macOS 26.5.2, Node v22.22.0. This is the
"local-install class" host in the plan. The 2 vCPU / 4 GiB Linux deployment
class host was not available in this session.

## Workload actually used

Filesystem storage in a temp directory holding **4 memories in one namespace**
(not corpus W), embeddings off, loopback listener, no provider calls. Not the
50,000-memory seeded corpus, not PostgreSQL + Redis. Both engines read the same
directory, alternating Node/Rust/Node/Rust (starting engine swapped every
iteration), 20 runs each, no other deliberate load on the machine, one
repetition of the 20-run set (the plan asks for five).

## Hypotheses and verdicts

| | Hypothesis | Verdict |
|---|---|---|
| H1 | Startup: Rust reaches `/healthz` faster | **Supported on this host and this store.** See S1. |
| H2 | Memory: lower steady-state RSS | **Supported for idle RSS only.** The plan's S9 point is RSS at S2 steady state and after S7, which was not measured. |
| H3 | Latency: parity (±10%) on recall and list | **Not measured.** |
| H4 | Throughput: modest improvement at fixed concurrency | **Not measured.** |
| H5 | Hook turn latency improves | **Not measured.** |
| H6 | No claim from language alone | Held: only S1 and idle RSS carry a number. |

## Results

### S1 startup: cold process to `GET /healthz` 200

Wall time from process spawn until the first 200, polled every 5 ms, 20 runs
per engine.

| Engine | median | p95 | min | max |
|---|---|---|---|---|
| Node (from sources) | 184 ms | 197 ms | 158 ms | 198 ms |
| Rust | 13 ms | 19 ms | 7 ms | 22 ms |

The Rust median is about 14 times shorter. The inter-run spread is far smaller
than the difference. The polling interval (5 ms) and the Python harness's own
overhead are within the Rust figures' resolution, so the Rust numbers are upper
bounds, not precise values.

### S9 (idle only): resident set one second after the first 200

`ps -o rss` on the server process, 20 runs per engine.

| Engine | median | min | max |
|---|---|---|---|
| Node | 125.1 MB | 119.3 MB | 127.3 MB |
| Rust | 13.2 MB | 13.2 MB | 13.2 MB |

This is an idle process on a 4-record store. It says nothing about steady state
under load, where Rust's allocation behavior on a large corpus is exactly what
the plan wants measured.

## Not measured

| Scenario | Reason |
|---|---|
| S2 recall (1k queries, concurrency 8 and 32) | needs corpus W and the label set; a reduced corpus was not generated in this session |
| S3 list/search paging | same |
| S4 graph (5k-node namespace) | same |
| S5 MCP session | no harness script written for it |
| S6 hook turn (500 spawns) | not run; the hook modes were exercised functionally only |
| S7 write path with a stub provider | no stub with fixed latency was built for it (a trivial one was used for `doctor` only) |
| S8 maintenance pass | needs corpus W |
| S9 after S7 | depends on S7 |
| S10 mixed 10-minute workload | not run |
| PostgreSQL 18 + Redis 8 row (the production shape) | no database in this session |
| 2 vCPU / 4 GiB Linux host | not available |
| Five repetitions with spread across repetitions | one repetition of 20 runs |
| Docker image startup | the image ran once on an arm64 VM and became healthy; its start time was not sampled |

The tool to produce S2 to S4 and S8 exists: `nevermem-bench workload` generates
the seeded corpus and journal, and `replay` and `diff` drive an engine with it.
It was not run here.

## Reading this report

- Parity or better is the plan's win definition on the production shape. This
  report has no production-shape row, so it neither meets nor fails that bar.
- A fair reading of H1 and H2 is that a native binary skips interpreter and
  module initialization and a V8 heap. The numbers agree, on one idle process.
- The H3 expectation (a null result because storage I/O dominates) is
  untested, so the plan's guard against assuming a speed win stays in force.

## Repeat before the flip

Rerun on the staging shape with corpus W on both hosts, five repetitions, and
attach that report alongside the drill transcript in
`docs/runbooks/rust-cutover.md`.

## Method record

- Harness: a throwaway Python script in the session scratchpad (not committed)
  spawning each engine with `NEVERMEM_NO_PROMPT=1`, polling `/healthz`, sampling
  `ps` RSS after a one second sleep, then sending SIGTERM.
- Store: the same temp directory as the rollback drill, configured with
  `embeddingDriver: none` and a dead provider URL (never called).
