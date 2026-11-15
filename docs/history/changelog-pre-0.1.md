# Changelog before 0.1

memory is pre-1.0 and has no tagged release. This file records changes to the
repository and the state a reader can rely on today. Dated entries before the
2026-11-06 repository split describe the former monorepo. Dates are the date
the change landed on `main`.
The OSS repository is currently private.

## Unreleased

### Added

- `bfm doctor --verify` (and `--verify --rate`) and a matching step in `bfm init`: after a disclosure of the calls, destinations and billing, it sends one synthetic call per unique text route and one embedding call, and reports `verified`, `failed (config, credentials, unavailable, incompatible or throttled)` with a fix, or `configured, not verified`. `bfm init` asks before sending (default no) and, if a check fails, asks `Save anyway?` (default no) and does not start BFM. A plain `bfm doctor` no longer makes any inference or embedding call.

- A `request` access log line per HTTP request (`method`, `route` template, `status`, `latency_ms`, `namespace`, `request_id`) and an `x-request-id` response header. A valid incoming `x-request-id` is reused, otherwise one is generated, and every log line written while the request runs carries it. The `request panicked` line now names the route template instead of the raw target.

- A Docker image for the self-hosted server: `Dockerfile` builds `bfm-server` and the UI into a distroless image that runs as 65532 on port 8787, with a `bfm-server probe` healthcheck against `/readyz`. `compose.yml` runs it with `pgvector/pgvector:pg18` (`POSTGRES_PASSWORD` is required, `BFM_EMBEDDING_DRIVER` defaults to `none`). `scripts/image-smoke.sh` brings the stack up and checks `/readyz`, a write and recall, and the UI. `.github/workflows/image.yml` smoke-tests pull requests and, on `v*` tags behind the `release` environment, pushes a multi-arch image to `ghcr.io/superaligned-to/bfm`. `BFM_EMBEDDING_DRIVER` is now read by `bfm-server`.

- `log_level` (`error`, `warn` or `info`, default `info`, also `BFM_LOG_LEVEL`). The leveled JSON logger moved from `bfm-server` into `bfm-core`, every line now carries a `component`, and the store and service layers log through it instead of printing to stderr. `scripts/check-eprintln.mjs`, part of `pnpm check:guards`, fails on `eprintln!` in non-test code of `bfm-service` and `bfm-store`.

- `GET /readyz` and `HEAD /readyz`, answered before authentication: 200 `{"ok":true}` when the database answers within two seconds, its schema version is current and semantic search is warm, otherwise 503 `{"ok":false,"reasons":[...]}` with `database_unreachable`, `schema_stale` or `embeddings_warming`. `GET /v1/health` now carries `database` (`ok`, `schemaVersion`, `currentSchemaVersion`) and its `ok` is false when the schema is stale or the database is unreachable. `/healthz` is unchanged.

- `sslrootcert` in a PostgreSQL DSN (URL query or keyword form): with `sslmode=verify-ca` or `verify-full` the server certificate is verified against the PEM bundle at that path instead of the platform trust store. An unreadable or empty bundle is refused.

- `bfm-server`, a binary for the Docker image that runs on PostgreSQL only and is configured from `BFM_*` variables (`BFM_LISTEN_ADDRESS`, `BFM_LISTEN_PORT`, `BFM_PUBLIC_URL`, `BFM_EMBEDDING_BASE_URL`, `BFM_EMBEDDING_DIMENSIONS`, `BFM_PG_POOL_MAX`, `BFM_HTTP_MAX_CONNECTIONS`). It refuses `BFM_STORAGE_DRIVER` `sqlite` and `postgres-embedded`. New read-only config keys `pg_pool_max` (default 10) and `http_max_connections` (default 64). `bfm container` reads the same variables.

- `sdks/typescript` (`@superaligned-to/bfm`, on Effect), `sdks/rust` (crate `bfm`) and `sdks/python` (`bfm`, sync and async), clients for the HTTP API with health, namespaces, memories, recalls, turns and ingest. Each is an independent project with its own toolchain, lockfile, gate, tag prefix (`sdk-ts-v`, `sdk-rs-v`, `sdk-py-v`) and path-filtered CI workflow with a live lane against a server built from the same tree; release workflows build and check the packages and publish nothing. `scripts/sync-sdk-contracts.mjs` copies `docs/openapi.json` into each SDK's `contracts/` and `pnpm check:guards` fails when a copy differs. None is published yet. See `sdks/README.md`.

