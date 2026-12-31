# Configuration

## Cheatsheet

`superaligned init` writes `~/.superaligned/config.toml` with `database_url` and `listen_port`:

```toml
database_url = "postgres://memory:...@127.0.0.1:54329/superaligned"
listen_port = 8787
```

```bash
superaligned init
superaligned config show
superaligned start
superaligned status
superaligned doctor
superaligned tidy
```

- `superaligned init`: interactive setup on this computer or in Superaligned Cloud, writing `~/.superaligned/config.toml` and `worker.toml` (pass `--yes` for local defaults).
- `superaligned config show`: the settings a person changes most; `--all` shows every setting.
- `superaligned start`: run Superaligned in the background; `superaligned start --here` runs the server in this terminal.
- `superaligned status`: where memories are kept, what runs, and whether embeddings are on.
- `superaligned doctor`: check the local setup.
- `superaligned tidy`: confirm what was learned more than once, join repeats and playbooks that are the same, pause what is out of date, and offer to erase leftovers and join playbooks that are alike.

Every config file of a local install is TOML:

- Engine config: `config.toml` (default `./config.toml` or `~/.superaligned/config.toml`, override with `--config <path>` on any command). A `~/.superaligned/bfm.toml` left by a release before 0.6 is renamed to `~/.superaligned/config.toml` when that file is absent, and a background service still pointing at it is reinstalled with the new path on the next `superaligned update` or `superaligned start --again`; a `./bfm.toml` in the working directory is no longer read, so rename it to `config.toml` or pass `--config`.
- Worker config: `~/.superaligned/worker.toml` (override with `--worker-config <path>` or `SUPERALIGNED_WORKER_CONFIG`). Set `holdout_rate` (off by default, at most `0.5`) to withhold injected context from that share of sessions and compare them with treated sessions in `superaligned events usage`, and set `usefulness_signal = false` (`SUPERALIGNED_USEFULNESS_SIGNAL=false`) to disable per-session `memory.usefulness` verdicts. Manage retrieval, mid-turn injection, deduplication, and async curator settings with `superaligned config show|enable|disable|set|reset`; see [worker.md](worker.md#configuration) for every key. Graph routing and workspace scoping follow the [memory scope model](memory-scope.md).

The CLI also stores the selected active graph name in `~/.superaligned/graph` (set via `superaligned graph use <name>` or `superaligned graph create <name> --use`, overridden by `SUPERALIGNED_GRAPH` or `--graph <name>`). Client CLI calls also read `SUPERALIGNED_URL` and `SUPERALIGNED_TOKEN` from the environment. Settings live in `config.toml`, `worker.toml`, and the environment only.

## Diagnostics (`superaligned doctor`)

`superaligned doctor` checks `config.toml`, registered MCP harnesses (`superaligned`, `superaligned-local`, `memory`, or an entry left by an earlier release), installed ACLP lifecycle hooks, the ACLP server registry (`~/.config/aclp/servers.json`) and credentials, and the `aclp-hook` binary version. It also verifies PostgreSQL binaries, cluster version, and database connectivity and storage schema version (read-only), background service status (`launchd` on macOS and `systemd` user units on Linux), and `superaligned-worker` health (`/healthz`), whether learning works (last learned session, waiting and failed sessions, the last problem and its fix), routed graph status, and worker logs. Pass `--fix` to install missing local PostgreSQL 18 binaries and create or migrate the storage schema. Any failure exits 1.

## Schemas

Each named graph in Superaligned is isolated in its own PostgreSQL schema and has its own versioned schema of node and edge types. When a graph is created via `POST /v1/graphs`, you bind its schema to `"default"`, `"none"` (schema-free), `"metamodel"`, or another graph (`{"graph": "<name>", "revision": <n>}`). After creation, inspect or replace any graph's schema via `superaligned graph schema show|import` (YAML) or `GET /v1/graphs/{graph}/schema` and `POST /v1/graphs/{graph}/schema/import` (HTTP JSON); see [schemas/README.md](schemas/README.md) and [api.md](api.md#schemas).

At startup Superaligned imports the bundled `default` schema into a graph stored as `ontology_default`, if it is absent, and binds the `default` graph to it. It defines:

- **10 categories:** `fact`, `decision`, `preference`, `commitment`, `relationship`, `principle`, `moment`, `skill`, `procedure`, `correction`.
- **7 entity prefixes:** `person`, `project`, `company`, `agent`, `tool`, `topic`, `resource`.
- **2 composite structure types:** `playbook` (`role: composite`) and `step` (`role: composite_item`).
- **2 auxiliary node types:** `turn`, `alias`.
- **14 edge types:** `about`, `co_occurs`, `supports`, `contradicts`, `elaborates`, `corrects`, `relation`, `source`, `part_of`, `depends_on` (`role: dependency`), `starts_at` (`role: entry`), `next` (`role: sequence`), `on_failure` (`role: recovery`), and `guarded_by` (`role: guard`). The engine manages `supersedes` internally to track replacements.

No built-in type is locked: import a replacement or extension into `ontology_default` or any other schema graph at runtime. In addition to node and edge types, a schema document can declare programmable kernel mechanisms:

- **`channels`:** recall channels in `subgraph_chain`, `subgraph_bag`, `pinned`, or `alerts` mode (selectable at recall time via `channels` and matched via `contextTags` against declared `context_fields`, and inspectable via `GET /v1/internal/graphs/{graph}/structures`).
- **`rules`:** transitive reactive propagation rules firing on `node_closed`, `node_retracted`, `node_superseded`, and `edge_added`.
- **`lifecycle_rules`:** consolidation rules transitioning idle nodes based on property conditions and `idle_days_gt`.
- **`signals`:** atomic event-folding handlers (`inc`, `set`, `clear`, `ewma`, `attach_edge`, `patch_item`) triggered by `POST /v1/graphs/{graph}/events`, MCP `emit_event`, or `superaligned events emit`. `inc` accepts optional `per_session: true` to count only the last event of a session. `patch_item` replaces the item property by default and accepts optional `append: true` to append distinct non-empty string values joined with `" | "` (trimmed, deduplicated case-insensitively, keeping the newest 5 entries) without writing when unchanged.
- **Extraction metadata:** per-type `extract_guidance` and `upsert_by` keys on `node_types` steer workers and agents during extraction and deduplication; the engine enforces `upsert_by` on composite roots, so re-extracting a playbook with the same name and workspace patches it instead of adding a duplicate.

The composite shorthand (`role: composite`, `role: composite_item`, and composite edge roles) remains fully backward-compatible: whenever a schema omits explicit `channels`, `rules`, `lifecycle_rules`, or `signals`, the engine synthesizes the default playbook channel, staleness rule, dormancy rule, and `playbook.*` signals automatically. The synthesized `playbook.failed` and `playbook.recovered` signals use `patch_item` with `append: true` on `on_failure`, so reported recoveries add to a step's `on_failure` guidance (deduplicated, newest 5 entries) instead of overwriting it. Set `extract: false` on all `role: composite` root types to disable worker auto-extraction while keeping manual storage/recall, or omit `role: composite` and `channels` (or use `schema: "none"`) to disable structured channels on that graph. Individual recall requests and the worker can also opt out via `includePlaybooks: false` / `include_playbooks = false`.

## Agent nudges

Superaligned tells agents when to use memory in four places. Each one is short and can be switched off:

| Nudge                                                                                                                                                                                                                                      | Default | Flag                                                                                                    |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------- | ------------------------------------------------------------------------------------------------------- |
| Rules block written by `superaligned connect <agent>` (for example `~/.claude/rules/superaligned.md`): five lines on when to call `recall`, `search`, `remember`, `correct`, and `playbook_report`                                         | on      | `superaligned connect <agent> --no-rules` skips it; `superaligned disconnect <agent>` removes it        |
| Session-start orientation block from the worker, with the same triggers                                                                                                                                                                    | on      | `session_instructions` in `worker.toml` (`--session-instructions`, `SUPERALIGNED_SESSION_INSTRUCTIONS`) |
| Saved rules in the session-start context: up to 10 `principle`, `preference` and `correction` memories, workspace first, then global, about 400 estimated tokens                                                                           | on      | `session_rules` in `worker.toml` (`--session-rules`, `SUPERALIGNED_SESSION_RULES`)                      |
| Session-start memory index: names of active playbooks for the workspace and global ones plus up to 3 workspace decisions, from the routed graph and `default_graph`, at most 150 estimated tokens, steps loaded on demand through `recall` | on      | `playbook_index` in `worker.toml` (`--playbook-index`, `SUPERALIGNED_PLAYBOOK_INDEX`)                   |
| Claude Code skills from verified playbooks                                                                                                                                                                                                 | off     | Run `superaligned playbook export [--min-verified 1] [--out .claude/skills] [--project <name>]` by hand |

The MCP descriptions of the tools say what each one is for and when to use it. They are part of `tools/list` and have no switch.

`export-skills` writes `<out>/<name>/SKILL.md` for each active playbook verified at least `--min-verified` times: frontmatter `name` and `description` (from the playbook intent), numbered steps with their verify, guard, and on-failure lines, and the `playbook_report` call to make afterwards. It overwrites only files it wrote before and skips a second playbook with the same name.

## Logging

`log_level` is `error`, `warn`, or `info` (default `info`); `SUPERALIGNED_LOG_LEVEL` overrides it. Output is one JSON object per line with `ts`, `level`, `component`, and `msg`. Each HTTP request logs a `request` line, except a successful `GET` or `HEAD`, with `method`, `route` (template, never raw URL), `status`, `latency_ms`, `request_id` (taken from `x-request-id` if valid, otherwise generated and echoed back), `trace_id`, and `span_id` (from W3C `traceparent`, generated when absent or invalid, and echoed back on the response). The background services write to `server.log` and `worker.log` in `~/.superaligned/logs/`. Each service checks its log once a minute and keeps the newest 2.5 MiB when the file is over 5 MiB.

## Storage

Superaligned stores everything in the PostgreSQL database named by `database_url`, which is required. Plain PostgreSQL is all it needs; no extra extensions are required.

Locally, `superaligned init` provisions plain PostgreSQL 18 under `~/.superaligned/` by default (Docker-free), or pass `--docker` to run PostgreSQL in Docker (container `superaligned-postgres`, volume `superaligned-pg`, `127.0.0.1:54329`; a `bfm-postgres` container from a release before 0.6 is renamed and keeps its `bfm-pg` volume, while a leftover `bfm-pg` volume without its container is not reused) and writes `database_url`. Everywhere else, pass `--database-url <url>` or set `database_url` to your server's URL.

Both local setups use role `memory` and database `superaligned`. A local cluster or container left by a release before 0.6 has role `bfm` renamed to `memory` and database `bfm` renamed to `superaligned`; Superaligned Desktop's `superaligned` role is never renamed, but its `superaligned` schema lives in the same database and moves with it. Desktop releases that fall back to the fixed role `bfm` and database `bfm` cannot use that fallback once the names change, so update Superaligned Desktop to a release that accepts role `memory` and database `superaligned` before or together with this upgrade. PostgreSQL renames a database only while no other session uses it, so when another client such as Superaligned Desktop is connected, `superaligned start --here` keeps using `bfm` and tries again on its next start, for both the managed cluster and the container. Once the role or database is renamed, `superaligned start --here` rewrites only `database_url` in `config.toml` to the new names and keeps the rest of the file.

| Key                    | Default | Meaning                                                                          |
| ---------------------- | ------- | -------------------------------------------------------------------------------- |
| `pg_pool_max`          | `10`    | Largest PostgreSQL connection pool, 4 to 1000; read-only                         |
| `http_max_connections` | `64`    | Open HTTP connections `superaligned start --here` accepts, 1 to 65535; read-only |

`superaligned-server` (the Docker image binary) reads environment variables instead of a config file. Secrets are `SUPERALIGNED_DATABASE_URL` and `SUPERALIGNED_ADMIN_TOKEN`. See [self-hosting.md](self-hosting.md) for the container deployment guide.

| Variable                             | Key                         | Default               |
| ------------------------------------ | --------------------------- | --------------------- |
| `SUPERALIGNED_LOG_LEVEL`             | `log_level`                 | `info`                |
| `SUPERALIGNED_LISTEN_ADDRESS`        | `listen_address`            | `0.0.0.0`             |
| `SUPERALIGNED_LISTEN_PORT`           | `listen_port`               | `8787`                |
| `SUPERALIGNED_AUTH_MODE`             | `auth_mode`                 | `none`                |
| `SUPERALIGNED_PUBLIC_URL`            | `public_url`                | none                  |
| `SUPERALIGNED_ALLOWED_HOSTS`         | `allowed_hosts`             | none                  |
| `SUPERALIGNED_PG_POOL_MAX`           | `pg_pool_max`               | `10`                  |
| `SUPERALIGNED_HTTP_MAX_CONNECTIONS`  | `http_max_connections`      | `64`                  |
| `SUPERALIGNED_PROJECTION_MEMORY_MB`  | `projection_memory_mb`      | `4096`                |
| `SUPERALIGNED_VECTOR_MEMORY_MB`      | `vector_memory_mb`          | `512`                 |
| `SUPERALIGNED_EMBEDDINGS_MODE`       | `embeddings.mode`           | `off`                 |
| `SUPERALIGNED_EMBEDDINGS_BASE_URL`   | `embeddings.base_url`       | by mode               |
| `SUPERALIGNED_EMBEDDINGS_MODEL`      | `embeddings.model`          | none                  |
| `SUPERALIGNED_METRICS_ADDRESS`       | `telemetry.metrics_address` | none                  |
| `OTEL_EXPORTER_OTLP_ENDPOINT`        | `telemetry.otlp_endpoint`   | none                  |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | —                           | none                  |
| `OTEL_EXPORTER_OTLP_HEADERS`         | —                           | none                  |
| `OTEL_SERVICE_NAME`                  | `telemetry.service_name`    | `superaligned-server` |
| `OTEL_RESOURCE_ATTRIBUTES`           | —                           | none                  |
| `OTEL_TRACES_SAMPLER_ARG`            | `telemetry.sample_ratio`    | `1.0`                 |
| `OTEL_SDK_DISABLED`                  | —                           | `false`               |

`SUPERALIGNED_LOG_LEVEL`, `SUPERALIGNED_METRICS_ADDRESS`, and the `OTEL_*` variables override `config.toml`; the remaining `SUPERALIGNED_*` variables apply when `superaligned-server` builds its configuration from the environment. An empty or whitespace-only value counts as unset.

Superaligned keeps its engine catalog tables in schema `memory` (override with `?schema=<name>` in `database_url`) and creates an isolated PostgreSQL schema per named graph, `memory_g_<name>`, so a graph name is at most 54 bytes. On first start with the default schema, a database still on the pre-0.6 layout has schema `bfm` and its `bfm_g_<name>` graph schemas renamed to `memory` and `memory_g_<name>` in one transaction; other schemas in the database, such as Superaligned Desktop's `superaligned`, are left untouched. The rename refuses, changing nothing, if schema `memory` or a `memory_g_<name>` schema already exists or a graph name would exceed PostgreSQL's 63-byte schema name limit. The database role must own schema `bfm` and every `bfm_g_<name>` schema and hold `CREATE` on the database; otherwise the server refuses to start and names the schema: transfer ownership with `alter schema bfm owner to <role>`, or keep the old layout with `?schema=bfm`. Stop every pre-0.6 server, worker and `bfm` service before you start 0.6 or run `superaligned doctor`, because either one performs the rename and an old server left running fails its queries and can recreate an empty `bfm` schema.

## In-memory projection cache

Recall and graph reads serve the current revision of each graph from an in-memory per-graph projection (records, lexical index, facts, and graph topology). Each graph builds and refreshes independently.

| Key                    | Default | Meaning                                                                                  |
| ---------------------- | ------- | ---------------------------------------------------------------------------------------- |
| `projection_memory_mb` | `4096`  | Megabytes of projections kept in memory across all graphs, 1 to 1048576; read-only       |
| `vector_memory_mb`     | `512`   | Megabytes of embedding vectors kept in memory across all graphs, 1 to 1048576; read-only |

512 megabytes hold about 165,000 vectors of 1,536 numbers. The vectors of a graph that does not fit are read from the database on each recall.

When total estimated projection memory exceeds the budget, the least recently used graph's projection is evicted and rebuilt on its next read. The keyword search index of a graph (`search`, `/search/lexical`) is not part of this budget; it leaves memory 15 minutes after the last search and is built again by the next one. Historical `revision` reads are answered directly from PostgreSQL without building an in-memory projection.

## Optional semantic embeddings

Semantic embeddings are strictly optional and disabled by default (`enabled = false`). Vectors are stored as packed `f16` `BYTEA` rows in PostgreSQL. When the database offers the `vector` extension, the server installs it, mirrors each vector into a `halfvec` column and searches a per-model HNSW index. Otherwise, including the bundled PostgreSQL used by the CLI and Desktop, the server keeps the vectors of recently searched graphs in memory, reloads what changed and scores them exactly, so plain PostgreSQL 18 is enough. Nothing needs configuring either way. Vector hits are fused with BM25 under a semantic cosine similarity floor. Memories and named entities are both embedded in the background: after a save the server looks for missing vectors among the changed memories, and it checks the whole graph at start and every 10 minutes. Any timeout or unreachable endpoint fails open to pure BM25. The provider embeds the query while the server searches by keyword. Each open graph also keeps the vectors of its last 128 query texts in memory for up to an hour, so a repeated text needs no provider call. The texts themselves are not kept, only a hash of each.

Configure via `superaligned init --embeddings ollama|openai`, `superaligned config embeddings setup`, or `[embeddings]` in `config.toml`:

```toml
[embeddings]
enabled = true
mode = "ollama"
base_url = "http://127.0.0.1:11434/v1"
model = "qwen3-embedding:0.6b"
min_cosine = 0.48
timeout_ms = 20000
```

With `mode = "ollama"`, Ollama must be running and must have the model:

```bash
# Install Ollama from https://ollama.com/download, then:
ollama pull qwen3-embedding:0.6b
superaligned init --embeddings ollama
superaligned doctor
```

- The model is a 639 MB download. While loaded it uses about 1.1 GB of memory, and Ollama unloads it after 5 idle minutes.
- `superaligned init --embeddings ollama` checks both. In a terminal it offers to download a missing model. With `--yes` or without a terminal it prints the `ollama pull` command and downloads nothing.
- If `config.toml` already exists, use `superaligned config embeddings setup --mode ollama --restart` instead of `init`. It checks both too and never downloads.

Settings:

- `mode`: `"off"`, `"ollama"`, or `"openai"`.
- `base_url`: Ollama or any OpenAI-compatible `/v1` endpoint.
- `model`: embedding model name (default local model: `qwen3-embedding:0.6b`).
- `dimensions`: optional Matryoshka dimension cap (`16` to `4096`).
- `timeout_ms`: optional time limit for embedding one query (`20000` ms default, with bounded retries on transient failures). A recall waits at most 2.5 seconds of it and then answers by keyword. The provider call goes on, so a model that is still loading is ready for a later prompt.
- `min_cosine`: semantic similarity floor in `[0.0, 1.0]` (`0.48` default for `qwen3-embedding`, `0.38` for other models).

Set `SUPERALIGNED_EMBEDDINGS_API_KEY` (or `embeddings.api_key` in mode-600 `config.toml`) when using a remote authenticated endpoint. `superaligned-server` turns embeddings on when `SUPERALIGNED_EMBEDDINGS_MODE` is set to anything but `off`. Manage toggles and background backfill with `superaligned config enable|disable embeddings` and `superaligned config embeddings status|setup|backfill|rebuild|clear`.

## Asynchronous learning

Asynchronous learning (1-shot explicit corrections and constraints, inferred candidate corroboration, automatic supersession and contradiction handling, background consolidation, and type-specific decay curves) is configurable and toggleable via `superaligned config` across `~/.superaligned/config.toml` and `~/.superaligned/worker.toml`:

```toml
[learning]
enabled = true
type_decay = true
candidate_filtering = true
contradiction_suppression = true
corroboration_threshold = 2
dormancy_days_ephemeral = 14.0
dormancy_days_code = 28.0
```

- `dormancy_days_code`: days before an unused memory that names repository files goes dormant (`28.0` default, `0` turns it off). Recall, `get`, or confirming the memory (`update` with `confirm: true`, the Keep action) resets the clock. The worker also hides a memory whose named file or symbol is gone from the session's repository and marks it dormant with a `dormantReason`.

Toggle the full subsystem with `superaligned config disable learning --restart` / `superaligned config enable learning --restart` (or set `SUPERALIGNED_LEARNING_ENABLED=false`), or toggle individual pieces (`learning-corrections`, `learning-confirm`, `learning-tidy`, `learning-fade`). Run the clean-up yourself with `superaligned tidy [--dry-run]`.

## Observability (`[telemetry]`)

Prometheus metrics and OpenTelemetry OTLP/HTTP JSON trace export are configurable in `config.toml` under `[telemetry]` or via standard environment variables (`SUPERALIGNED_METRICS_ADDRESS` and `OTEL_*`):

```toml
[telemetry]
metrics_address = "127.0.0.1:9464"
otlp_endpoint = "http://127.0.0.1:4318"
service_name = "superaligned-server"
sample_ratio = 1.0
```

- `metrics_address`: optional dedicated Prometheus scrape listener (`ip` or `ip:port`, default port `9464`). Serves only `/metrics`, `/healthz`, and `/readyz`. `GET /v1/metrics` on the main port is always available (admin-scoped in `tokens` mode, open on loopback in `none` mode).
- `otlp_endpoint`: optional OTLP/HTTP base URL for trace export (appends `/v1/traces`). Override with `OTEL_EXPORTER_OTLP_ENDPOINT` or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`. Pass collector authentication headers via `OTEL_EXPORTER_OTLP_HEADERS` (never written to config files or logs).
- `service_name`: OpenTelemetry `service.name` resource attribute (default `"superaligned-server"`).
- `sample_ratio`: parent-based root trace sampling ratio in `[0.0, 1.0]` (default `1.0` when an OTLP endpoint is configured).

See [self-hosting.md](self-hosting.md#observability) for Docker Compose and Prometheus/Jaeger setup.

## Authentication

| Key         | Default | Meaning                                                                               |
| ----------- | ------- | ------------------------------------------------------------------------------------- |
| `auth_mode` | `none`  | `none` or `tokens`; read-only                                                         |
| `users`     | none    | Accounts in `tokens` mode, one `[[users]]` table each; read-only                      |
| `tokens`    | none    | Bearer tokens in `tokens` mode, one `[[tokens]]` table each; stored as SHA-256 hashes |

`auth_mode = "none"` admits every caller as the local administrator and is allowed only on loopback `listen_address`.

`auth_mode = "tokens"` requires `Authorization: Bearer <token>` on every `/v1` and `/mcp` request (`/healthz` and `/readyz` stay unauthenticated), and allows non-loopback binds.

Tokens carry:

- `catalog`: optional list of catalog-wide scopes (`"admin"`, `"graph-create"`).
- `grants`: per-graph scope map (`"*"` for all graphs, or specific graph names) with scopes from `["read", "write", "lifecycle", "schema-admin", "erase"]`.
- `delegate`: optional boolean (`true` allows service tokens to pass `Superaligned-On-Behalf-Of`).

```toml
auth_mode = "tokens"

[[users]]
id = "ada"
name = "Ada Lovelace"
kind = "user"
email = "ada@example.com"
disabled = false

[[tokens]]
id = "ada-laptop"
user = "ada"
hash = "<64 hex characters>"
catalog = ["admin", "graph-create"]
grants = { "*" = ["read", "write", "lifecycle", "schema-admin", "erase"] }
revoked = false

[[users]]
id = "extractor"
name = "Extraction Service"
kind = "service"

[[tokens]]
id = "extractor-1"
user = "extractor"
hash = "<64 hex characters>"
grants = { default = ["read", "write"] }
delegate = true
```

In `[[users]]`, `id` uses 1 to 64 lowercase letters, digits, `_`, or `-` (never `local`), `kind` is `"user"` or `"service"`, and `email` and `disabled` are optional. In `[[tokens]]`, `hash` is the 64-character hex SHA-256 of the bearer token.

Generate a token and hash with `token="$(openssl rand -hex 32)"` and `printf %s "$token" | shasum -a 256`. At least one active token of an enabled user must hold `catalog = ["admin"]`.
