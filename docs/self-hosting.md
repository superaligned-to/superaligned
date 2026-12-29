# Self-hosting

Superaligned self-hosts as a three-service Docker Compose stack: PostgreSQL (`db`), the graph engine (`server` / `superaligned-server`), and the ACLP hook and extraction worker (`worker` / `superaligned-worker`). Neither Superaligned image holds an embedded database. Two `superaligned-server` replicas can overlap, for example during a rolling deploy.

## Quickstart

The repository ships a `compose.yml` with `db` (`postgres:18-alpine`), a one-shot `db-rename` upgrade step, `server` (`superaligned-server`), and `worker` (`superaligned-worker`). With the default `SUPERALIGNED_PROVIDER=passthrough`, it needs no LLM provider keys and serves all graph, lexical search, query, traversal, recall, and ACLP hook endpoints directly.

```bash
git clone https://github.com/superaligned-to/superaligned.git
cd superaligned
export POSTGRES_PASSWORD="$(openssl rand -hex 16)"
export SUPERALIGNED_ADMIN_TOKEN="$(openssl rand -hex 32)"
export SUPERALIGNED_WORKER_TOKEN="$(openssl rand -hex 32)"
docker compose up -d --build --wait
curl -i http://127.0.0.1:8787/readyz
curl -i http://127.0.0.1:8788/healthz
curl -i http://127.0.0.1:8788/readyz
curl -s http://127.0.0.1:8787/v1/graphs -H "authorization: Bearer $SUPERALIGNED_ADMIN_TOKEN"
```

`server` `/readyz` answers `200` with `{"ok":true}` once the database is reachable and migrated. `worker` starts after `server` is healthy; `/healthz` reports worker status and spool counters, and `/readyz` checks that `server` is reachable with `SUPERALIGNED_TOKEN`.

`--build` builds the images locally as `ghcr.io/superaligned-to/superaligned:local` and `ghcr.io/superaligned-to/superaligned-worker:local`. To run released images instead, set `SUPERALIGNED_VERSION=0.5.4 docker compose up -d --no-build --wait`; releases are published for amd64 and arm64.

Both ports are published on loopback (`127.0.0.1:8787` for `server` and `127.0.0.1:8788` for `worker`) by default. The engine runs with `SUPERALIGNED_AUTH_MODE=tokens`, so every `/v1` and `/mcp` request requires `Authorization: Bearer <token>`. `SUPERALIGNED_ADMIN_TOKEN` declares the `admin` account with full catalog and graph scopes; the server stores only its SHA-256 hash.

Verify the running engine by applying a batch to the `default` graph, reading edges, and running recall:

```bash
auth="authorization: Bearer $SUPERALIGNED_ADMIN_TOKEN"

curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/default/apply \
  -H "$auth" -H 'content-type: application/json' \
  -d '{
    "idempotency_key": "selfhost-check-1",
    "operations": [
      {"op": "write", "content": "Use PostgreSQL as our primary database.", "category": "decision", "entity_ref": "service:api"},
      {"op": "write", "content": "Deploy services with zero-downtime rolling updates.", "category": "procedure", "entity_ref": "service:api", "origin": "explicit"}
    ]
  }'

curl -fsS http://127.0.0.1:8787/v1/graphs/default/edges -H "$auth" | jq '.edges'
curl -fsS -X POST http://127.0.0.1:8787/v1/recalls \
  -H "$auth" -H 'content-type: application/json' \
  -d '{"prompt": "How do we deploy services?"}' | jq -r .context
```

See [api.md](api.md) for creating named graphs, importing schemas, and querying with `revision` / `as_of`.

Stop the stack with `docker compose down`; add `-v` to delete the database and worker spool volumes.

## VPS and Dockerized OpenClaw setup

To run Superaligned alongside a Dockerized OpenClaw gateway on a VPS, save a `.env` file beside `compose.yml` and start the full stack with an OpenAI-compatible extractor (or leave `SUPERALIGNED_PROVIDER=passthrough` to store turns without an LLM):