- `docs/openapi.json`, an OpenAPI 3.1 description of the HTTP API generated from the route table (`ROUTES` and `EE_ROUTES`) and written to the file by `bfm openapi --write docs/openapi.json`; `bfm openapi` prints it. Every route has its method, path, `?namespace=`, query parameters, request body, response schemas and error envelope; enterprise routes carry `x-edition: ee`. Twenty-four routes have full schemas and twenty-two are described at their top level. A test fails when the committed file differs from what the route table generates, and another runs a live server and checks each response against its schema. The SDKs vendor this file.

- The `bfm` command, built from the same code as `memory`; both stay installed. `BFM_*` environment variables, `~/.bfm`, `bfm.toml` and `x-bfm-*` headers are read first, and the `MEMORY_*` variables, an existing `~/.memory`, `memory.toml` and `x-memory-*` headers keep working. Responses carry both cache headers for one release.

- `bfm upgrade [--dry-run] [--no-backup]`, run by `install.sh` when an earlier install is found. It moves `~/.memory` to `~/.bfm` and leaves a symlink, replaces the launchd agent `com.superaligned.memory.server` (or the systemd unit `memory.service`) with `com.superaligned.bfm.server` (`bfm.service`), re-registers the aclp server and the Claude Code MCP server as `bfm`, moves the desktop app folders to `to.superaligned.bfm`, and renames the embedded PostgreSQL role, database and schema `memory` to `bfm` (external databases: the schema only). It refuses to overwrite a non-empty `~/.bfm`, checks free disk space, takes a dump or a backup snapshot before touching the database, and a second run changes nothing. A store that still has the schema `memory` opens as before.

### Removed

- `bfm container` and the CLI's env-only configuration fallback (`BFM_STORAGE_DRIVER=postgres` with `BFM_DATA_DIR` and no config file). The CLI now needs a config file; the Docker image runs `bfm-server`.

- The `memory` binary and its `memory-<target>.tar.gz` release archive: releases now ship `bfm-<target>.tar.gz` holding only `bfm`, and `install.sh` installs only `bfm`. The `MEMORY_*` environment variables (including the `install.sh` ones, `MEMORY_URL` and `MEMORY_BIN`), the `x-memory-*` request headers and the `x-memory-cache` response header are no longer read or sent. The desktop app no longer looks for `memory`. `bfm upgrade` still migrates an earlier install, and `~/.memory` and `memory.toml` are still found.

- `BFM_AUTH_EXPOSURE_ACKNOWLEDGED`. A non-loopback bind, `bfm container` and `bfm-server` now start without it. The open-source edition has no authentication, so every client that can reach the port has full access. Sign-in is part of the EE edition.

- `bfm upgrade`, and everything it migrated from an install called `memory`. Config keys of removed features and earlier key names (such as `token_store_path` and `journal_retention_days`), `~/.memory`, `memory.toml` and the `memory` schema, role and database are no longer read; a config or settings file that holds the old keys is refused as unrecognized. `bfm postgres upgrade` is unchanged. `install.sh` no longer looks for an earlier install.

- The eleven enterprise route stubs (`EE_ROUTES`) and the `not_available_on_edition` error code. The open-source server answers those paths `404 not_found` like any unknown route, and `docs/openapi.json` and the SDKs no longer list them: the TypeScript `NotAvailableOnEdition` error, the Rust `ErrorKind::NotAvailableOnEdition` and the Python `NotAvailableOnEditionError`.

### Changed

- The desktop app config key `memory_bin` is now `bfm_bin`. Existing `desktop.toml` files must be edited by hand; the old key is refused.
- Recall latency grows less with store size and the result lists are unchanged. Entity cards come from a per-projection index instead of a corpus scan, vector search keeps a bounded top-k (threaded above 16k rows), BM25 ranks only the documents a query touches, MMR diversification intersects interned token ids, query embeddings are cached in process, and the recall log entry is built off the request. On the 30k synthetic store (Apple M4, 10 cores, 16 GB, macOS, embeddings served from a local cache so the provider round trip is excluded, machine under load average 10 to 68, two interleaved runs against the previous main) CPU per recall went from 109 and 112 ms to 59 ms and p50 latency from 220 and 334 ms to 45 ms; p95 and wall-clock figures swing with load. The 14 demo questions still recall 12 of 14 on the default surface and 5 of 5 abstain, with identical result order after warm-up.
- `recall_prompt_min_similarity` defaults to 0.55, down from 0.6. On a 30k and a 150k synthetic store of 65 realistic questions the hook surface recalled 54 to 55 of them with the closest-turn check, against 44 to 45 at 0.6, and injected 4 of 42 unrelated or near-miss prompts against 2 to 3. Floors do not transfer between embedding models.
- Prompt-time recall (the hook and ACLP surfaces) now counts the closest source turn as well as the closest memory when it decides to abstain, so a prompt that matches a stored turn is no longer dropped. Default recall is unchanged.
- The GitHub repositories are renamed: `superaligned-to/memory` is `superaligned-to/bfm`, `memory-website` is `bfm-website` and `membench` is `bfm-bench`. GitHub redirects the old URLs, so existing clones keep working. Point a remote at the new URL with `git remote set-url origin https://github.com/superaligned-to/bfm.git`.
- The crates are `bfm-cli`, `bfm-core`, `bfm-server`, `bfm-service`, `bfm-store` and `bfm-tests` (Rust paths `bfm_*`), and the packages are `bfm-ui` and `@superaligned-to/bfm-openclaw`, with the root package `bfm`. The `bfm` and `memory` binaries, the MCP tool names and the REST paths do not change. Repository links point to `superaligned-to/bfm`; GitHub redirects the old `superaligned-to/memory` address once the repository is renamed. The `memory-ui` browser storage keys keep their names so existing caches and preferences survive.
- A request needs `Content-Type: application/json` only when it carries a body, so `DELETE` and bodiless `POST` calls work without the header. A body sent without it answers 400 `invalid_request` and names the header.
- Writing content a memory already holds answers 200 with the id of the first memory and `duplicate: true`, instead of 400 `write refused: duplicate`.
- Memory search answers 503 `unavailable` with the reason when the embedding provider is configured but not ready, instead of 500.
- The OpenAPI document states the MIT license and describes unknown namespaces (404), the Content-Type rule, the duplicate write and the search 503.

