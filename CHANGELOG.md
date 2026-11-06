# Changelog

memory is pre-1.0 and has no tagged release. This file records changes to the
repository and the state a reader can rely on today. Dated entries before the
2026-11-06 repository split describe the former monorepo. Dates are the date
the change landed on `main`.
The OSS repository is currently private.

## Unreleased

### Added

- Floating graph controls, local search, traced recall submission and live
  agent-recall playback.
- A Labels switch with viewport culling and distance-based detail.
- A shared local/CI gate for formatting, strict TypeScript, Rust feature lanes,
  tested structural guards, immutable vendor provenance and real native/portable
  PostgreSQL, Redis and embedded PostgreSQL contracts.
- Rust native integrations for OMP, Cursor desktop, Gemini CLI, Copilot CLI,
  current Kiro CLI V3, Amp, Cline CLI/SDK and Devin CLI/Local. The compiled
  `memory hook` host reuses the pinned ACLP SDK/provider without an additional
  Node runtime; managed native plugins use their hosts' embedded runtimes.

  Cursor injects initial workspace context only; Kiro captures user turns but
  not mutations. Cline editor support is not included. Capture and lifecycle
  cleanup remain bounded best effort, with no durable client offline outbox.
  Managed Cursor coexistence filters inherited memory Claude providers
  without disabling foreign hooks or falling back to a different account.
  Devin refuses conflicting inherited memory Claude hooks rather than
  filtering providers on ambiguous environment markers.
- Minimal exact-pin Rust ACLP SDK vendor with reproducible provenance and a
  maintained clean-EOF drain patch, preventing queued final notifications from
  being dropped on normal stdio close. This is not a durable delivery guarantee.
- Optional `semanticBudgetMs` on Rust HTTP/MCP recall. Budgeted query embedding
  gets one bounded attempt, then uses fresh authorized lexical/BM25+graph
  retrieval with degraded status if time expires. Native hooks opt in using
  remaining work time; unbudgeted calls are unchanged.

### Changed

- The local browser UI is an always-3D graph with independent floating islands.
  Effect schemas and tagged failures validate API boundaries; TanStack Query,
  XState, TanStack Form and thin file routes own their respective lifecycles.
  The full 2D/3D graph and recall dashboard belongs to EE.
- The OSS repository is private and has no tagged binary releases. Build from
  this private checkout using the source commands in `README.md`.
- Rewrote the README around the current CLI, storage choices and local graph.
- The PostgreSQL job queue's trigger, function, savepoint and advisory-lock
  keys use `memory_` names. Opening the queue drops the former trigger and
  function and creates the new pair, idempotently.
- Direct runtime crates are capped at the measured 25.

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
- Observation extraction no longer expands the shared HTTP/MCP dispatch future
  enough to overflow a default Tokio worker stack.
- Personal settings upgrades discard retired hosted policy fields while
  preserving project names, model configuration and provider credentials.

### Removed

- `memory ui`, `memory serve --ui-dir`, `MEMORY_UI_DIR` and the server's static
  file handler. The `memory` server is HTTP/MCP only; the read-only dashboard
  is the separate `memory-ui` program, which reads the HTTP API. Non-API browser
  paths still answer with the hardened 404.
- All authentication: `memory auth login|logout|status`, the stored harness
  credential and its renewal, bearer forwarding from the MCP and ACLP bridges,
  the ACLP auth profile, `GET /auth/status`, and the `tokenStorePath` and
  `publicUrl` configuration keys with `MEMORY_TOKEN_STORE`, `MEMORY_TOKEN`,
  `MEMORY_CLIENT_ID` and `MEMORY_PUBLIC_URL`. OSS is local and loopback-only;
  existing configs that still carry the two keys load and drop them.
- Detection and cleanup of installs made under the product's former name:
  its hooks, plugins, MCP keys and cache files are no longer recognized.
- The `p256`, `subtle`, `hmac` and direct `ring` dependencies authentication
  needed.
- Recorded fixtures no test read, and the unread sections of the config and
  settings corpora.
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
