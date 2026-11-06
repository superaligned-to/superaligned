# Changelog

memory is pre-1.0 and has no tagged release. This file records changes to the
repository and the state a reader can rely on today. Dated entries before the
2026-11-06 repository split describe the former Nevermem monorepo, not the
current OSS checkout. Dates are the date the change landed on `main`.
The OSS repository is currently private.

## Unreleased

### Added

- Floating graph controls, local search, traced recall submission and live
  agent-recall playback.
- A Labels switch with viewport culling and distance-based detail.
- A shared local/CI gate for formatting, strict TypeScript, Rust feature lanes,
  tested structural guards and real native/portable
  PostgreSQL, Redis and embedded PostgreSQL contracts.
- Rust native integrations for OMP, Cursor desktop, Gemini CLI, Copilot CLI,
  current Kiro CLI V3, Amp, Cline CLI/SDK and Devin CLI/Local. The compiled
  `memory hook` host speaks ACLP through the `aclp` crate without an additional
  Node runtime; managed native plugins use their hosts' embedded runtimes.

  Cursor injects initial workspace context only; Kiro captures user turns but
  not mutations. Cline editor support is not included. Capture and lifecycle
  cleanup remain bounded best effort, with no durable client offline outbox.
  Managed Cursor coexistence filters inherited Nevermem Claude providers
  without disabling foreign hooks or falling back to a different account.
  Devin refuses conflicting inherited Nevermem Claude hooks rather than
  filtering providers on ambiguous environment markers.
- Optional `semanticBudgetMs` on Rust HTTP/MCP recall. Budgeted query embedding
  gets one bounded attempt, then uses fresh authorized lexical/BM25+graph
  retrieval with degraded status if time expires. Native hooks opt in using
  remaining work time; unbudgeted calls are unchanged.
- `memory serve` hosts an ACLP callback endpoint on `127.0.0.1:<listenPort + 1>/aclp`
  (`aclpListenPort` overrides the port). `input.submitted` requests return recalled
  context; prompts, mutating tool results and session ends are captured.
  `GET /.well-known/aclp` publishes its discovery document: no auth methods,
  the events it accepts and `input.submitted` as its one request.
- `memory service` installs a systemd user unit on Linux, and `memory init`
  offers to install the service (and, on Linux, boot-time lingering).
  `memory install` records the ACLP endpoint as `aclpUrl` in `harness.json`, and
  `memory doctor` checks that it admits notifications.

### Changed

- `memory hook` posts to the daemon's ACLP endpoint (`aclpUrl`, or the port
  after a loopback `url`). A recalling prompt is one `input.submitted` request;
  observations are notifications.
- Claude Code, Codex and OpenCode run `memory hook` natively, like the other
  native integrations; reinstalling removes their earlier ACLP adapter hooks
  and plugins, and `memory doctor` flags any that remain.
- The OpenClaw plugin bundles `@superaligned-to/aclp` and posts to `aclpUrl`;
  the Hermes provider is a standard-library HTTP client of the same endpoint
  (`endpoint` in `memory.json`).
- The local browser UI is an always-3D graph with independent floating islands.
  Effect schemas and tagged failures validate API boundaries; TanStack Query,
  XState, TanStack Form and thin file routes own their respective lifecycles.
  The full 2D/3D graph and recall dashboard belongs to EE.
- Generic OAuth device authorization and Bearer tokens remain optional remote
  client authentication for connecting to an operator-secured service. OSS
  loopback access requires no login; hosted OAuth server and Google sign-in are
  EE responsibilities.
- The OSS repository is private and has no tagged binary releases. Build from
  this private checkout using the source commands in `README.md`.
- Rewrote the README around the current CLI, storage choices and local graph.

### Fixed

- Cursor-anchored zoom preserves node and cluster depth. Selecting a memory
  focuses it and stops automatic rotation; live recalls preserve the camera.
- Cancelling a manual recall preserves shared graph refreshes. A later memory
  selection supersedes an older recall response.