### Removed

- The pending buffers. A session's unextracted turns were kept as one
  `state/pending/<hash>.json` document each, written around every observe and
  matched back to a session after a restart by searching the ingest log. The
  ingest queue holds them now, so the `state/pending` documents, the boot
  recovery sweep and the idle-flush backoff table are gone. On the first start
  after the upgrade each remaining document is read once, its turns are queued
  (matched to their session through the ingest log), and the document is
  deleted. A document older than seven days, or one that matches no
  session, is stored as a failed item with the reason `expired` or
  `unmatched` instead of being queued, and the start logs how many of each.

- The filesystem store. `storage_driver` is `postgres-embedded`, `postgres` or
  `sqlite`; a config that names `filesystem` is refused with the migration to
  run. `memory migrate-store --from-tree <data_dir>` copies the memories and
  state of an old filesystem install into the configured driver and verifies
  the copy, `memory init` and `memory doctor` point at it, and container
  installs now default to SQLite. Vectors live only in the database tables.
  Code that wrote the ingest log's retention rewrites, the dropped-append
  counters, the correction and recall-log rewrites and the import manifest to
  files under `data_dir` now writes them to the store, so a database install
  no longer keeps a second, disk copy of them.

### Added

- A front door for any sender. `POST /v1/ingest` takes one envelope or
  `{items: [...]}` (source, kind, `externalId`, `at`, session, actor, payload)
  and answers at once with a result per item: 202 when none was rejected, 207
  when some were, 422 when all were, 413 over `ingest_max_batch` items or
  `ingest_max_body_bytes`, and 429 with `Retry-After` when the queue is full.
  The same namespace, source and `externalId` is accepted once. The kinds are
  `turn` (joins the session buffer and is extracted with it), `fact` (a worker
  writes it as a memory), `document` (a worker starts a text import) and
  `event` (recorded in the ingest log, never extracted).
  `POST /v1/ingest/stream` takes the same envelopes as NDJSON over one open
  request and answers a line per item plus `{"credit": n}` after each batch;
  it tolerates bad lines and ends on EOF, `ingest_stream_idle_secs` of silence
  or `ingest_stream_max_items` items. `memory ingest` and the MCP tool
  `ingest` send to them, and `docs/ingest.md` describes the API. There is no
  source registry: a source is a label on each item.

- The ingest queue: a table in the store (PostgreSQL schema version 6, SQLite
  version 4) that every turn from a harness hook, the MCP `turn_observe` tool
  and the ACLP endpoint goes through before extraction. An item carries its
  namespace, source, kind, an optional `external_id` that makes a re-send a
  no-op, the session and the turn. A worker claims it under a lease
  (`FOR UPDATE SKIP LOCKED` on PostgreSQL), and the extractor completes it. A
  crash returns the item when the lease runs out, a failing batch is retried
  after 60 s, 120 s and so on up to 30 minutes, and an item that fails
  `ingest_queue_max_attempts` times stays failed until it is retried. A new
  turn is refused with a 429 once the queue holds `ingest_queue_max_depth`
  items. `ingest_queue_workers` bounds the extractions that run at once,
  `ingest_queue_lease_secs` sets the claim lease and
  `ingest_queue_done_retention_days` how long finished items stay; a finished
  item keeps no turn text, and the refusal carries `Retry-After: 30`.
  `memory migrate-store` does not carry queue items to the new driver.
  `memory ingest-queue [list|stats|retry|purge]`, `GET /v1/ingest-queue`,
  `GET /v1/ingest-queue/stats`, `POST /v1/ingest-queue/retry` and the MCP tool
  `ingest_queue_stats` show and manage it, and ingest health carries the queue
  depth, the age of the oldest waiting item and the failed count, which the
  dashboard's ingestion page shows.

