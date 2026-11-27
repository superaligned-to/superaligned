# Configuration

## Cheatsheet

```toml
# ~/.bfm/bfm.toml
storage_driver = "postgres-embedded"    # or "postgres" with database_url
listen_port = 8787                      # ACLP listens on listen_port + 1
embedding_driver = "openai-compatible"  # or "none" for keyword-only recall
embedding_model = "text-embedding-3-small"
llm_base_url = "https://api.openai.com/v1"  # any OpenAI-compatible endpoint
model_fast = "gpt-5.5"                  # extraction
backup_driver = "none"                  # or "filesystem"
```

```bash
bfm init                        # write bfm.toml
bfm doctor                      # check service, models and hooks
bfm backup now                  # snapshot
bfm ingest-queue stats          # work waiting for extraction
```

All keys and defaults: [docs/configuration.md](docs/configuration.md).

MIT licensed. See [LICENSE](LICENSE).

Every config file of a local install is TOML: `bfm.toml` (the install), `~/.bfm/harness.toml` (where agent hosts reach the daemon) and the profile files in `~/.bfm/profiles/`. Settings live in `bfm.toml` and the environment only; a store that still holds a settings document from an earlier version refuses to start and prints the lines to copy into `bfm.toml`.

`bfm doctor` makes no inference or embedding call. It prints the provider; for a harness CLI that is the binary it found and the version the binary reports, and a missing binary is an error. For every text route (extraction and judge, shown once when they share a model) and the embedding model it prints `configured, not verified`: the configuration is there, but nothing has proved the model works. Service readiness is not proof of extraction or embedding readiness. The state is computed from the effective config each run, so changing a model never inherits an earlier success.

`bfm doctor --verify` is the opt-in check. It first prints one line per route with the number of calls, the model, the destination (`local` or `remote (<host>)`) and the billing (`none`, `API key` or `unknown`), plus `synthetic input only; nothing from your memories or files is sent`. It then makes one call per unique route, one after the other: a text route must answer a fixed synthetic note with JSON shaped `{"facts":[{"text":...}]}`; the extraction route also gets one tools request, except with a harness provider, where the route is one call through the CLI and the line shows the CLI and your login in place of the host and the key; the embedding route embeds one fixed sentence and must return finite values of the configured `embedding_dimensions`. Each route ends as `verified`, `failed (<kind>)` or `configured, not verified`, and any failure exits 1. `--verify --rate` adds a 5-call sustained-rate sample. Nothing is changed, re-routed or re-embedded.

| Failure kind   | Meaning                                                 | Fix                                                                               |
| -------------- | ------------------------------------------------------- | --------------------------------------------------------------------------------- |
| `config`       | 404, unknown model, bad URL or an unresolvable route    | Check `llm_base_url` and the model name, or run `bfm init`.                       |
| `credentials`  | 401 or 403, not signed in, bad API key                  | Check the key or sign in again; setup does not change it.                         |
| `unavailable`  | connection refused, timeout, 5xx                        | Start or reach the service and run `bfm doctor --verify` again.                   |
| `incompatible` | answer is not the JSON task, tools refused, wrong width | Pick a model that follows JSON instructions and supports tools, or fix the width. |
| `throttled`    | 429 or a quota message                                  | Wait and run `bfm doctor --verify` again.                                         |

Errors pass through the log scrubber, so a key in a provider message is masked.

Manual smoke test of `--verify` without a real provider: put a scratch `bfm.toml` in a temp directory with `llm_base_url = "http://127.0.0.1:9099/v1"`, `llm_api_key = "test"` and `embedding_driver = "none"`, serve any local fake OpenAI-compatible endpoint on that port (one that answers chat completions with `{"facts":[{"text":"standup is at 10am"}]}` and accepts a tools request), and run `bfm --config <tmp>/bfm.toml doctor --verify`. Point `llm_base_url` at a closed port to see `failed (unavailable)`.

Optional disposable end-to-end check, never run during install or against private data: use a scratch `bfm.toml` with its own `data_dir` and a spare listen port, start `bfm serve --config <scratch>/bfm.toml`, send one synthetic turn with `bfm ingest --kind turn --config <scratch>/bfm.toml` (or `bfm doctor --probe-hooks --with-prompt`), wait for the idle flush to run extraction, check `bfm memories` and a recall as in [api.md](api.md), then stop the server and delete the scratch directory. That makes real extraction and embedding calls, so it bills like any other run.

