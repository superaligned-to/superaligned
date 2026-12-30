# Changelog

All notable changes to Superaligned. Generated from conventional commits with `git cliff -o CHANGELOG.md`.

## [sdk-rs-v0.6.0] - 2026-12-30

### Breaking changes

- **schemas:** Graph ontology methods and types are renamed after schemas (`schema_*`) to match engine 0.6.x.

### Features

- **graphs:** Support renaming graphs (`graph_rename`), listing graph events `since` a timestamp, per-status node counts in graph stats, and code-anchored memory verification.
- **recall:** Support `task_context` on recall and lexical search, slimmed structured recall traces, and immediate activation for explicitly remembered procedures.
- **transport:** Request gzip-compressed responses from the engine and update embedded contracts to `0.6.49`.

## [sdk-rs-v0.5.0] - 2026-12-13

### Breaking changes

- **rename:** The client and error types are `SuperalignedClient` and `SuperalignedError`, and the on-behalf-of header is `Superaligned-On-Behalf-Of`. This matches engine 0.6.x; there are no aliases for the old names.

## [sdk-rs-v0.3.0] - 2026-12-10

### Features

- **server:** Add readyz and report database state in health
- **sdk-rust:** Read the memory graph and show linking and ingest in the README
- **api:** Accept sources and links on writes, patch attributes in place and keep replaced memories readable
- **api:** Add links to a stored memory with POST /v1/memories/{id}/links
- **api:** Name the caller with GET /v1/me
- **server:** Add graph-shaped routes under /v1/graphs/{graph} (END-3489)
- **projections:** Add projection definitions per graph (END-3496)
- **graph:** Add traverse, paths, and pagerank routes (END-3492)
- **search:** Add lexical, vector, hybrid and structured query routes (END-3491)
- **server:** Add graph-scoped worker routes and BFM-On-Behalf-Of attribution (END-3493)
- **sdks:** Add graph API, as-of params, and BFM-On-Behalf-Of across SDKs
- **communities:** Add derived community runs pinned to a graph revision (END-3500)
- **retrieval:** Add community-aware retrieval expansion, filtering, and ranking weight (END-3503)
- **recall:** Add graph-scoped recalls and plain-postgres acceptance suite
- **cli:** Rebrand public surface to superaligned with bfm compatibility alias
- Fix mcp transport, add agent setup prompt, prune dead code
- **sdks:** Add aclp integration helpers and worker compaction flush
- **ontology:** Add ontology profiles, safe graph rebinding, and starter schemas
- **ontology:** Switch ontology configs to yaml and add bind\_ontology to sdks
- **ontology:** Enrich default and coding profiles and add founder preset
- **cli:** Add graph stats endpoint/cli, live-loop recall framing, and concise setup prompt
- **recall:** Add ontology-aware recall, indexed lookups, cached search, and pagination
- **engine:** Normalize entity prefixes, drop co\_occurs chaining, and add graph gc
- **engine:** Publish abstainFloor in the HTTP, MCP and SDK contracts
- **sdks:** Expose includeContext option on recall requests
- **engine:** Add strict scoping, relevance threshold, and lexical ranking
- Add optional zero-pgvector embeddings and toggleable async learning
- Add principal anchoring in recall and harden consolidation for legacy entity refs

### Fixes

- Require a dry-run count to apply a purge, check model names, keep metrics on loopback
- Harden cross-platform launch across windows, linux, macos and add cheatsheet tables
- **engine:** Guard apply writes and repair malformed memories in graph\_gc
- **engine:** Resolve retrieval review findings across scoping, ranking, and workspace build
- Align openclaw plugin contracts and resolve engine, worker, cli, and sdk bugs

### Performance

- **engine:** Optimize hub entity recall, add includeContext, and lap rank stage

### Refactors

- **sdk:** Make the SDKs independent projects with this repository as their source
- **server:** Remove enterprise route stubs and not\_available\_on\_edition
- Remove namespaces from the engine, server and CLI
- **sdks:** Remove namespaces and sync contracts
- Drop the transfer service, dead namespace parameters and stale namespace texts
- **server:** Remove dashboard-only routes, browser origins and non-http model urls
- **store:** Run every test on postgres and drop the sqlite dependency
- **recall:** Keep only the explain diagnosis and drop sweep, probe and the probe set
- **server:** Remove the overview route, its stats timer, token usage and bfm stats rebuild
- **engine:** Remove memory-shaped HTTP routes and wire MemoryFile schemas (END-3502)
- Make bfm core a model-free graph engine on a PostgreSQL DSN
- **sdks:** Align the SDKs with the slimmer core API
- Rename graph mutate to apply across API, MCP, CLI, SDKs and worker
- Replace the state-store emulation with an idempotency table and cut cache, data\_dir and namespace sets
- Cut community detection, named projections, pagerank and paths
- Cut embeddings and pgvector, add bm25 abstain gate and cap recall limit
- **cli:** Rename bfm-cli crate to superaligned-cli and add pty stdin fallback
- Remove recall abstain concept and BM25 floor
- Rename public bfm binaries, services, and config to superaligned

### Documentation

- **sdk:** Describe the duplicate write as a 200 with the existing id
- **api:** Show linking, ingest and the graph, not just one write
- Correct install commands and remove the dashboard recording

### Tests

- **sdk:** Assert the duplicate write and lexical search against a real server
- Prune tests and test-only seams that guard no behavior

### Build and CI

- **sdk:** Sync the SDK contracts from docs/openapi.json and fail the guards on drift

### Chores

- **sdk:** Re-vendor openapi.json after the server and spec fixes
- **rust:** Use low-disk development profiles
- Remove stale Node-server, alarm and memory\_bin leftovers
- **sdk-rust:** Prepare bfm for crates.io publishing
- **release:** Prepare bfm 0.1.0
- **release:** Prepare bfm 0.1.1
- **sdks:** Refresh the recorded contract commit
- **release:** Prepare 0.2.0
- **release:** Regenerate the api contract and changelog for 0.2.0
- **release:** Regenerate the 0.2.0 changelog
- **license:** Name Superaligned as the copyright holder
- Remove dead code, stale config and redundant check lanes
- Remove 11 legacy non-graph HTTP routes, dead activity/queue code, and jargon
- Cut write-only recall feedback and dead llm\_concurrency/judge\_model/model\_deep config keys
- **repo:** Update repository and image references to superaligned-to/superaligned
- Strip comments, slop, and dead code
- **release:** Prepare 0.3.1
- **release:** Prepare 0.3.2
- Prune dead code, unused deps, and stale docs (#14)
- **release:** Prepare 0.4.0
- **release:** Prepare 0.4.1
- **cleanup:** Remove dead code, obsolete shims, and vacuous tests
- **release:** Prepare 0.5.0
- **sdks:** Update yanked serde 1.0.229 to 1.0.230 and enable PyPI trusted publish