### Changed

- The product is now called BFM (Blazingly Fast Memory). This first step
  changes the name users read in the README, the docs, the dashboard, the
  desktop app and the CLI help. The `memory` command, the `~/.memory` data
  directory, `memory.toml`, the `MEMORY_*` environment variables and the
  crate names are unchanged for now.
- The ingest log and the recall log are stored as one row per line and stay
  that way. The retention sweep used to read the whole log and write it back
  as a single body, which collapsed every row into one document of hundreds of
  megabytes that each windowed read then had to fetch and parse. A sweep now
  finds the rows that crossed a retention cutoff by sequence, rewrites or
  removes them in place, and keeps a watermark so the next pass reads only
  rows that crossed since. The ingest-rollup rebuild folds the window page by
  page instead of holding it. A store that holds either log whole is split
  into rows when it opens, one slice at a time, in one transaction per key, so
  an interrupted split leaves the body in place. The SQLite blob read needs
  the `blob` feature of `rusqlite`.

### Fixed

- Activity and ingest health no longer read the whole ingest log tail. A read that
  starts at a time finds the first entry of the window by halving the stream's
  sequence range, then reads forward only the window, and ingest health takes
  its baseline observation count from the hourly rollup instead of re-counting
  a week of entries.

### Changed

- The ingest journal is the ingest log and the recall journal is the recall
  log, in the code, the routes (`GET /v1/ingest-log`, `/v1/ingest-log/health`),
  `memory ingest-log`, the MCP tool `ingest_log`, the settings
  (`ingest_log_retention_days`, `ingest_log_max_age_days`,
  `recall_log_retention_days`, `backup_ingest_log_archive_days`; the journal
  and queue spellings still load) and the stored keys. The first open of a
  store renames `<ns>/ingest-journal.jsonl` and `<ns>/ingest-queue.jsonl`,
  their `-dropped` and `-swept` companions and `<ns>/recall-journal.jsonl` and
  its `-dropped` companion to `ingest-log`, `ingest-log-dropped`,
  `ingest-log-swept`, `recall-log` and `recall-log-dropped` in one
  transaction, once, and leaves a key alone, with a warning, when the new name
  already exists. A restore or `migrate-store` writes the new names, and the
  archive of swept log text is kept under `ingest-log/` (the earlier `queue/`
  and `journal/` archives still expire). The name "ingest queue" is now the
  work queue that feeds extraction.

- The dashboard navigates from a collapsible sidebar with a hand-built icon
  set, a new mark and favicon (sources in `apps/ui/public/brand`), the
  namespace switcher and a live status dot. Below 1040 px it collapses to an
  icon rail. The overview adds keep rate, today against the weekly average,
  recall hit rate and recall latency, all derived from the existing API.
  Inside the desktop app (`data-desktop` on `<html>`) the sidebar and main
  pane reserve a 40 px title strip for the overlay title bar and the
  dashboard origin may start a window drag, nothing else. `?shell=desktop`
  and `?theme=light|dark` force those modes for screenshots. The light
  `--ui-fg-4` token darkened to reach 4.5:1 on the canvas; a test now checks
  the token contrast of both themes.
- Dashboard reads are faster. A request header, `x-memory-stale-ok: <secs>`
  (at most 60), lets the daemon answer the heavy reads (`/v1/overview`,
  `/v1/memories/counts`, `/v1/activity`, `/v1/ingest-queue/health`,
  `/v1/recalls`, `/v1/graph`) from a per-token, per-namespace cache with one
  computation shared by concurrent callers; any write clears it, and callers
  that do not send the header are unaffected. `GET /v1/recalls?view=summary`
  drops `context`, `seeds`, `walk` and `scores`. The dashboard persists its
  last overview reads for a day and shows them at once while revalidating,
  rounds the activity window so repeat reads share a cache key, and opens the
  activity page on the last 24 hours.

- Observing a turn is idempotent. A turn's id derives from its namespace,
  session, role, `observedAt` and text, so re-sending a session (a restarted
  run, a retried hook) adds no second observation, source turn, embedding or
  extraction. Identical text at a different `observedAt`, or in another
  session, is kept. A turn without `observedAt` is stamped with its arrival
  time and never matches an earlier one. `turnId` on `POST /v1/turns` and
  `turn_observe` is an optional idempotency key per session: it replaces the
  derived identity, and a repeated `turnId` is a no-op. A repeat with
  `flush` set still flushes. Duplicates stored before this change stay.