`bfm doctor --probe-hooks` goes further than the static checks: it runs each installed harness's real aclp hook command with a synthetic `session.started` event in a scratch aclp config, and reports whether the event was delivered to BFM. Plugin-style harnesses (OpenCode, OMP, Amp, Cline) run inside their host, so they are checked statically (the plugin file and a Node import of the aclp runtime). Add `--with-prompt` to also send a synthetic prompt and report whether context came back; that records one synthetic turn in the ingest log, which the idle flush sends to extraction.

## Models

`llm_provider` names where inference comes from. Any other value is refused when the config loads.

- `openai` (default): one OpenAI-compatible endpoint, set by `llm_base_url` and `llm_api_key`. OpenAI, a gateway, a hosted provider and a local Ollama (`http://127.0.0.1:11434/v1`) all work.
- `claude-code`, `codex`, `opencode`, `agy`, `pi`: the coding harness CLI you are already signed in to (`claude`, `codex`, `opencode`, `agy`, `pi`).

A harness provider runs the CLI headless, one process per completion, with the CLI's own tools switched off, in a new empty temporary directory that is removed afterwards. The prompt goes in on stdin. The process inherits the environment without `BFM_LLM_API_KEY`, `BFM_EMBEDDING_API_KEY` and `BFM_DATABASE_URL`. BFM still runs the extraction tool loop: each turn asks the CLI for one JSON object holding either tool calls or the final text. `llm_base_url` and `llm_api_key` are not read.

`llm_command` is the path to the binary; when unset, the binary is found on `PATH`. `model_fast`, `model_deep`, `extraction_model` and `judge_model` are passed as the CLI's model flag; when none is set, the CLI uses its own default model. `llm_timeout_ms` is the longest one process may run before it is killed, and `llm_concurrency` is how many run at once.

Harness CLIs do not embed, so configure embeddings separately or set `embedding_driver = "none"`. OpenCode still loads your plugins and MCP servers, with every permission denied, and Antigravity (`agy`) keeps its tool list but runs in `strict` mode with every file, URL, command and MCP action denied. The `codex` and `pi` flags follow their documentation and have not been run against the real CLIs.

Extraction and the durability judge use `model_fast` unless a key below overrides it.

| Key                | Values     | Default      |
| ------------------ | ---------- | ------------ |
| `extraction_model` | model name | `model_fast` |
| `judge_model`      | model name | `model_fast` |

Extraction runs tool calls, so its model must support them. Embeddings are configured separately and are not affected.

## Profiles

Profiles define the vocabulary BFM uses for extraction, memory writes, and links: entity prefixes, memory categories, and edge types. They can also give the extraction and judge models short instructions. Set the base profile and any overlays in `bfm.toml`:

```toml
default_ontology = "default"
profiles = ["coding", "org"]
```

If you omit `default_ontology`, BFM uses `"default"`. If you omit `profiles`, BFM loads no overlays.

Namespaces were removed: there is one memory pool. A config that still has `namespaces` or `default_namespace` fails to load. Delete both keys and move the profile ids to `profiles`. A store that holds data under another namespace is refused at start, with the statements that rename it.

| Profile   | Entity types                                | Categories              | Edges                                   |
| --------- | ------------------------------------------- | ----------------------- | --------------------------------------- |
| `coding`  | module, file, service, library, ticket      | `fix_pattern`, `gotcha` | `depends_on`, `affects`, `owned_by`     |
| `product` | goal, metric, feature, customer, competitor | `assumption`, `finding` | `measured_by`, `serves`, `requested_by` |
| `org`     | team, role, vendor                          | `policy`                | `member_of`, `holds`, `owns`            |

BFM loads the base first, then the overlays in order. Later definitions with the same name win within each group: categories, entity prefixes, memory edges, and entity relations. A memory edge and an entity relation can share a name. Instructions are joined in order. If the base also appears in `profiles`, BFM applies it only at the base position. Duplicate IDs within `profiles` are errors. Some presets need types from another profile: `coding` and `org` reference `person`, which `default` defines.

The bundled `default` profile defines:

- **10 categories:** `fact`, `decision`, `preference`, `commitment`, `relationship`, `principle`, `moment`, `skill`, `procedure`, `correction`.
- **4 entity prefixes:** `person`, `project`, `company`, `agent`.
- **7 edge types:** `about`, `co_occurs`, `supports`, `contradicts`, `elaborates`, `corrects`, `relation`. The engine manages `supersedes` separately to track replacements.