```bash
cat <<EOF > .env
POSTGRES_PASSWORD=$(openssl rand -hex 16)
SUPERALIGNED_ADMIN_TOKEN=$(openssl rand -hex 32)
SUPERALIGNED_WORKER_TOKEN=$(openssl rand -hex 32)
SUPERALIGNED_PROVIDER=openai
SUPERALIGNED_LLM_BASE_URL=https://api.openai.com/v1
SUPERALIGNED_LLM_MODEL=gpt-4.1-mini
SUPERALIGNED_LLM_API_KEY=<your-api-key>
EOF

chmod 600 .env
docker compose up -d --wait
```

OpenClaw supports two Superaligned integrations:

- **Zero-npm `aclp` extension** (`superaligned connect openclaw`): registers under `plugins.entries.aclp` and talks directly to both the engine HTTP API (`url`, `token`) and the worker ACLP endpoint (`aclpUrl`, `aclpToken`).
- **Standalone `@superaligned/openclaw` plugin** (`openclaw plugins install npm:@superaligned/openclaw --pin --force`): registers under `plugins.entries.superaligned` for exclusive `plugins.slots.memory: "superaligned"` ownership or `companion` mode alongside `memory-core`; see [`plugins/openclaw/README.md`](../plugins/openclaw/README.md).

For the zero-npm `aclp` extension, if OpenClaw runs in a container on the same Docker network as `compose.yml`, point it at the internal service URLs (`http://server:8787` and `http://worker:8788`). If OpenClaw runs on the VPS host, point it at loopback (`http://127.0.0.1:8787` and `http://127.0.0.1:8788`):

```json
{
  "plugins": {
    "entries": {
      "aclp": {
        "enabled": true,
        "config": {
          "url": "http://server:8787",
          "token": "${SUPERALIGNED_ADMIN_TOKEN}",
          "aclpUrl": "http://worker:8788/aclp",
          "aclpToken": "${SUPERALIGNED_WORKER_TOKEN}",
          "graph": "default"
        },
        "hooks": {
          "allowConversationAccess": true,
          "allowPromptModification": true
        }
      }
    }
  }
}
```

Test the OpenClaw worker endpoint directly from the VPS:

```bash
curl -fsS -X POST "http://127.0.0.1:8788/aclp/hooks/openclaw?event=before_prompt_build" \
  -H "authorization: Bearer $SUPERALIGNED_WORKER_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"sessionId":"agent:main:whatsapp:dm:owner","prompt":"How do we deploy services?"}'
```

By default (`allow_dm_in_groups = false`), group and channel sessions (detected from OpenClaw `sessionKey` / `sessionId` or `chatType: "group"` / `"channel"` / `isGroup: true`) are scoped to `openclaw:group:<channel>:<peer>` for both capture and recall, preventing private DM memories from leaking into group chats. For custom worker routing, `allow_dm_in_groups`, `capture_tools`, `idle_flush_ms`, or per-graph instructions, mount a `worker.toml` file into the `worker` container and set `SUPERALIGNED_WORKER_CONFIG=/etc/superaligned/worker.toml`:

```yaml
services:
  worker:
    environment:
      SUPERALIGNED_WORKER_CONFIG: /etc/superaligned/worker.toml
    volumes:
      - ./worker.toml:/etc/superaligned/worker.toml:ro
```

## Authentication

The engine image sets `SUPERALIGNED_AUTH_MODE=tokens`. Requests to `/v1` or `/mcp` without a valid bearer token return `401` (`unauthenticated`); `/healthz` and `/readyz` need no token.

