# Configuration

## Cheatsheet

```toml
# ~/.bfm/bfm.toml
storage_driver = "postgres-embedded"    # or "sqlite", or "postgres" with database_url
listen_port = 8787                      # ACLP listens on listen_port + 1
embedding_driver = "openai-compatible"  # or "none" for keyword-only recall
embedding_model = "text-embedding-3-small"
llm_provider = "openai"
model_fast = "gpt-5.5"                  # extraction
recall_token_budget = 4000
recall_prompt_min_similarity = 0.6      # hook recall abstains below this
recall_include_source = true
buffer_max_turns = 8                    # extract after N turns or
buffer_max_minutes = 15                 # after N idle minutes
backup_driver = "none"                  # or "filesystem"
```

```bash
bfm init                        # write bfm.toml
bfm doctor                      # check service, models and hooks
bfm migrate-store --to sqlite   # move the store
bfm backup now                  # snapshot
bfm ingest-queue stats          # work waiting for extraction
```

All keys and defaults: [docs/configuration.md](docs/configuration.md).

MIT licensed. See [LICENSE](LICENSE).

Every config file of a local install is TOML: `bfm.toml` (the install), `<data_dir>/state/settings.toml` (the settings you change at runtime, through the CLI or API), `~/.bfm/harness.toml` (where agent hosts reach the daemon) and the profile files in `~/.bfm/profiles/`. An older `settings.json` or `harness.json` is converted once on the next start or install and kept next to it as `.migrated`.

`bfm doctor` makes no inference or embedding call. For every text route (extraction and judge, shown once when they share a provider and model) and the embedding model it prints `configured, not verified`: the configuration is there, but nothing has proved the model works. Service readiness is not proof of extraction or embedding readiness. The state is computed from the effective config each run, so changing a model never inherits an earlier success.

`bfm doctor --verify` is the opt-in check. It first prints one line per route with the number of calls, the model, the destination (`local`, `remote (<host>)` or `via <cli> CLI to its provider (remote)`) and the billing (`none`, `API key`, `subscription` or `unknown`), plus `synthetic input only; nothing from your memories or files is sent`. It then makes one call per unique route, one after the other: a text route must answer a fixed synthetic note with JSON shaped `{"facts":[{"text":...}]}`; an OpenAI-compatible extraction route also gets one tools request, and a codex extraction route is checked for tool support; the embedding route embeds one fixed sentence and must return finite values of the configured `embedding_dimensions`. The claude and opencode providers cannot serve extraction and fail without a call. Each route ends as `verified`, `failed (<kind>)` or `configured, not verified`, and any failure exits 1. `--verify --rate` adds a 5-call sustained-rate sample. Nothing is changed, re-routed or re-embedded.

| Failure kind   | Meaning                                                 | Fix                                                                               |
| -------------- | ------------------------------------------------------- | --------------------------------------------------------------------------------- |
| `config`       | 404, unknown model, bad URL or an unresolvable route    | Check `llm_base_url` and the model name, or run `bfm init`.                       |
| `credentials`  | 401 or 403, not signed in, bad API key                  | Check the key or sign in again; setup does not change it.                         |
| `unavailable`  | connection refused, timeout, 5xx                        | Start or reach the service and run `bfm doctor --verify` again.                   |
| `incompatible` | answer is not the JSON task, tools refused, wrong width | Pick a model that follows JSON instructions and supports tools, or fix the width. |
| `throttled`    | 429 or a quota message                                  | Wait and run `bfm doctor --verify` again.                                         |

Errors pass through the log scrubber, so a key in a provider message is masked.

`bfm init` offers the same check after the review and before it writes the config: it shows the disclosure, then asks `Send these N synthetic checks now?` (default no). If you decline, the config is saved and reported as `configured, not verified`. If a check fails, it prints the failures and asks `Save anyway?` (default no): no leaves the existing file untouched and exits 1; yes saves the config but does not start BFM.

Manual smoke test of `--verify` without a real provider: put a scratch `bfm.toml` in a temp directory with `llm_base_url = "http://127.0.0.1:9099/v1"`, `llm_api_key = "test"` and `embedding_driver = "none"`, serve any local fake OpenAI-compatible endpoint on that port (one that answers chat completions with `{"facts":[{"text":"standup is at 10am"}]}` and accepts a tools request), and run `bfm --config <tmp>/bfm.toml doctor --verify`. Point `llm_base_url` at a closed port to see `failed (unavailable)`.