Set `default_ontology` to another profile ID to replace the bundled base, or to `"none"` to skip only the base. With `"none"` and no overlays, BFM runs without a schema. When no categories are defined, writes accept any well-formed category name. Direct writes still use the documented link kinds, even with no ontology. Custom memory edge kinds can be used by extraction; only the engine can create `supersedes`.

An entity relation defines `from` and `to` prefixes. A memory edge declares a `role` instead: `link` for an ordinary link, `contradiction` for a disagreement, `mention` for the edge a memory creates to its entity, or `thread` for edges between nearby memories in a thread. An overlay can change a memory edge's weight or description without restating its role.

Use profile IDs, not paths, in both settings. For a custom ID, put a TOML file at `~/.bfm/profiles/<id>.toml` (at most 64 KB). For example, use `profiles = ["support"]` with the bundled base and save this as `~/.bfm/profiles/support.toml`:

```toml
id = "support"

[instructions]
extract = "Record the customer's product, the symptom, the cause and the fix."
judge = "Keep fixes with their cause."

[[entity_types]]
prefix = "customer"
desc = "A customer account"

[[categories]]
name = "known_issue"
desc = "A symptom with its cause and workaround"
base_importance = 0.7

[[edge_types]]
name = "affects"
desc = "An issue in this project affects the customer"
from = ["project"]
to = ["customer"]
weight = 0.7
```

Descriptions are limited to 300 characters, extraction instructions to 2,000, and judge instructions to 600.

Changes to either setting or to profile files take effect after restarting BFM. `bfm doctor` uses the same profile loading and validation as startup and warns when profiles add more than 10 types of one kind, because extraction gets less reliable above that.

Profiles can lower recall quality or change recall latency: they change what is extracted, how memories are linked and how they are weighted. The recall numbers on this project's benchmark pages are measured on the default profile only. Measure a profile with your own questions before relying on it.

## Local embeddings

Local embeddings go through an OpenAI-compatible endpoint, with Ollama as the supported path. BFM does not run a model in its own process. A good first local model is `nomic-embed-text` (768 dimensions): it is small, runs on a laptop CPU and is widely used for retrieval. `all-minilm` (384 dimensions) is smaller and `mxbai-embed-large` (1024 dimensions) is larger. In `bfm init`, choose another endpoint for embeddings and enter the Ollama URL (`http://127.0.0.1:11434/v1`) and the model name.

BFM never downloads a model. Pull it yourself first, for example `ollama pull nomic-embed-text`. Choose `None` in `bfm init` to run on keyword search alone.

Changing the model or dimensions changes the embedding space. After changing either, run `bfm embeddings rebuild`: use `--dry-run` first to see the count. The old vectors stay in place until the new ones are complete. If a server is running, run `bfm restart` before the rebuild. Free the old vectors later with `bfm embeddings rebuild --prune-old`, with the server stopped.

Recall latency with a local model is not measured: Ollama is not installed on the build machine and no x86 host was available. The only figure on record is the remote baseline of 250-400 ms per recall. To measure on your own machine, start Ollama and run:

```sh
BFM_SMOKE_EMBEDDING_URL=http://127.0.0.1:11434/v1 BFM_SMOKE_EMBEDDING_MODEL=nomic-embed-text \
  cargo test -p bfm-cli smoke_local_embedding_latency -- --ignored --nocapture
```

## Running without a worker or a model

`bfm serve --no-worker` starts the server with no ingestion worker and needs no model key. Set `embedding_driver = "none"` as well, so no embedding endpoint is called either; recall then runs on keyword search alone. The server makes no model call in this mode.

Served as usual: writes (`POST /v1/memories`), reads, `GET /v1/graph`, recall and the other routes that do not extract. Four routes answer `503` with code `unavailable` and the message `worker not running`: `POST /v1/turns`, `POST /v1/ingest`, `POST /v1/imports` and `POST /v1/ingest-queue/retry`. The MCP tools `turn_observe`, `ingest` and `document_import` return the same error, and `POST /v1/ingest/stream` rejects each line with reason `unavailable`.

The flag applies to `bfm serve` only. Without it, the server starts the worker as before.

## Logging