`SUPERALIGNED_ADMIN_TOKEN` declares one account, `admin`, with full catalog (`admin`, `graph-create`) and per-graph (`*`) scopes. It must be at least 32 characters (`openssl rand -hex 32`). To rotate it, set a new value and restart. For multiple accounts, per-graph token grants, or delegating service tokens (`delegate = true`), run `superaligned serve` with a `config.toml` config file; see [configuration.md](configuration.md#authentication).

`SUPERALIGNED_AUTH_MODE=none` admits every caller as an administrator and is accepted on loopback `SUPERALIGNED_LISTEN_ADDRESS` only (refused while `SUPERALIGNED_ADMIN_TOKEN` is set).

For `superaligned-worker`, set `SUPERALIGNED_WORKER_TOKEN` to require `Authorization: Bearer <token>` on `/aclp`, `/aclp/hooks/*` and `/retry`. `/retry` also accepts only loopback clients; `superaligned worker retry` calls it so a running worker re-queues `failed.jsonl` without a restart. Unauthorized requests return `401` (`{"error":"unauthorized"}`), while `/healthz` and `/readyz` remain unauthenticated for container probes.

## Environment reference

### Engine (`superaligned-server`)

`superaligned-server` reads no config file. Every setting comes from environment variables; empty or whitespace-only values count as unset. Secrets are `SUPERALIGNED_DATABASE_URL` and `SUPERALIGNED_ADMIN_TOKEN`.

| Variable                             | Default               | Rule                                                                                                                       |
| ------------------------------------ | --------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `SUPERALIGNED_DATABASE_URL`          | none                  | Required. A `postgres://` URL; see [Postgres](#postgres) for `sslmode` and `sslrootcert`                                   |
| `SUPERALIGNED_LISTEN_ADDRESS`        | `0.0.0.0`             | An IP address; `localhost` is refused                                                                                      |
| `SUPERALIGNED_LISTEN_PORT`           | `8787`                | The image sets `8787`                                                                                                      |
| `SUPERALIGNED_AUTH_MODE`             | `none`                | `none` or `tokens`; the image sets `tokens`. `none` requires loopback `SUPERALIGNED_LISTEN_ADDRESS`                        |
| `SUPERALIGNED_ADMIN_TOKEN`           | none                  | Required with `tokens`. Bearer token for `admin`, 32+ characters                                                           |
| `SUPERALIGNED_PUBLIC_URL`            | none                  | `http` or `https` URL with a host and no credentials; see [Reverse proxy](#reverse-proxy)                                  |
| `SUPERALIGNED_ALLOWED_HOSTS`         | none                  | Comma-separated extra `Host` names accepted alongside loopback and `SUPERALIGNED_PUBLIC_URL` (`compose.yml` sets `server`) |
| `SUPERALIGNED_PG_POOL_MAX`           | `10`                  | Largest connection pool, 4 to 1000                                                                                         |
| `SUPERALIGNED_HTTP_MAX_CONNECTIONS`  | `64`                  | Open HTTP connections, 1 to 65535                                                                                          |
| `SUPERALIGNED_PROJECTION_MEMORY_MB`  | `4096`                | Megabytes of in-memory projections across all graphs, 1 to 1048576                                                         |
| `SUPERALIGNED_VECTOR_MEMORY_MB`      | `512`                 | Megabytes of in-memory embedding vectors across all graphs, 1 to 1048576                                                   |
| `SUPERALIGNED_LOG_LEVEL`             | `info`                | `error`, `warn`, or `info`; see [Logs](#logs)                                                                              |
| `SUPERALIGNED_EMBEDDINGS_MODE`       | `off`                 | `off`, `ollama`, or `openai`. Anything but `off` turns semantic recall on                                                  |
| `SUPERALIGNED_EMBEDDINGS_BASE_URL`   | by mode               | OpenAI-compatible `/v1` endpoint. `https://api.openai.com/v1` for `openai`, `http://127.0.0.1:11434/v1` for `ollama`       |
| `SUPERALIGNED_EMBEDDINGS_MODEL`      | none                  | Embedding model, e.g. `text-embedding-3-small`. Required for `openai`                                                      |
| `SUPERALIGNED_EMBEDDINGS_API_KEY`    | none                  | Optional API key override for `[embeddings]` when using a remote OpenAI-compatible endpoint                                |
| `SUPERALIGNED_METRICS_ADDRESS`       | none                  | Optional dedicated Prometheus scrape listener (`ip` or `ip:port`, default port `9464`, e.g. `127.0.0.1:9464`)              |
| `OTEL_EXPORTER_OTLP_ENDPOINT`        | none                  | Optional OTLP/HTTP base URL for trace export (appends `/v1/traces`, e.g. `http://jaeger:4318`)                             |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | none                  | Optional exact OTLP/HTTP traces URL override (takes precedence over `OTEL_EXPORTER_OTLP_ENDPOINT`)                         |
| `OTEL_EXPORTER_OTLP_HEADERS`         | none                  | Optional comma-separated `key=value` headers sent to the OTLP collector (percent-decoded, never logged)                    |
| `OTEL_SERVICE_NAME`                  | `superaligned-server` | Service name attached to exported OpenTelemetry spans                                                                      |
| `OTEL_RESOURCE_ATTRIBUTES`           | none                  | Optional comma-separated `key=value` resource attributes attached to exported OpenTelemetry spans                          |
| `OTEL_TRACES_SAMPLER_ARG`            | `1.0`                 | Parent-based root trace sampling ratio in `0.0..=1.0` when an OTLP endpoint is configured                                  |
| `OTEL_SDK_DISABLED`                  | `false`               | Set to `true` to disable OTLP span export without unsetting other `OTEL_*` variables                                       |

To change the startup schema, import a YAML or JSON schema via `superaligned graph schema import` or `POST /v1/graphs/{graph}/schema/import`; see [Schemas](schemas/README.md).

### Worker (`superaligned-worker`)

`superaligned-worker` uses a minimal set of deployment and secret environment variables in Docker; empty or whitespace-only values count as unset. Listener address, port, and spool directory are set by CLI flags in `Dockerfile.worker` (`--listen 0.0.0.0 --port 8788 --state-dir /var/lib/superaligned`). Put routing, capture, and extraction tuning in a mounted `worker.toml` referenced by `SUPERALIGNED_WORKER_CONFIG`.

| Variable                                  | Default                                           | Rule                                                                                                                               |
| ----------------------------------------- | ------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `SUPERALIGNED_URL`                        | `http://127.0.0.1:8787`                           | Engine base URL (`compose.yml` sets `http://server:8787`)                                                                          |
| `SUPERALIGNED_TOKEN`                      | none                                              | Engine bearer token (`compose.yml` uses `SUPERALIGNED_ADMIN_TOKEN`)                                                                |
| `SUPERALIGNED_WORKER_TOKEN`               | none                                              | Optional bearer token required on `/aclp` and `/aclp/hooks/*`                                                                      |
| `SUPERALIGNED_PROVIDER`                   | `passthrough`                                     | `passthrough`, `openai`, `claude-code`, `codex`, `opencode`, `antigravity`, `pi`, `plasma`, `cursor`, `amp`, `goose`, or `copilot` |
| `SUPERALIGNED_LLM_BASE_URL`               | none                                              | Required for `openai`. OpenAI-compatible base URL                                                                                  |
| `SUPERALIGNED_LLM_MODEL`                  | none                                              | Required for `openai`; optional for harness CLI providers                                                                          |
| `SUPERALIGNED_LLM_API_KEY`                | none                                              | Optional bearer API key for `openai`                                                                                               |
| `SUPERALIGNED_GRAPH`                      | `default`                                         | Optional default target graph override for recall and writes                                                                       |
| `SUPERALIGNED_WORKER_CONFIG`              | none                                              | Optional path to a mounted `worker.toml` file for routing, `allow_dm_in_groups`, and policies                                      |
| `SUPERALIGNED_WORKER_MAX_CONCURRENCY`     | `4` (harness), `8` (API/pass)                     | Positive integer maximum concurrent extraction jobs                                                                                |
| `SUPERALIGNED_INJECT_MAX_ITEMS`           | `4`                                               | Positive integer maximum memory items injected per hook                                                                            |
| `SUPERALIGNED_INJECT_MAX_TOKENS`          | `600`                                             | Positive integer maximum token budget injected per hook                                                                            |
| `SUPERALIGNED_MID_TURN_INJECTION`         | `true`                                            | Enable mid-turn outbox draining on `tool.requested` (`PreToolUse`), `tool.finished`, and re-invocation hooks (`true`/`false`)      |
| `SUPERALIGNED_SESSION_DEDUP`              | `true`                                            | Deduplicate injected memory IDs per session (`true`/`false`)                                                                       |
| `SUPERALIGNED_SESSION_DEDUP_TURNS`        | `0`                                               | Prompts after which an unchanged injected item may return (`0` = whole session)                                                    |
| `SUPERALIGNED_HOLDOUT_RATE`               | `0.0` (off)                                       | Share of sessions (`0.0..=0.5`) that get no injected context, for measurement                                                      |
| `SUPERALIGNED_INJECT_PLAYBOOK_MAX_TOKENS` | `600`                                             | Positive integer token budget for matched playbooks, separate from flat memories                                                   |
| `SUPERALIGNED_STRICT_WORKSPACE`           | `true`                                            | Restrict recall to the active workspace plus global memories (`true`/`false`)                                                      |
| `SUPERALIGNED_MIN_RELEVANCE`              | unset (engine default `0.42`)                     | Minimum relevance threshold in `0.0..=1.0` (`0` disables threshold filtering)                                                      |
| `SUPERALIGNED_CURATOR_MODE`               | `async` if `base_url`+`model` resolve, else `off` | Async context curator mode: `off` or `async` (`on`/`true`/`false`)                                                                 |
| `SUPERALIGNED_CURATOR_BASE_URL`           | unset (inherits `llm_base_url` for `openai`)      | OpenAI-compatible HTTP(S) base URL for the async curator                                                                           |
| `SUPERALIGNED_CURATOR_MODEL`              | unset (inherits `llm_model` for `openai`)         | Model name for the async curator                                                                                                   |
| `SUPERALIGNED_CURATOR_API_KEY`            | unset (inherits `llm_api_key` if URL inherited)   | Optional bearer API key for the async curator                                                                                      |
| `SUPERALIGNED_WORKER_METRICS_ADDRESS`     | none                                              | Optional dedicated Prometheus scrape listener (`ip` or `ip:port`, default port `9465`, e.g. `127.0.0.1:9465`)                      |
| `OTEL_EXPORTER_OTLP_ENDPOINT`             | none                                              | Optional OTLP/HTTP base URL for worker trace export (appends `/v1/traces`)                                                         |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`      | none                                              | Optional exact OTLP/HTTP traces URL override for the worker                                                                        |
| `OTEL_EXPORTER_OTLP_HEADERS`              | none                                              | Optional comma-separated `key=value` headers sent to the OTLP collector (stripped from child harness processes)                    |
| `OTEL_SERVICE_NAME`                       | `superaligned-worker`                             | Service name attached to exported worker spans (`OTEL_WORKER_SERVICE_NAME` in `compose.yml`)                                       |
| `OTEL_RESOURCE_ATTRIBUTES`                | none                                              | Optional comma-separated `key=value` resource attributes attached to exported worker spans                                         |
| `OTEL_TRACES_SAMPLER_ARG`                 | `1.0`                                             | Parent-based root trace sampling ratio in `0.0..=1.0` for worker spans                                                             |
| `OTEL_SDK_DISABLED`                       | `false`                                           | Set to `true` to disable worker OTLP span export                                                                                   |

## Postgres

- Plain PostgreSQL 13 or later (no extra extensions required). `compose.yml` uses `postgres:18-alpine`.
- The role in `SUPERALIGNED_DATABASE_URL` needs `CREATE` on the database so `superaligned-server` can create the catalog schema (`memory`) and per-graph schemas (`memory_g_<name>`).
- The engine creates a trigger function in each graph schema, so the default `plpgsql` language must stay installed.
- Keep `SUPERALIGNED_PG_POOL_MAX` below your database's connection limit.
- Catalog tables live in schema `memory` by default; add `?schema=<name>` to `SUPERALIGNED_DATABASE_URL` to use another schema.
- Upgrading from 0.5.x renames schema `bfm` and its `bfm_g_<name>` graph schemas to `memory` and `memory_g_<name>` on first start; stop every pre-0.6 server and worker first, and see [Configuration](configuration.md) for the ownership it needs.
- On a systemd host, a PostgreSQL that runs as a regular (non-system) OS user loses its shared memory when that user's last login session ends, because systemd-logind defaults to `RemoveIPC=yes`. New connections then fail with `could not open shared memory segment "/PostgreSQL.NNN"`. Create the service user with `useradd --system`, or set `dynamic_shared_memory_type = mmap` in `postgresql.conf`, or set `RemoveIPC=no` in `/etc/systemd/logind.conf`. The local cluster that `superaligned` manages on Linux already uses `mmap`.

### TLS

Add `sslmode` to the URL query:

| `sslmode`                   | Behavior                                                                                        |
| --------------------------- | ----------------------------------------------------------------------------------------------- |
| `disable` (default, absent) | No TLS                                                                                          |
| `allow`, `prefer`           | TLS only if the server offers it, otherwise plaintext; certificate not verified                 |
| `require`, `no-verify`      | TLS always, connection fails without it; certificate not verified                               |
| `verify-ca`, `verify-full`  | TLS, chain and host name verified against `sslrootcert`, or the platform trust store when unset |

For a private CA, mount the CA file and pass its URL-encoded path as `sslrootcert`:

```yaml
services:
  server:
    environment:
      SUPERALIGNED_DATABASE_URL: postgres://memory:secret@db.example.com:5432/superaligned?sslmode=verify-full&sslrootcert=%2Frun%2Fcerts%2Fca.pem
    volumes:
      - ./ca.pem:/run/certs/ca.pem:ro
```

## Health

### Engine (`superaligned-server`)

| Path         | Meaning                                                 |
| ------------ | ------------------------------------------------------- |
| `/healthz`   | Liveness. Always `200` while the process runs           |
| `/readyz`    | Readiness. `200` `{"ok":true}`, or `503` `{"ok":false}` |
| `/v1/health` | Detailed health including database state; needs token   |

When `/readyz` returns `503`, the server log line `not ready` lists the reasons (`database_unreachable` or `schema_stale`). The Docker `HEALTHCHECK` runs `superaligned-server probe`.

### Worker (`superaligned-worker`)

| Path       | Meaning                                                                                                                                                                                          |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `/healthz` | Liveness, spool stats, active feature flags, and curator metrics (`ok`, `version`, `provider`, `model`, `default_graph`, `spool_sessions`, `spool_turns`, `failed_turns`, `features`, `curator`) |
| `/readyz`  | Readiness. Checks engine `/v1/health` and returns `200` `{"ok":true}` or `503` `{"ok":false,"error":"..."}`                                                                                      |

`/healthz` returns nested `features` (`curator`, `mid_turn_injection`, `session_instructions`, `session_dedup`, `strict_workspace`, `min_relevance`, `inject_max_items`, `inject_max_tokens`, `inject_min_score`, `inject_playbook_max_tokens`, `session_dedup_turns`) and `curator` (`mode`, `runs`, `queued`, `delivered`, `dropped_ungrounded`, `rewrites_rejected`, `dropped_dedup`, `errors`, `timeouts`) objects alongside top-level status and spool counts.

The worker Docker `HEALTHCHECK` runs `superaligned-worker probe` against `http://127.0.0.1:8788/healthz`.

## Updating

1. Take a point-in-time-recovery marker or `pg_dump`. Migrations only go forward.
2. Update `SUPERALIGNED_VERSION` (or image tags in `compose.yml`) and run `docker compose pull && docker compose up -d --wait` (or `--build` from source).
3. Before `server` starts, the one-shot `db-rename` service renames the PostgreSQL role `bfm` left by an earlier release to `memory` and its database `bfm` to `superaligned`, and does nothing when they already exist. The database rename needs no other session on `bfm`, so it waits about 10 seconds for one to end and never ends sessions itself. If `bfm` is still in use, usually by the outgoing server, the service keeps the database and its name, logs the reason and succeeds; `server` then finds no `superaligned` database and uses `bfm` for that run. To finish the rename, run `docker compose stop server`, then `docker compose up -d --wait`. A role renamed this way keeps a SCRAM password; an MD5 password is cleared and must be set again.
4. On boot, `superaligned-server` creates any missing schema under a PostgreSQL advisory lock and refuses a database at another schema version, then `/readyz` turns `200` and `worker` replays any buffered spool turns from `workerdata`.

## Backups

Use your PostgreSQL provider's point-in-time recovery, or run `pg_dump` against the bundled `db` service.

## Reverse proxy

`superaligned-server` accepts requests only for loopback hosts, its bind address, and the host of `SUPERALIGNED_PUBLIC_URL`; any other `Host` header is refused. Requests with a cross-origin `Origin` header are refused and no CORS headers are sent. Behind a proxy, set `SUPERALIGNED_PUBLIC_URL`:

```bash
export SUPERALIGNED_PUBLIC_URL=https://superaligned.example.com
docker compose up -d --wait
```

Caddy example:

```caddyfile
superaligned.example.com {
    reverse_proxy 127.0.0.1:8787
}
```

Serve public deployments over TLS only. If you expose `superaligned-worker` beyond loopback or a private Docker network, always set `SUPERALIGNED_WORKER_TOKEN` and terminate TLS at your reverse proxy.

## Coolify

Create a Docker Compose resource from this repository and select `compose.yml`:

1. Set `POSTGRES_PASSWORD`, `SUPERALIGNED_ADMIN_TOKEN`, `SUPERALIGNED_WORKER_TOKEN`, and `SUPERALIGNED_PUBLIC_URL`.
2. Assign your domain to the `server` service on port `8787` (and optionally to `worker` on port `8788` if remote hooks connect over HTTPS).
3. Set the health check path to `/readyz`.

## Running two replicas

Two `superaligned-server` replicas can serve the same database at once. Every process-local cache in the engine is checked against storage before it is used, so a write, rebind, drop, erase or gc on one replica is visible to the other on its next request, with no restart and no idle wait.

| Cache                                | Across replicas | Why                                                                                                                                                                                                                                                                     |
| ------------------------------------ | --------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Projection (per graph and namespace) | Safe            | Every load reads `memory_revision`, the alias table and the principal from Postgres. It patches from the local change log only when that log holds every revision in the range, and rebuilds fully otherwise. Entity erases and gc changes also move `memory_revision`. |
| Node BM25 index                      | Safe            | Keyed by the graph revision, which is read from Postgres on every query.                                                                                                                                                                                                |
| Graph handles                        | Safe            | Each `get` reads the graph row, the identity of the graph's PostgreSQL schema, and any pinned schema back from Postgres. A rebind, a recreated PostgreSQL schema, or an erase in the pinned schema reopens the handle, and a dropped graph returns not found.           |
| Schema cache                         | Safe            | An entry is used only while the schema graph identity and its current revision match Postgres.                                                                                                                                                                          |
| Embeddings                           | Safe            | Vectors live in Postgres. Vectors held in memory are used only while the graph revision and the embedding revision match Postgres. A database trigger raises the embedding revision with every change of a vector.                                                      |

Each open graph also keeps the vectors of its last 128 query texts in memory for up to an hour, keyed by the model settings and a hash of the text. `superaligned embeddings rebuild` empties that list only on the replica that runs it. If the weights behind the same model name change, run `superaligned embeddings rebuild` on one replica and then restart the others. Until then they can search the new vectors with query vectors of the old weights for up to an hour.

Both replicas run the embedding backfill. During an overlap they can embed the same pending rows, which costs duplicate provider calls. The stored result is the same because writes are upserts.

Run one `superaligned-worker` container per spool volume.

## Logs

`superaligned-server` logs are one JSON object per line on stderr (`ts`, `level`, `component`, `msg`), filtered by `SUPERALIGNED_LOG_LEVEL` (`error`, `warn`, `info`). Every request log and inner log emitted during a request carries `request_id`, `trace_id`, and `span_id` for direct correlation with distributed traces.

## Observability

Both `superaligned-server` and `superaligned-worker` emit standard self-hosted infrastructure telemetry with zero external runtime dependencies: Prometheus `/metrics`, W3C `traceparent` trace propagation, structured JSON log correlation, and opt-in OTLP/HTTP JSON trace export.

### Local observability stack (Prometheus + Jaeger)

Run the bundled overlay alongside `compose.yml` to start Prometheus (`http://127.0.0.1:9090`) and Jaeger (`http://127.0.0.1:16686`) pre-wired to scrape metrics and receive distributed traces from both `server` and `worker`:

```bash
docker compose -f compose.yml -f compose.observability.yml up -d --wait
```

### Prometheus metrics

Metrics are available in two ways:

1. **Dedicated metrics listener (recommended for Docker / Kubernetes):** set `SUPERALIGNED_METRICS_ADDRESS` on the engine (default port `9464` if given a bare IP, e.g. `0.0.0.0:9464` inside a private Docker network or `127.0.0.1:9464` on a host) and `SUPERALIGNED_WORKER_METRICS_ADDRESS` on the worker (default port `9465`, e.g. `0.0.0.0:9465`). The dedicated listener exposes only `GET`/`HEAD` `/metrics`, `/healthz`, and `/readyz` and refuses all API and MCP paths with `404`.
2. **Main port endpoint:** `GET /v1/metrics` on the engine requires an `admin` catalog bearer token under `SUPERALIGNED_AUTH_MODE=tokens` (and works directly on loopback under `auth_mode = "none"`). `GET /metrics` on the worker requires `SUPERALIGNED_WORKER_TOKEN` when set, or loopback-only access when unset.

Key engine metrics (`superaligned_*`):

- `superaligned_http_requests_total{method,route,status_class}`, `superaligned_http_request_duration_seconds{route}`, `superaligned_http_in_flight_requests`
- `superaligned_mcp_calls_total{tool,outcome}`, `superaligned_mcp_call_duration_seconds{tool}`
- `superaligned_recall_total{outcome}`, `superaligned_recall_duration_seconds`, `superaligned_recall_hits`
- `superaligned_batch_ops_total{op,outcome}`
- `superaligned_store_queries_total{op,outcome}`, `superaligned_store_query_duration_seconds{op}`
- `superaligned_otel_spans_exported_total`, `superaligned_otel_spans_dropped_total`, `superaligned_build_info`, `superaligned_process_uptime_seconds`

Key worker metrics (`superaligned_worker_*`):

- `superaligned_worker_hooks_total{harness,event,outcome}`, `superaligned_worker_hook_duration_seconds{harness}`
- `superaligned_worker_extractions_total{provider,outcome}`, `superaligned_worker_extraction_duration_seconds{provider}`
- `superaligned_worker_spool_sessions`, `superaligned_worker_spool_turns`, `superaligned_worker_failed_turns`
- `superaligned_worker_curator_runs_total`, `superaligned_worker_curator_delivered_total`, `superaligned_worker_curator_errors_total`, `superaligned_worker_curator_timeouts_total`

### OpenTelemetry traces (OTLP/HTTP JSON)

Set `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) to export spans over OTLP/HTTP JSON to Jaeger, Grafana Tempo, SigNoz, or any OpenTelemetry Collector:

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT=http://otel-collector:4318
export OTEL_TRACES_SAMPLER_ARG=1.0
```

Incoming W3C `traceparent` and `tracestate` headers are validated, propagated from worker hooks and background extractions into engine HTTP and MCP calls, and echoed on responses. Exported spans cover HTTP requests, MCP calls (`mcp.call`), recall (`memory.recall`), lexical search (`memory.search_lexical`), graph queries (`memory.query`), batch applies (`memory.apply_batch`), consolidation (`memory.consolidate`), PostgreSQL transactions (`postgres.*`), and worker pipelines (`worker.hook`, `worker.extract`, `worker.llm`, `worker.engine_write`). Spans are batched asynchronously with bounded non-blocking backpressure and flushed on graceful shutdown. Prompts, memory contents, query strings, bearer tokens, and `OTEL_EXPORTER_OTLP_HEADERS` are never included in spans, metrics, or logs.