- Extraction no longer holds the state lock or a pooled Postgres connection
  while the model runs. A turn is buffered and a batch is read under the
  lock, the extraction runs unlocked behind a per-session in-process mutex,
  and the lock is taken again to drop the consumed turns. Extractions in
  flight are no longer capped by the 10-connection pool. A turn that arrives
  during an extraction stays buffered for the next batch, and a failed batch
  leaves the turns buffered before the failing request.
- `memory-ui` listens on port 8790 by default. 8788 is the daemon's ACLP
  endpoint (`listen_port` + 1), so the old default could not run next to it.
- The optional LLM rerank of recalled memories is removed: recall never calls a
  model. `MEMORY_RECALL_RERANK*` variables are ignored, a profile's
  `instructions.rerank` is accepted and unused, and journal entries that carry
  a `rerank` record still read.
- `graph_enabled` is removed: the graph is always on. Configs and stored
  settings that still carry it load, and the key is dropped on the next write.
- The decision model (`decision_*` settings, `MEMORY_DECISION_API_KEY`, the
  `memory doctor` decision check and the `memory init` decision prompts) and
  the `log_level` setting are removed; nothing read them. Configs and stored
  settings that still carry them load, and the keys are dropped on the next
  write.
- Settings and harness config are TOML. The runtime settings live in
  `<data_dir>/state/settings.toml` (same keys and values as the old
  `settings.json`, tables for nested values) and `memory install` writes
  `~/.memory/harness.toml` with `url`, `namespace` and `aclp_url`. The first
  start (settings) or install (harness) converts an existing `settings.json` or
  `harness.json` and keeps it as `settings.json.migrated` or
  `harness.json.migrated`; if both a TOML and a JSON file exist the TOML file
  wins. A legacy `harness.json` is still read until it is converted. Backups
  carry `settings.toml`, and a snapshot taken before this change is converted on
  restore. Errors now say `settings.toml is invalid`. Data and credential files
  (journals, ledgers, usage counters, token stores, the probe set) stay as they are.
- Internal: the settings tests assert invariants of the field table (dense and
  unique registries, defaults that pass their own validators, no key both live
  and legacy, defaults surviving a write and reparse) instead of hand-counted
  key totals, so adding a setting no longer breaks a count.

### Added

- Desktop app (`apps/desktop`): a Tauri 2 shell with a menu-bar status icon, the
  dashboard in the main window with an offline screen and a Start memory
  button, a global-shortcut quick recall popup, a hook probe window and a
  `desktop.toml` config. It is its own Cargo project outside the workspace and
  outside `check:all`; `pnpm check:desktop` checks it. The updater is wired but
  disabled until a signing key and endpoint exist.
- Session-aware prompt recall over ACLP. The endpoint accepts `workspace.changed`
  and reads `{cwd, root, repo, branch, date}` from `input.submitted`
  `structuredContent`; the recall query gains the session's repository and
  branch, and a follow-up with fewer than two meaningful words ("keep going")
  recalls with the session's last meaningful prompt.
- Workspace provenance. `turn_observe` and `recall_run` take an optional
  `workspace`; memories drawn from a turn record it in frontmatter, and recall
  ranks a memory from the caller's workspace 1.3 times higher (a boost, never a
  filter). The ACLP endpoint fills it from the session.
- Assistant replies over ACLP. The endpoint accepts `model.finished` and
  captures the text of a model step that called no tools as the assistant's
  turn, under the `message.received` observe switch.

### Removed

- Eight redundant MCP tools, folded into their neighbours (26 tools down to
  18). `memory_get_many` is `memory_get` with `ids`. `memory_count` is
  `memory_list` with `groupBy`, and `memory_changes` is `memory_list` with
  `since` or `until` and no `groupBy`. `system_health`, `system_overview` and
  `ingest_health` are `system_diagnostics` with `section` set to `health`,
  `overview` or `ingest`, and the tool is no longer admin only: each section
  keeps its own access check. `recall_probe_status` is `recall_diagnose` with
  only `jobId`, and `document_import_status` is `document_import` with only
  `jobId`. The standalone bridge's legacy aliases follow the folded tools
  (`health` is gone). REST routes are unchanged.
- The Hermes provider (`apps/hermes`) and `memory install hermes`, with its
  doctor checks, CI workflow and Python test step.
- Tiers: the local gate no longer refuses the
  `scope`, `owner`, `forceOwner` and `tier` request fields or the
  `x-memory-scope` header, and the MCP tools no longer special-case `private`.
  Stored settings that still hold `privateTiers` or an agent override `scope`
  load as before; the keys are dropped.