Optional disposable end-to-end check, never run during install or against private data: use a scratch `bfm.toml` with its own `data_dir` and a spare listen port, start `bfm serve --config <scratch>/bfm.toml`, send one synthetic turn with `bfm ingest --kind turn --config <scratch>/bfm.toml` (or `bfm doctor --probe-hooks --with-prompt`), wait for the idle flush to run extraction, check `bfm memories` and a recall as in [api.md](api.md), then stop the server and delete the scratch directory. That makes real extraction and embedding calls, so it bills like any other run.

`bfm doctor --probe-hooks` goes further than the static checks: it runs each installed harness's real aclp hook command with a synthetic `session.started` event in a scratch aclp config, and reports whether the event was delivered to BFM. Plugin-style harnesses (OpenCode, OMP, Amp, Cline) run inside their host, so they are checked statically (the plugin file and a Node import of the aclp runtime). Add `--with-prompt` to also send a synthetic prompt and report whether context came back; that records one synthetic turn in the ingest log, which the idle flush sends to extraction.

## Per-job routing

Extraction and the durability judge use `llm_provider` and `model_fast` unless a key below overrides them.

| Key                   | Values                       | Default        |
| --------------------- | ---------------------------- | -------------- |
| `extraction_provider` | `openai`, `codex`, `chatgpt` | `llm_provider` |
| `extraction_model`    | model name                   | `model_fast`   |
| `judge_provider`      | any `llm_provider` value     | `llm_provider` |
| `judge_model`         | model name                   | `model_fast`   |

Extraction runs tool calls, so `claude` and `opencode` are refused for it. `openai` and `chatgpt` both read `llm_base_url`, so they cannot be mixed across `llm_provider`, `extraction_provider` and `judge_provider`. A job whose route is unavailable fails with that route's error and is never sent to another provider. Embeddings are configured separately and are not affected.

`bfm init` asks `Use this for every text job?` and, on no, a provider and model for each job. It writes a job's key only when it differs from the default, and when the default is `claude` or `opencode` it requires an `extraction_provider` of `openai` or `codex`.

## Profiles

A profile specializes what BFM extracts for a domain. It adds to the default vocabulary: entity types, memory categories, edge types between entities, and short instructions for the extraction and judge models. List the profiles to use in `bfm.toml`:

```toml
profiles = ["coding", "org"]
```

Namespaces were removed: there is one memory pool. A config that still has `namespaces` or `default_namespace` fails to load. Delete both keys and move the profile ids to `profiles`. A store that holds data under another namespace is refused at start, with the statements that rename it.

| Profile   | Entity types                                | Categories              | Edges                                   |
| --------- | ------------------------------------------- | ----------------------- | --------------------------------------- |
| `coding`  | module, file, service, library, ticket      | `fix_pattern`, `gotcha` | `depends_on`, `affects`, `owned_by`     |
| `product` | goal, metric, feature, customer, competitor | `assumption`, `finding` | `measured_by`, `serves`, `requested_by` |
| `org`     | team, role, vendor                          | `policy`                | `member_of`, `holds`, `owns`            |

Profiles are additive. A later profile in the list replaces an earlier entry with the same name, and the instructions are joined in order. The default types cannot be redefined:

- **Categories:** `fact`, `decision`, `preference`, `commitment`, `relationship`, `principle`, `moment`, `skill`, `procedure`, `correction`.
- **Entity prefixes:** `person`, `project`, `company`, `agent`.
- **Edges:** `supersedes`, `corrects`, `contradicts`, `about`, `co_occurs`, `supports`, `elaborates`.

