# Architecture

memory by superaligned is a memory service for agents. It records turns, extracts what
should still matter, links memories through shared entities, and injects relevant
ones before the next model call. This repository contains the Rust engine, local
server and CLI, and simple 3D graph viewer. Hosted authentication and access
policy composition and the full 2D/3D recall dashboard belong to EE.

## Repository shape

| Path | Role |
|---|---|
| `crates/` | Shared Rust engine, local service, server and CLI crates. |
| `apps/ui/` | Simple 3D graph viewer. React and Vite; HTTP only. |
| `fixtures/` | Recorded wire, config, store and CLI fixtures. |
| `scripts/` | Gate helpers: crate ceiling, module size, Rust gate driver. |
| `docs/` | Current docs and research notes. |
| EE `tools/node-oracle/` | Frozen TypeScript reference for development and fixture work; not a production engine. |

## The crate graph

```
memory-core      pure domain: types, frontmatter, hashing, search, recall, graph
memory-store     StorageLike/StateStore/Cache ports; filesystem, postgres, sqlite
memory-service   config, auth, settings, pipelines, LLM and embedding clients, janitor
memory-server    HTTP routes, MCP, static UI serving, boot
memory-cli       bin memory: commands, serve, container, daemon, hook, install
```

Dependencies point one way:

```
core <- store <- service <- server <- cli
```

`core` has no I/O, no async and never imports `tokio`; it takes an injected
clock and borrowed data. `store` owns persistence and the cache/job ports.
`service` owns policy and orchestration and does not know about HTTP. `server`
is the only crate that speaks HTTP and MCP. `cli` is the composition root and
the only place that decides which store, cache and server to build.

`memory-bench` (workload generator and measurement driver) and
`memory-tests` (`tests/<lane>/`) are `publish = false`. They may depend on
everything and nothing depends on them.

## The storage port

The seam is `memory-store/src/port.rs`:

- `StateStore` is the read/write/append/remove contract over a locator. It also
  carries `with_lock`, which is generic and therefore keeps the trait
  non-object-safe.
- `Cache` and the job queue are separate ports, so a deployment can use Redis
  or the local implementation without changing the store.
- `StateStoreKind` names the backend, and `registry::AnyStateStore` is the
  closed-set dispatch. A new backend is a new enum arm, never a trait object.

There are four `storageDriver` values over three implementations:

| `storageDriver` | Implementation | Where the data is |
|---|---|---|
| `postgres-embedded` | PostgreSQL | A cluster the CLI downloads and runs under `~/.memory/postgres`, Unix socket only |
| `postgres` | PostgreSQL | The database named by `databaseUrl`; pgvector is used when present |
| `sqlite` | SQLite | One file, vectors included |
| `filesystem` | Filesystem | Markdown and JSONL in one directory |

`postgres-embedded` and `postgres` share one driver; the difference is who
starts and owns the server. Store-to-store moves go through
`memory migrate-store`, which verifies counts and sha256 digests before it
switches the config, and never changes the source.

## The write path

A harness reports a turn to `turn_observe`. The service buffers short exchanges,
runs extraction, screens credentials, drops duplicates and writes a markdown
memory with frontmatter. Entities become graph nodes, and a new fact about the
same subject closes the old fact's validity window instead of deleting it. The
janitor later archives stale memories and proposes rule changes; it does not
need a model to write a memory.

## The read path: recall, pack, inject

1. **Recall.** The harness asks its ACLP host for context. The host calls
   `memory aclp serve`, which calls `recall_run` on the server. The service
   applies the authorized namespace context supplied by the local composition
   root, gets the projection for those namespaces, runs lexical and embedding
   search, merges the hits, and expands through the graph. Superseded facts are
   filtered by the as-of time; namespace scope is applied before ranking.
2. **Pack.** `memory-core::recall` ranks and diversifies the candidates and
   assembles sections in a fixed order: the profile, entities, then memories.
   `assemble_sections` fits them into the character and token budget and reports
   what was omitted. The result carries `context`, `includedMemories` and the
   omitted ids.
3. **Inject.** The ACLP bridge fetches the included memories with
   `memory_get_many`, builds the protocol's items within the harness's item and
   byte budget, and returns them to the host. The host injects the block before
   the model runs. The server journals the recall with the ids it served.

The shared Rust HTTP and MCP recall APIs accept optional `semanticBudgetMs`
(integer 1..30000). It is a soft budget from recall entry through
query-embedding completion, charging projection/setup time before a single
bounded embedding attempt. Expiry uses the existing fresh lexical/BM25+graph
path for the current query and authorized namespaces, with `degraded: true`;
it does not reuse stale context or invent vectors. Timely embeddings retain
real semantic results, and unbudgeted calls preserve their existing
timeout/retry behavior.

Only native hooks opt in automatically. Their child process receives the
private ephemeral flag `MEMORY_NATIVE_SEMANTIC_BUDGET=1`; the bridge derives
`semanticBudgetMs` as `clamp(remaining_ms - 1000, 1, 30000)` from the SDK's
`ResolveContext.remaining()` absolute work deadline. The flag is not a
persistent profile setting, public harness environment option or upstream
protocol-schema field. Later memory fetches use the current remaining SDK
budget rather than a renewed timeout.
This cannot guarantee overall completion when cold storage or CPU work
exhausts the host deadline.