- Telegram and alarm delivery. The `telegram_bot_token`, `telegram_chat_id`,
  `telegram_thread_id`, `alarm_window_hours`, `alarm_baseline_days`,
  `alarm_cooldown_hours` and `alarm_duplicate_share` settings are gone, along
  with the alarm cooldown state, the `alarms` block of `ingest_health` and the
  alarm items of the overview. A stale backup now logs a warning, which shows in
  the health alerts; extraction errors are still journaled. `ingest_health`
  defaults to a 24 hour window with a 7 day baseline.
- The Redis cache. `cache_driver` takes `none` or `memory`; a config that still
  holds `redis_url` loads and the key is dropped, and one that sets
  `cache_driver = "redis"` is refused. `pnpm check:all` needs only the two
  PostgreSQL services.
- Upgrade shims for removed features. A stored `settings.json` is no longer
  converted from camelCase names, so a file written by a release before the
  snake_case rename must be loaded and saved by an intermediate release first;
  `memory install <harness>` no longer strips memory's earlier native hooks,
  loader plugins, `~/.memory/agents/native` modules or the stdio `memory` entry
  in `~/.config/aclp/servers.json`, and `memory doctor` no longer flags them.
  Remove any that remain by hand. The PostgreSQL store no longer drops the
  janitor's tables and triggers on open. Removed-feature keys in a config or
  settings file are still ignored, from one list.

### Fixed

- `POST /v1/recalls` no longer applies the prompt-time abstain floor
  (`recall_prompt_min_similarity`). The route built every request as the hook
  surface, so an API client or benchmark that asked a question the store holds
  nothing close to got an empty context (276 of 1,986 LoCoMo questions at the
  default 0.6). The route now has no prompt-time surface; a hook client that
  wants the floor sends `"surface": "hook"`. The ACLP endpoint and the MCP
  `recall_run` tool are unchanged: ACLP keeps the floor, MCP never had it.
- Buffered turns stranded by a restart or a failing model. The idle flush only
  covered sessions seen since startup, so a pending batch (`state/pending/*`)
  waited until that exact session observed again, and a failing extraction was
  retried every 60 s with no limit. On boot the daemon now registers pending
  batches opened in the last 24 h for the idle flush: the file name is a hash
  of `namespace`, a NUL and `sessionKey`, so the plain key is recovered from
  the ingest journal's `observed` entries and accepted only when it hashes to
  the file name. Older batches are left alone and counted in the boot log. The
  idle flush now extracts at most 8 buffers per tick and backs a failing key
  off with jitter (1, 2, 4 min, up to 30 min), parks it after 8 consecutive
  failures with one warning, and unparks it on the session's next observe or a
  restart.
- Prompt-time recall (the ACLP `input.submitted` request and the hook surface)
  returned its top candidates even when nothing stored was close to the
  prompt, so an unrelated prompt got unrelated context. Fused scores are
  normalised against the best hit, so they carry no absolute relevance. It now
  abstains when the closest memory's cosine similarity is under
  `recall_prompt_min_similarity` (default 0.6, set 0 to turn it off): no
  context and no memories are returned, the recall is still journaled with
  empty selections, and the response carries `abstained: {similarity, floor}`.
  Explicit recall (`memory_search`, `recall_run` without `harnessEvent`) is
  unchanged. With no vector evidence (no embeddings, still warming, embedding
  failed or over its budget) it never abstains. The floor is a cosine, so
  retune it if the embedding model changes. On a 13-prompt probe of the live
  store, the closest-memory cosine was 0.73 to 0.83 for prompts the store
  answers and 0.24 to 0.58 for the rest.

### Added

- The OpenClaw plugin registers a memory provider runtime for the memory slot:
  Gateway `memory.search`, `memory.get` and `memory.status` read the daemon's
  loopback REST API (`apiUrl`, by default the port below `aclpUrl`) with
  conservative owner-private authorization, and `before_compaction` flushes the
  session's buffered turns with `session.ended`. The host's `providerRuntime`
  is not in an OpenClaw release yet (on `main` after 2026.11.3), and older
  hosts ignore it.
- `memory doctor --probe-hooks` runs each installed command-style aclp hook (Claude
  Code, Codex, Cursor, Gemini CLI, Copilot CLI, Kiro CLI) with a synthetic
  `session.started` event under a scratch `ACLP_CONFIG_DIR`, so delivery to
  memory is judged from that run alone and nothing is stored. Plugin-style
  harnesses are checked statically. `--with-prompt` also sends a synthetic
  prompt and reports returned context.