Write your own as a TOML file in `~/.bfm/profiles/<id>.toml` (at most 64 KB) and list its id:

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
desc = "The issue affects this product"
from = ["customer"]
```

Descriptions stop at 300 characters, the extraction instruction at 2,000 and the judge instruction at 600. `bfm doctor` checks every profile and warns when the profiles add more than 10 types of one kind, because extraction gets less reliable above that.

Profiles can lower recall quality or change recall latency: they change what is extracted, how memories are linked and how they are weighted. The recall numbers on this project's benchmark pages are measured on the default profile only. Measure a profile with your own questions before relying on it.

## Local embeddings

Local embeddings go through an OpenAI-compatible endpoint, with Ollama as the supported path. BFM does not run a model in its own process. `bfm init` lists the embedding models Ollama already has, then the catalogue, and the first choice for a local model is `nomic-embed-text` (768 dimensions): it is small, runs on a laptop CPU and is widely used for retrieval. `all-minilm` (384 dimensions) is the smaller option and `mxbai-embed-large` (1024 dimensions) the larger one. Each catalogue entry states its approximate download and RAM size, dimensions, language and license.

BFM never downloads a model. When the model is missing, `bfm init` prints the command to run yourself, for example `ollama pull nomic-embed-text`, and offers to check again. Choose `None` to run on keyword search alone.

Setup can send one short test text to the endpoint to confirm the model answers and to read its vector width. It asks first, and names the host and whether it is local or remote, because a remote host may bill the call.

Changing the model or dimensions changes the embedding space. When `bfm init` runs on an existing config with the same store, it runs `bfm embeddings rebuild`: a dry run first, then the rebuild after you confirm. The old vectors stay in place until the new ones are complete, and the config only changes once the rebuild succeeds. If a server is running, run `bfm restart`, then `bfm embeddings rebuild` to cover memories written during the switch. Free the old vectors later with `bfm embeddings rebuild --prune-old`, with the server stopped.

Recall latency with a local model is not measured: Ollama is not installed on the build machine and no x86 host was available. The only figure on record is the remote baseline of 250-400 ms per recall. To measure on your own machine, start Ollama and run:

```sh
BFM_SMOKE_EMBEDDING_URL=http://127.0.0.1:11434/v1 BFM_SMOKE_EMBEDDING_MODEL=nomic-embed-text \
  cargo test -p bfm-cli smoke_local_embedding_latency -- --ignored --nocapture