The Rust-only native host is `memory hook <harness> <event>`. It reads bounded
native JSON, uses the minimally patched, exact-pin vendored Rust ACLP SDK
host/client/stdio implementation and starts the same executable's `aclp serve`,
preserving selected client settings.
It does not introduce a second HTTP protocol client or require Node. Managed
OMP, Amp and Cline MJS factories with thin native TS loaders use each host's
embedded runtime; other new integrations register absolute Rust shell hooks.
The [setup matrix](docs/setup.md#native-integrations-rust-cli) defines where
each host permits injection. In particular, Cursor's initial workspace context
is not per-prompt recall, and Cline support is CLI/SDK rather than editor support.

`vendor/aclp-rust` contains the minimal SDK crate from upstream commit
`1389f3f3681bf618a9b7b6f7bed571319cef96db`, with provenance recorded in
`memory-provenance.json`. `scripts/aclp/vendor-rust.mjs` regenerates it from
that exact Git commit, not uncommitted checkout contents, and applies the
maintained `scripts/aclp/clean-eof-drain.patch`. The patch drains queued
notifications on clean stdio EOF instead of dropping the final events. It does
not add sleeps, barrier messages, retries or durable acknowledgements.
The Node hook bundle remains generated from the upstream pin with its separate
maintained selective-provider-filter patch.
Regenerate the Rust vendor with
`node scripts/aclp/vendor-rust.mjs /absolute/path/to/pinned-sdk-checkout`.
Provenance records per-file SHA-256 hashes and the upstream revision and patch
identity. The vendor is an excluded path dependency with no separate lockfile;
the root `Cargo.lock` remains authoritative. The actual-process EOF regression
and fixture belong to the first-party `memory-tests` crate, not the vendor.

Native external handoff has unknown submission disposition, not confirmed
submission. Only true native session-end events emit `session.ended`; ending
a local SDK host session is not a flush acknowledgement. Capture notifications
and disposal are bounded best effort. Server-committed pending buffers persist,
but there is no durable client offline outbox, restart-wide pending replay or
replay of missed request-time injection. A known threshold rollback gap can
lose the triggering new turn on provider failure.
Capture forwarding is concurrent and best effort. A same-session SDK resolve
can establish ordering/completion of earlier notification handlers, not HTTP
capture acknowledgement, an empty forwarding queue or durable delivery.

The default read path makes no generative model call. An experimental rerank
step can filter the pack through a configured decision model; it is off unless
`MEMORY_RECALL_RERANK` is set, falls back to the deterministic pack on error,
and has no published results.

## Wire types, MCP tools and fixtures

- HTTP request and response shapes are serde types in `memory-service`
  (for example `service/recall_json.rs`, `activity.rs`, `overview.rs`), wired to
  routes in `memory-server/src/routes.rs` and serialized by `reply.rs`. The
  static UI fallback contract is in [docs/ui-server-contract.md](docs/ui-server-contract.md).
- MCP tool definitions live in one place:
  `crates/memory-server/src/mcp/tools.json`. Dispatch and argument checking
  are in `crates/memory-server/src/mcp/dispatch.rs`; legacy bare names are
  resolved by `mcp/aliases.rs` and are never advertised. Today `tools/list`
  serves 21 tools.
- Recorded behaviour lives in `fixtures/`: `fixtures/wire/` replays Node HTTP
  answers, `fixtures/config/` records the config schema, and the store fixtures
  drive the bidirectional filesystem/PostgreSQL lanes. `memory-tests/tests/wire/`
  is the lane that proves the Rust server answers the same bytes.

## The Node oracle and edition boundary

The Rust engine is the shared implementation. The frozen TypeScript reference
used to record and compare legacy wire, config, CLI and storage contracts lives
in the EE repository at `tools/node-oracle/`. It is development-only and is not
part of either edition's production service.

The local OSS CLI composes the shared engine without hosted authentication or
private/shared policy. Its optional OAuth and Bearer support is client
authentication for connecting to an already secured remote service; loopback
use requires no login. EE composes the same engine with hosted authentication
and private/shared access policy.

## Boundaries worth knowing

- The OSS UI is a simple 3D graph viewer. EE contains the full 2D/3D graph and
  recall dashboard.
- Generic remote OAuth/Bearer client credentials are per machine. The hosted
  OAuth server, Google sign-in and private/shared policy are EE responsibilities.
- The CLI is the OSS composition root. `memory serve` and `memory aclp serve`
  build local service surfaces.
- Counts that must not drift (config keys, MCP tools, storage drivers) are
  published with their swap rules in [CONTRIBUTING.md](CONTRIBUTING.md#published-budgets).

## Where to start reading

- [crates/README.md](crates/README.md): crate detail and the Rust gate.
- `crates/memory-core/src/recall/mod.rs`: ranking, graph expansion and
  section packing.
- `crates/memory-service/src/service/recall.rs`: access-context-aware recall
  orchestration over the shared engine.
- `crates/memory-cli/src/aclp_bridge.rs`: the protocol bridge from harness to
  injected items.
- [EE tools/node-oracle](https://github.com/superaligned-to/memory-ee/tree/main/tools/node-oracle):
  frozen development reference, not the production MCP surface.