- Source turns. Every observed turn is kept after the never-store screen, as a
  record with a stable id, its place in its session, role, date and text, and
  each extracted fact stores the turn it came from in `sourceTurnIds`. Recall
  packs those turns, their neighbours and turns that match the prompt
  themselves, inside the same token budget; `includeSource` (HTTP, MCP
  `recall_run`) or the `recall_include_source` setting turns it off. `memory sources backfill`
  rebuilds the records of an existing store from its ingest queue. Forgetting
  a memory, or purging one, removes every source turn that no remaining current
  memory cites, with its vectors; turns no memory ever cited stay. On LoCoMo
  the section lifted the score by 2.5 to 2.9 points overall (single-hop up,
  multi-hop down about 6 points, because the section takes up to half the
  budget).

- `memory install <harness>` installs hooks the ACLP way for every harness
  except OpenClaw. It removes memory's earlier native hooks, loader
  plugins and the earlier stdio `memory` entry in `~/.config/aclp/servers.json`
  (every other hook and server is kept), runs `aclp install <harness> --yes`,
  then registers memory with `aclp server add memory --url <aclpUrl> --harness
  <harness>` for `session.started`, `session.ended`, `input.submitted` and
  `tool.finished`. Re-running merges the harness into an existing `memory`
  registration and keeps the events the user switched off. It uses `aclp` on
  `PATH`, else `npx -y @superaligned/aclp@0.1.0`, and needs Node.js 22+. A
  remote memory server has no loopback ACLP endpoint, so the hook is installed
  and the registration is skipped with a message. `--dry-run` prints the exact
  commands and runs nothing but `aclp install --dry-run`. The installed hook
  fans each event out to every registered ACLP server with per-server and
  per-event consent.
- `memory doctor` checks `aclp status --json` (hook installed per harness) and
  `aclp server list --json` (memory registered for the harness, events shared),
  flags memory's own native hooks and the old adapter as superseded, and warns
  when Node.js or `aclp` is missing.
- `harness.json` carries `aclpUrl`, and `memory install` prints it as `aclp
  endpoint`.

### Changed

- Claude Code, Codex, OpenCode, OMP, Amp, Cline, Cursor, Gemini CLI, Copilot
  CLI, Kiro CLI and Devin CLI no longer run `memory hook`; their hooks come
  from `aclp install`.

### Removed

- Rule proposals: the advice built from repeated corrections, the
  `rule_proposals` MCP tool, `GET /v1/rule-proposals`, `memory export
  --proposals`, the dashboard's rule proposals panel and the proposals sweep and
  erase in the observe path, boot and `purge`. `memory purge` reports no
  `proposalsErased`. Existing `state/rule-proposals*.jsonl` files stay on disk
  unread and are no longer backed up. Corrections, `confirm` and `purge` remain.
- The `memory hook` command, the compiled native hook host, the bundled native
  plugin modules and the install planning that wrote them. Hooks installed by
  earlier releases stop working until `memory install <harness>` is run again,
  which strips them and installs the ACLP hook. `memory doctor` flags any that
  remain.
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
  Managed Cursor coexistence filters inherited memory Claude providers
  without disabling foreign hooks or falling back to a different account.
  Devin refuses conflicting inherited memory Claude hooks rather than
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

- Config moved from `memory.json` to `memory.toml` with snake_case keys
  (`dataDir` is now `data_dir`). There is no JSON fallback. To convert, rewrite
  the file as TOML, rename each key to snake_case and keep the 0600 mode. The
  Hermes provider file `$HERMES_HOME/memory.json` is now `memory.toml`.
- PostgreSQL (schema version 4) and SQLite (schema version 2) store the graph:
  `graph_nodes` holds one row per memory and `graph_edges` one row per declared
  link, both written in the memory's own transaction and deleted with it.
  Recall and `GET /v1/graph` assemble the graph from these rows rather than from
  every record's frontmatter. Opening an older store backfills the rows (about
  0.9 s for 26k memories on PostgreSQL, resumable if interrupted); an older
  engine then refuses the upgraded schema. The filesystem driver keeps no rows
  and derives the same facts from the records it already holds.