```

## Logging

`log_level` is `error`, `warn` or `info` (default `info`); `BFM_LOG_LEVEL` overrides it. Every line is a JSON object with `ts`, `level`, `component` and `msg`. Lines below the level are not written. The recent-problems list in `/v1/health` still records every warning and error.

Each request logs one `request` line at `info` with `method`, `route` (the route template, or `other` for an unknown path, never the raw URL), `status`, `latency_ms`, `namespace` (the write namespace, `null` when the request was not authorized) and `request_id`. Lines logged while the request runs carry the same `request_id`. The id is the request's `x-request-id` header when it is 1 to 128 characters from `A-Za-z0-9._-`; otherwise the server generates 32 hex characters. The id is echoed in the response `x-request-id` header.

## Storage

| `storage_driver`              | Data location                                                                                |
| ----------------------------- | -------------------------------------------------------------------------------------------- |
| `postgres-embedded` (default) | Managed PostgreSQL cluster under `<data_dir>/postgres`; binaries shared in `~/.bfm/postgres` |
| `postgres`                    | The database named by `database_url`                                                         |
| `sqlite`                      | `<data_dir>/memory.sqlite3`                                                                  |

| Key                    | Default | Meaning                                                                                                                                     |
| ---------------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `pg_pool_max`          | `10`    | Largest PostgreSQL connection pool, 4 to 1000; read-only                                                                                    |
| `http_max_connections` | `64`    | Open HTTP connections `bfm serve` accepts, 1 to 65535; read-only                                                                            |
| `allow_open_network`   | `false` | Allows a non-loopback `listen_address` or metrics address; the server has no authentication, so set it only on a trusted network; read-only |

`bfm-server` is the Docker image's binary. It runs on PostgreSQL only and exits with an error when `BFM_STORAGE_DRIVER` is `sqlite` or `postgres-embedded`. It reads no config file; these variables build its configuration, and `BFM_DATABASE_URL`, `BFM_LLM_API_KEY` and `BFM_EMBEDDING_API_KEY` supply the secrets. The full variable reference and the deployment guide are in [self-hosting.md](self-hosting.md).

| Variable                   | Key                    | Default             |
| -------------------------- | ---------------------- | ------------------- |
| `BFM_STORAGE_DRIVER`       | `storage_driver`       | none                |
| `BFM_CACHE_DRIVER`         | `cache_driver`         | none                |
| `BFM_LOG_LEVEL`            | `log_level`            | `info`              |
| `BFM_LISTEN_ADDRESS`       | `listen_address`       | `0.0.0.0`           |
| `BFM_LISTEN_PORT`          | `listen_port`          | `8787`              |
| `BFM_ALLOW_OPEN_NETWORK`   | `allow_open_network`   | `false`             |
| `BFM_PUBLIC_URL`           | `ui_origins` (one URL) | none                |
| `BFM_LLM_PROVIDER`         | `llm_provider`         | `openai`            |
| `BFM_LLM_BASE_URL`         | `llm_base_url`         | none                |
| `BFM_MODEL_FAST`           | `model_fast`           | none                |
| `BFM_MODEL_DEEP`           | `model_deep`           | none                |
| `BFM_EMBEDDING_DRIVER`     | `embedding_driver`     | `openai-compatible` |
| `BFM_EMBEDDING_MODEL`      | `embedding_model`      | none                |
| `BFM_EMBEDDING_BASE_URL`   | `embedding_base_url`   | none                |
| `BFM_EMBEDDING_DIMENSIONS` | `embedding_dimensions` | none                |
| `BFM_PG_POOL_MAX`          | `pg_pool_max`          | `10`                |
| `BFM_HTTP_MAX_CONNECTIONS` | `http_max_connections` | `64`                |

Only `BFM_STORAGE_DRIVER`, `BFM_CACHE_DRIVER` and `BFM_LOG_LEVEL` override a config file; the other variables apply only when `bfm-server` builds its configuration. An empty or whitespace-only value counts as unset.

`bfm-server` has no authentication. It refuses to start on a non-loopback address unless `BFM_ALLOW_OPEN_NETWORK=true`. Requests are accepted only for loopback hosts and the host of `BFM_PUBLIC_URL`.

`bfm migrate-store --to <driver>` copies and verifies the store before switching. The filesystem store of earlier builds was removed: set `storage_driver` to a driver above, then run `bfm migrate-store --from-tree <data_dir>` to copy its memories and state in. Inference and embedding calls go to the providers you configure; embeddings are optional.

## Ingest queue

Turns from harness hooks and the ACLP endpoint are queued in the store before extraction. Each turn becomes an item in the `ingest_queue` table. An item is claimed under a lease, extracted with its session's other turns, and marked done. A crash returns it to the queue when the lease expires, and a failing batch waits out a growing delay before it is tried again. After `ingest_queue_max_attempts` attempts the item stays failed until you retry it. The ingest log records what became of each observation; the queue holds the work that has not finished yet.

| Key                                | Default   | Meaning                                                          |
| ---------------------------------- | --------- | ---------------------------------------------------------------- |
| `ingest_queue_max_depth`           | `10000`   | Items waiting or claimed before a new turn is refused with a 429 |
| `ingest_queue_workers`             | `4`       | Extraction batches that run at once                              |
| `ingest_queue_max_attempts`        | `8`       | Attempts before an item is parked as failed                      |
| `ingest_queue_lease_secs`          | `300`     | Seconds a claim lasts before another worker may take the item    |
| `ingest_queue_done_retention_days` | `7`       | Days finished items are kept                                     |
| `ingest_max_batch`                 | `500`     | Items in one `POST /v1/ingest` batch                             |
| `ingest_max_body_bytes`            | `8388608` | Bytes in the body of `POST /v1/ingest`                           |
| `ingest_stream_idle_secs`          | `60`      | Seconds without data before `/v1/ingest/stream` closes           |
| `ingest_stream_max_items`          | `1000000` | Items one stream may carry                                       |

`bfm ingest-queue stats` shows the depth, `bfm ingest-queue --status failed` lists parked items, and `bfm ingest-queue retry` puts them back.

## Operator patterns

`never_store_patterns` and the `signal_words` lists hold patterns you write. They use [Rust regex syntax](https://docs.rs/regex/latest/regex/#syntax) and always match case-insensitively. `\w`, `\d`, `\s` and `\b` follow Unicode, and `\uXXXX`, `\u{...}`, `\p{...}` and named groups `(?<name>x)` work. Look-around and backreferences are not supported.

A pattern that does not compile is refused. A settings write names the field and index, for example `never_store_patterns[0] is not a valid regex`, and leaves the store unchanged. The same pattern in a stored file stops startup with the same message.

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
| `bfm_projection_builds_total`, `bfm_projection_build_duration_seconds` | counter, histogram | `kind` (`delta` or `full`)                     |
| `bfm_memories`                                                         | gauge              | `namespace`                                    |
| `bfm_ingest_retries_total`, `bfm_ingest_failures_total`                | counter            |                                                |
| `bfm_ingest_queue_depth`, `bfm_ingest_queue_oldest_queued_age_seconds` | gauge              |                                                |

Only `bfm_memories` carries a namespace label. Duration histograms share one set of buckets, from 5 ms to 30 s.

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

A snapshot holds the store's memories, state and non-secret settings, never credentials, harness homes, logs or audit trails. `bfm backup now`, `list`, `verify <id>` and `restore <id> [--into <config>]` work on any driver; a restore keeps the target's endpoints and secrets unless `--keep-endpoints` is passed. A container runs no scheduler, so run `bfm backup now` from your own.