`log_level` is `error`, `warn` or `info` (default `info`); `BFM_LOG_LEVEL` overrides it. Every line is a JSON object with `ts`, `level`, `component` and `msg`. Lines below the level are not written. The recent-problems list in `/v1/health` still records every warning and error.

Each request logs one `request` line at `info` with `method`, `route` (the route template, or `other` for an unknown path, never the raw URL), `status`, `latency_ms` and `request_id`. Lines logged while the request runs carry the same `request_id`. The id is the request's `x-request-id` header when it is 1 to 128 characters from `A-Za-z0-9._-`; otherwise the server generates 32 hex characters. The id is echoed in the response `x-request-id` header.

## Storage

| `storage_driver`              | Data location                                                                                |
| ----------------------------- | -------------------------------------------------------------------------------------------- |
| `postgres-embedded` (default) | Managed PostgreSQL cluster under `<data_dir>/postgres`; binaries shared in `~/.bfm/postgres` |
| `postgres`                    | The database named by `database_url`                                                         |

| Key                    | Default | Meaning                                                          |
| ---------------------- | ------- | ---------------------------------------------------------------- |
| `pg_pool_max`          | `10`    | Largest PostgreSQL connection pool, 4 to 1000; read-only         |
| `http_max_connections` | `64`    | Open HTTP connections `bfm serve` accepts, 1 to 65535; read-only |

`bfm-server` is the Docker image's binary. It runs on PostgreSQL only and exits with an error when `BFM_STORAGE_DRIVER` is `postgres-embedded`. It reads no config file; these variables build its configuration, and `BFM_DATABASE_URL`, `BFM_LLM_API_KEY` and `BFM_EMBEDDING_API_KEY` supply the secrets. The full variable reference and the deployment guide are in [self-hosting.md](self-hosting.md).

| Variable                   | Key                    | Default             |
| -------------------------- | ---------------------- | ------------------- |
| `BFM_STORAGE_DRIVER`       | `storage_driver`       | none                |
| `BFM_CACHE_DRIVER`         | `cache_driver`         | none                |
| `BFM_LOG_LEVEL`            | `log_level`            | `info`              |
| `BFM_LISTEN_ADDRESS`       | `listen_address`       | `0.0.0.0`           |
| `BFM_LISTEN_PORT`          | `listen_port`          | `8787`              |
| `BFM_AUTH_MODE`            | `auth_mode`            | `none`              |
| `BFM_PUBLIC_URL`           | `public_url`           | none                |
| `BFM_LLM_BASE_URL`         | `llm_base_url`         | none                |
| `BFM_MODEL_FAST`           | `model_fast`           | none                |
| `BFM_MODEL_DEEP`           | `model_deep`           | none                |
| `BFM_EMBEDDING_DRIVER`     | `embedding_driver`     | `openai-compatible` |
| `BFM_EMBEDDING_MODEL`      | `embedding_model`      | none                |
| `BFM_EMBEDDING_BASE_URL`   | `embedding_base_url`   | none                |
| `BFM_EMBEDDING_DIMENSIONS` | `embedding_dimensions` | none                |
| `BFM_PG_POOL_MAX`          | `pg_pool_max`          | `10`                |
| `BFM_HTTP_MAX_CONNECTIONS` | `http_max_connections` | `64`                |
| `BFM_PROJECTION_MEMORY_MB` | `projection_memory_mb` | `4096`              |
| `BFM_DEFAULT_ONTOLOGY`     | `default_ontology`     | `default`           |

Only `BFM_STORAGE_DRIVER`, `BFM_CACHE_DRIVER` and `BFM_LOG_LEVEL` override a config file; the other variables apply only when `bfm-server` builds its configuration. An empty or whitespace-only value counts as unset.

`bfm-server` also reads `BFM_ADMIN_TOKEN`, the bearer token of an account `admin` with the catalog scope `admin`; it is the only account that binary can declare. Requests are accepted only for loopback hosts and the host of `BFM_PUBLIC_URL`.

Storage is PostgreSQL only. BFM keeps its tables in the schema `bfm`; add `?schema=<name>` to `database_url` to use another schema of the same database. To move a store between databases, take a snapshot with `bfm backup now` and restore it with `bfm backup restore <id> --into <config>`. Inference and embedding calls go to the providers you configure; embeddings are optional.

## Projections

Recall and `GET /v1/graph` read each graph from a projection held in memory: its records, keyword index, facts and graph. Each graph builds and refreshes its own, so a rebuild in one graph does not delay reads in another.