- The HTTP API is reshaped in place under `/v1`; the old paths no longer
  answer (breaking). Ids go in the path, the namespace only in `?namespace=`
  (a body `namespace` is refused), reads are `GET`:
  `POST /v1/turns` (was `/v1/observe`), `POST /v1/memories` (`/v1/write`),
  `GET|DELETE /v1/memories/{id}` (`/v1/get`, `/v1/forget`),
  `GET /v1/memories?q=` (`POST /v1/search`), `GET /v1/memories?ids=`
  (new batch get), `GET /v1/memories/counts` (`/v1/count`),
  `GET /v1/memories/changes` (`/v1/changes`), `POST /v1/memories/confirm`,
  `POST /v1/recalls` (`/v1/recall`), `GET /v1/recalls` (`/v1/recall-journal`),
  `POST /v1/recalls/feedback`, `POST /v1/recalls/diagnoses` and
  `GET /v1/recalls/diagnoses/{id}` (`/v1/diagnose`), `POST /v1/imports` and
  `GET /v1/imports/{id}` (`/v1/import`), `GET /v1/ingest-queue` and
  `GET /v1/ingest-queue/health` (`/v1/ingest-journal`, `/v1/ingest-health`),
  `PATCH /v1/settings` (`PUT`), `POST /v1/settings/connection-tests`
  (`/v1/connections/test`), `POST /v1/corrections/{id}/undo`,
  `POST /v1/purges`. `GET /v1/capabilities` is new.
- Every list answers `{items, nextCursor, total?}`; the `x-next-cursor`,
  `x-total-count` and `x-page-limit` headers are gone. Activity pages its
  events with one cursor and returns every session in the window.
- Errors answer `{error: {code, message}}` with stable codes
  (`invalid_request`, `not_found`, `cursor_invalid`,
  `not_available_on_edition`, ...); MCP errors carry the code in
  `error.data.code`.
- The ingest journal is the ingest queue everywhere: `memory ingest-queue`
  (was `memory journal`), MCP `ingest_queue` (was `ingest_journal`), and the
  `memory export` streams `--ingest-queue` and `--recalls`. Existing
  `ingest-journal.jsonl` files are read as before. A queue page reads from
  `since`, or a bounded window at the end of the file, instead of the whole
  file.
- MCP `memory_write` takes `sessionKey` and `structuredAttributes`; new MCP
  tools `system_diagnostics`, `system_overview`, `settings_get`,
  `recall_history`, `activity`, `rule_proposals`, `document_list` and
  `correction_undo`. `memory_get_many` answers `{items, missing}`.
- The graph payload uses `validAt` and `invalidAt`.
- `memory hook` posts to the daemon's ACLP endpoint (`aclpUrl`, or the port
  after a loopback `url`). A recalling prompt is one `input.submitted` request;
  observations are notifications.
- Claude Code, Codex and OpenCode run `memory hook` natively, like the other
  native integrations; reinstalling removes their earlier ACLP adapter hooks
  and plugins, and `memory doctor` flags any that remain.
- The OpenClaw plugin bundles `@superaligned/aclp` and posts to `aclpUrl`;
  the Hermes provider is a standard-library HTTP client of the same endpoint
  (`endpoint` in `memory.json`).
- The local browser UI is an always-3D graph with independent floating islands.
  Effect schemas and tagged failures validate API boundaries; TanStack Query,
  XState, TanStack Form and thin file routes own their respective lifecycles.
  The full 2D/3D graph and recall dashboard belongs to EE.
- The OSS repository is private and has no tagged binary releases. Build from
  this private checkout using the source commands in `README.md`.
- Rewrote the README around the current CLI, storage choices and local graph.
- Direct runtime crates are capped at the measured 23.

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

- `GET /v1/digest`, `GET /v1/traffic`, `POST /v1/ingest-journal/keep` and the
  refused-fact `factIndex`, `GET /v1/import-sources` (now a `capabilities`
  field) and `GET /v1/alerts` (now the `alerts` section of `GET /v1/health`).
- `memory aclp serve`, the vendored ACLP 0.1 Rust SDK, the generated ACLP hook
  adapters and their stdio registry. The `aclp` crate comes from crates.io.
- The janitor and `maintain`: the scheduled and on-demand curation pass
  (deduplication, archival, supersession, entity merges, derived summaries),
  its job queue, ledger, leases, budgets, proposals and posture,
  `memory janitor`, `memory maintain`, `POST /v1/maintain`, `/v1/janitor/*`,
  `POST /v1/restore`, the `system_maintain` MCP tool, the `maintain`
  capability, the recall response's `janitor` notice, the overview and
  settings janitor fields and the dashboard's janitor views. Configs and settings files that still carry
  `retentionArchiveDays`, `retentionProtectedCategories`,
  `maintenanceProposalOnly`, `janitorSchedule`, `janitorMode` or
  `janitorBudget` load and drop them. Opening a PostgreSQL store drops the
  `janitor_jobs` and `janitor_watermarks` tables, the dirty-memory trigger and
  function under both names, and the janitor's entity indexes. Existing
  derived, archived and superseded memories stay as data; corrections,
  `confirm` and `purge` remain.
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
  UI, CLI, HTTP and MCP surfaces. MCP now advertises 21 tools instead of 26; the 18 legacy aliases are
  unchanged. Ordinary memory capture, recall and procedure-category memories
  remain.