- HTTP connections are bounded at 64; shutdown drains for 15 seconds before
  aborting and joining remaining connection tasks.
- Claude CLI JSON results accept valid multiline documents and retain structured
  output and provider error details.
- SQLite state reads and migrations preserve legitimate TEXT stats documents
  alongside BLOB streams. Tail windows count bytes, including Unicode and
  embedded NUL, and UTF-8 is decoded after row bytes are joined.
- HTTP and MCP capture honor persisted personal projects as well as projects
  declared in the configuration file, without requiring local login.
- Doctor checks the server's authentication mode before looking for cached
  credentials, including installations with a selected native-agent profile.
- Observation extraction no longer expands the shared HTTP/MCP dispatch future
  enough to overflow a default Tokio worker stack.
- Personal settings upgrades discard retired hosted policy fields while
  preserving project names, model configuration and provider credentials.

### Removed

- `memory aclp serve`, the vendored ACLP 0.1 Rust SDK, the generated ACLP hook
  adapters and their stdio registry. The `aclp` crate comes from crates.io.
- Retired logo assets and README branding imagery.
- Long-form docs, architecture notes, research records, screenshots and demo
  media. The README is a short entry point; full documentation moves to the
  memory website.
- Unused 2D renderer modes, duplicate camera helpers and dead Rust helpers.
- Ten unimplemented HTTP registrations for costs, agent settings, MCP info,
  namespace configuration and promotion.
- 2026-11-05: Removed Supercode harness support and its installation instructions.
  Claude Code, Codex, OpenCode, OpenClaw and Hermes remain supported.

- 2026-11-05: Removed learned workflows, including mining, dedicated tool-trace
  collection, version management, adherence tracking, recall injection, and their
  UI, CLI, HTTP and MCP surfaces. The deferred idea is tracked in Endurance
  END-1362. MCP now advertises 21 tools instead of 26; the 18 legacy aliases are
  unchanged. Ordinary memory capture, recall and procedure-category memories
  remain.

### Historical monorepo state (before 2026-11-06 split)

The following claims describe the former Nevermem monorepo and its deployment
transition. They do not describe the current OSS checkout.

- The Rust workspace in `crates/` was the product, with `nevermem-*` crate names,
  the `nevermem` binary and dependencies `core <- store <- service <- server <- cli`.
- The Node server in `apps/server/` was the frozen legacy engine and fixture
  oracle; both engines could serve the same store during cutover.
- `apps/ui/` was the browser graph explorer, backed by HTTP.
- Four `storageDriver` values over three implementations were available, and
  `nevermem migrate-store` moved data between them with count and digest checks.
- The Rust server advertised 21 MCP tools; the Node surface supplied matching
  behavior and 18 legacy bare-name aliases.
- The monorepo installed five harnesses through the CLI, with OpenClaw using a
  memory plugin.
- Recall combined lexical and embedding search with graph expansion. A rerank
  pass used `NEVERMEM_RECALL_RERANK` and was experimental.
- Corrections closed a validity window, and the janitor curated memories and
  proposed rules.
- Self-hosted monorepo installs used Google sign-in, per-machine credentials
  and an ES256 authorization server. The server was removed from OSS during
  the split; hosted authentication belongs to EE.

### Historical known limits

These limits describe the former monorepo and its verification setup, not
current OSS:

- Pre-1.0. Interfaces may change, with a migration path for stored memory.
- There is no published measure of recall quality. The latency figures in
  `docs/perf/2026-10-19-readme-benchmarks.md` came from one machine and one
  synthetic workload.
- The PostgreSQL lane that downloads PostgreSQL ran nightly in the former
  monorepo. Its historical test configuration used `NEVERMEM_TEST_DATABASE_URL`
  and `NEVERMEM_TEST_REDIS_URL`.
- The former monorepo published a synthetic graph capture in `docs/media/`;
  it had no recording of a live harness session or recall graph.
- The former monorepo had no Cursor or Gemini CLI integration.
- The former monorepo had no Jev integration or claim.