| Key                    | Default | Meaning                                                                            |
| ---------------------- | ------- | ---------------------------------------------------------------------------------- |
| `projection_memory_mb` | `4096`  | Megabytes of projections kept in memory across all graphs, 1 to 1048576; read-only |

A projection's size is an estimate taken when it is built, from its record, content, node and edge counts. When the graphs together pass the budget, the least recently used graph's projections are dropped and rebuilt on its next read. The graph being read is never dropped, so a single graph larger than the budget still loads.

A projection holds the current revision only. `asOf` is valid time and filters that projection's facts. A read as of an earlier revision is answered from SQL and builds no projection.

## Authentication

| Key         | Default | Meaning                                                                                                  |
| ----------- | ------- | -------------------------------------------------------------------------------------------------------- |
| `auth_mode` | `none`  | `none` or `tokens`; read-only                                                                            |
| `users`     | none    | The accounts of `tokens` mode, one `[[users]]` table each; read-only                                     |
| `tokens`    | none    | Their bearer tokens, one `[[tokens]]` table each; a secret, reported as set or unset and never read back |

`auth_mode = "none"` admits every caller as the local administrator. It is accepted on a loopback `listen_address` and a loopback metrics address only, and `allow_open_network`, which lifted that rule, was removed. A config that declares `users` or `tokens` in this mode is refused when it loads.

`auth_mode = "tokens"` requires `Authorization: Bearer <token>` on every `/v1` and `/mcp` request and answers `401` with code `unauthenticated` otherwise; `/healthz` and `/readyz` need no token. A non-loopback `listen_address` is allowed, and the ACLP listener does not start. Any other `auth_mode` is refused when the config loads.

```toml
auth_mode = "tokens"

[[users]]
id = "ada"                  # 1 to 64 lowercase letters, digits, _ or -; not local or worker
name = "Ada Lovelace"
kind = "user"               # or "service"; "user" when omitted
email = "ada@example.com"   # optional
disabled = false            # optional; true refuses every token of the user

[[tokens]]
id = "ada-laptop"
user = "ada"
hash = "<64 hex characters>"  # SHA-256 of the token
catalog = ["admin"]         # optional; "admin" makes the token an administrator's
revoked = false             # optional; true refuses the token
```

The file holds the SHA-256 of a token, never the token. Make a token and its hash with `token="$(openssl rand -hex 32)"` and `printf %s "$token" | shasum -a 256`, and give the token to the client.

The server refuses to start in this mode unless one token that is not revoked, of a user that is not disabled, has `catalog = ["admin"]`. The declared accounts replace the stored ones at every start, so an account or token removed from the file stops working at the next start. A token is looked up on every request. `GET /v1/me` answers the caller's `id`, `name`, `kind` and `admin`.

## Ingest queue

Turns from harness hooks and the ACLP endpoint are queued in the store before extraction. Each turn becomes an item in the `ingest_queue` table. An item is claimed under a lease, extracted with its session's other turns, and marked done. A crash returns it to the queue when the lease expires, and a failing batch waits out a growing delay before it is tried again. After 8 attempts the item stays failed until you retry it. A claim lasts 300 seconds, 4 extraction batches run at once, and finished items are kept for 7 days. The ingest log records what became of each observation; the queue holds the work that has not finished yet.

| Key                       | Default   | Meaning                                                          |
| ------------------------- | --------- | ---------------------------------------------------------------- |
| `ingest_queue_max_depth`  | `10000`   | Items waiting or claimed before a new turn is refused with a 429 |
| `ingest_max_batch`        | `500`     | Items in one `POST /v1/ingest` batch                             |
| `ingest_max_body_bytes`   | `8388608` | Bytes in the body of `POST /v1/ingest`                           |
| `ingest_stream_idle_secs` | `60`      | Seconds without data before `/v1/ingest/stream` closes           |
| `ingest_stream_max_items` | `1000000` | Items one stream may carry                                       |

`bfm ingest-queue stats` shows the depth, `bfm ingest-queue --status failed` lists parked items, and `bfm ingest-queue retry` puts them back.

## Extraction

| Key                      | Default        | Meaning                                                                    |
| ------------------------ | -------------- | -------------------------------------------------------------------------- |
| `signal_words`           | built-in lists | `high`, `medium` and `low` phrases that send a session to extraction early |
| `extraction_instruction` | built-in       | The instruction the extraction model receives                              |
| `judge_enabled`          | `true`         | Judge each extracted fact for durability before it is written              |
| `corrections_enabled`    | `true`         | Apply detected corrections to the memories they name                       |
| `never_store_patterns`   | `[]`           | Patterns a fact must not match to be written                               |

`signal_words` is a table: `[signal_words]` with `high`, `medium` and `low` lists.

## Operator patterns

`never_store_patterns` and the `signal_words` lists hold patterns you write. They use [Rust regex syntax](https://docs.rs/regex/latest/regex/#syntax) and always match case-insensitively. `\w`, `\d`, `\s` and `\b` follow Unicode, and `\uXXXX`, `\u{...}`, `\p{...}` and named groups `(?<name>x)` work. Look-around and backreferences are not supported.

A pattern that does not compile stops startup with the field and index, for example `never_store_patterns[0] is not a valid regex`.

## Metrics

Set the environment variable `BFM_METRICS_LISTEN` to an address such as `127.0.0.1:9464` to serve Prometheus metrics on a separate listener. `GET /metrics` there returns text format 0.0.4; any other path returns 404. With the variable unset, no metrics listener starts. The public listener never serves `/metrics`. Metrics are kept in memory and reset when the server restarts.

| Family                                                                 | Type               | Labels                                         |
| ---------------------------------------------------------------------- | ------------------ | ---------------------------------------------- |
| `bfm_build_info`                                                       | gauge              | `version`                                      |
| `bfm_http_requests_total`                                              | counter            | `route` (route template, or `other`), `status` |
| `bfm_http_request_duration_seconds`                                    | histogram          | `route`                                        |
| `bfm_pg_pool_wait_seconds`                                             | histogram          |                                                |
| `bfm_pg_pool_connections_in_use`                                       | gauge              |                                                |
| `bfm_llm_request_duration_seconds`, `bfm_llm_errors_total`             | histogram, counter | `tier`                                         |
| `bfm_llm_tokens_total`                                                 | counter            | `tier`, `direction` (`input` or `output`)      |
| `bfm_embedding_cache_hits_total`, `bfm_embedding_cache_misses_total`   | counter            |                                                |
| `bfm_embedding_duration_seconds`, `bfm_embedding_errors_total`         | histogram, counter |                                                |
| `bfm_recall_duration_seconds`                                          | histogram          |                                                |
| `bfm_recall_abstained_total`, `bfm_recall_packed_tokens_total`         | counter            |                                                |
| `bfm_projection_builds_total`, `bfm_projection_build_duration_seconds` | counter, histogram | `graph`, `kind` (`delta` or `full`)            |
| `bfm_memories`                                                         | gauge              | `graph`                                        |
| `bfm_ingest_retries_total`, `bfm_ingest_failures_total`                | counter            |                                                |
| `bfm_ingest_queue_depth`, `bfm_ingest_queue_oldest_queued_age_seconds` | gauge              |                                                |

Duration histograms share one set of buckets, from 5 ms to 30 s.

## Backups

Backups are off until `backup_driver` is set.

| Key                              | Default                     | Meaning                                                                       |
| -------------------------------- | --------------------------- | ----------------------------------------------------------------------------- |
| `backup_driver`                  | `none`                      | `none` or `filesystem`                                                        |
| `backup_dir`                     | `backups` beside `data_dir` | Filesystem sink root; must be outside `data_dir`                              |
| `backup_time_of_day`             | `03:30`                     | Local time of the daily snapshot taken by `bfm serve`                         |
| `backup_keep_daily`              | `7`                         | Newest snapshot per local day kept, for this many days                        |
| `backup_keep_weekly`             | `4`                         | Newest snapshot per ISO week kept, older than the daily ones                  |
| `backup_pg_dump`                 | `false`                     | Also store a `pg_dump`; it holds secrets in plain text                        |
| `backup_ingest_log_archive_days` | `365`                       | Days the archived ingest log text, saved before each retention sweep, is kept |

A snapshot holds the store's memories and state, never settings, credentials, harness homes, logs or audit trails. Snapshots are point-in-time copies: backups taken before a memory is erased or purged still contain that memory's prior content until those older snapshots expire or are removed. `bfm backup now`, `list`, `verify <id>` and `restore <id> [--into <config>]` work on any driver; a restore lists the keys it left out, such as the stored settings of a snapshot taken before 0.2. A container runs no scheduler, so run `bfm backup now` from your own.
