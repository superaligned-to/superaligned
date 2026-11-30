# Configuration

## Cheatsheet

```toml
# ~/.bfm/bfm.toml
database_url = "postgres://bfm:…@127.0.0.1:54329/bfm"   # bfm init writes it
listen_port = 8787
embedding_driver = "none"               # or "openai-compatible" with embedding_model
```

```bash
bfm init                        # starts PostgreSQL in Docker, writes bfm.toml
bfm serve                       # run the engine
bfm doctor                      # check config, storage, embeddings (--verify)
```

Every config file of a local install is TOML: `bfm.toml` (the install, default `./bfm.toml` or `~/.bfm/bfm.toml`), and `~/.bfm/harness.toml` (where agent hosts reach the daemon). Settings live in `bfm.toml` and the environment only.

## Diagnostics (`bfm doctor`)

`bfm doctor` makes no inference or embedding call. It prints the embedding route as `configured, not verified` when embeddings are on. Service readiness is not proof of embedding readiness.

`bfm doctor --verify` is the opt-in check. When embeddings are on, it prints what it is about to call and `synthetic input only; nothing from your memories or files is sent`, then makes one embedding call and checks the vector width. The line names the destination (`local` or `remote (<host>)`) and billing (`none`, `API key`, or `unknown`).

Any failure exits 1. An embedding failure carries one of these kinds:

| Failure kind   | Meaning                                | Fix                                                                  |
| -------------- | -------------------------------------- | -------------------------------------------------------------------- |
| `config`       | 404, unknown model, or bad URL         | Check `embedding_base_url` and `embedding_model`.                    |
| `credentials`  | 401 or 403, bad API key                | Check `embedding_api_key`.                                           |
| `unavailable`  | connection refused, timeout, 5xx       | Start or reach the service and run `bfm doctor --verify` again.      |
| `incompatible` | malformed answer or wrong vector width | Pick an embedding model, or set `embedding_dimensions` to its width. |
| `throttled`    | 429 or a quota message                 | Wait and run `bfm doctor --verify` again.                            |

Errors pass through the log scrubber so keys in provider messages are masked.

`bfm doctor` also reports which harnesses have BFM registered as an MCP server and whether the bridge reaches the server named in `~/.bfm/harness.toml`.

## Ontologies

Each named graph in BFM has its own isolated PostgreSQL schema and its own versioned ontology. When a graph is created via `POST /v1/graphs`, you bind its ontology to `"default"`, `"none"` (schema-free), `"metamodel"`, or another graph (`{"graph": "<name>", "revision": <n>}`). After creation, inspect or replace any graph's ontology at runtime with `GET /v1/graphs/{graph}/ontology` and `POST /v1/graphs/{graph}/ontology/import` (JSON); see [api.md](api.md#ontologies).

At startup BFM imports the bundled `default` ontology into the `ontology_default` graph, if it is absent, and binds the `default` graph to it. It defines:

- **10 categories:** `fact`, `decision`, `preference`, `commitment`, `relationship`, `principle`, `moment`, `skill`, `procedure`, `correction`.
- **4 entity prefixes:** `person`, `project`, `company`, `agent`.
- **7 edge types:** `about`, `co_occurs`, `supports`, `contradicts`, `elaborates`, `corrects`, `relation`. The engine manages `supersedes` internally to track replacements.

No built-in type is locked: import a replacement or extension into `ontology_default` or any other ontology graph at runtime.

## Embeddings

Embeddings are off by default (`embedding_driver = "none"`): lexical search, structured queries, graph algorithms, and caller-supplied vectors via `PUT /v1/graphs/{graph}/nodes/{id}/vectors` all work without them. Set `embedding_driver = "openai-compatible"` to have the server embed text.

Local embeddings use an OpenAI-compatible endpoint such as Ollama (`http://127.0.0.1:11434/v1`). BFM never runs or downloads an embedding model in-process; pull it first (for example `ollama pull nomic-embed-text`).

Changing `embedding_model` or `embedding_dimensions` creates a new vector space; restart the server (`bfm service restart`) so new writes index into the new space.

## Logging

`log_level` is `error`, `warn`, or `info` (default `info`); `BFM_LOG_LEVEL` overrides it. Output is one JSON object per line with `ts`, `level`, `component`, and `msg`. Each HTTP request logs a `request` line with `method`, `route` (template, never raw URL), `status`, `latency_ms`, and `request_id` (taken from `x-request-id` if valid, otherwise generated and echoed back).

## Storage

BFM stores everything in the PostgreSQL database named by `database_url`, which is required. The server needs the pgvector extension: BFM runs `create extension if not exists vector` on open and refuses to start if it is unavailable. Use a `pgvector/pgvector` image or a managed PostgreSQL that offers pgvector.

Locally, `bfm init` runs PostgreSQL in Docker (container `bfm-postgres`, volume `bfm-pg`, `127.0.0.1:54329`) and writes `database_url`. Everywhere else, set `database_url` to your server's URL.

| Key                    | Default | Meaning                                                          |
| ---------------------- | ------- | ---------------------------------------------------------------- |
| `pg_pool_max`          | `10`    | Largest PostgreSQL connection pool, 4 to 1000; read-only         |
| `http_max_connections` | `64`    | Open HTTP connections `bfm serve` accepts, 1 to 65535; read-only |

`bfm-server` (the Docker image binary) reads environment variables instead of a config file. Secrets are `BFM_DATABASE_URL`, `BFM_ADMIN_TOKEN`, and `BFM_EMBEDDING_API_KEY`. See [self-hosting.md](self-hosting.md) for the container deployment guide.

| Variable                   | Key                    | Default   |
| -------------------------- | ---------------------- | --------- |
| `BFM_CACHE_DRIVER`         | `cache_driver`         | none      |
| `BFM_LOG_LEVEL`            | `log_level`            | `info`    |
| `BFM_LISTEN_ADDRESS`       | `listen_address`       | `0.0.0.0` |
| `BFM_LISTEN_PORT`          | `listen_port`          | `8787`    |
| `BFM_AUTH_MODE`            | `auth_mode`            | `none`    |
| `BFM_PUBLIC_URL`           | `public_url`           | none      |
| `BFM_EMBEDDING_DRIVER`     | `embedding_driver`     | `none`    |
| `BFM_EMBEDDING_MODEL`      | `embedding_model`      | none      |
| `BFM_EMBEDDING_BASE_URL`   | `embedding_base_url`   | none      |
| `BFM_EMBEDDING_DIMENSIONS` | `embedding_dimensions` | none      |
| `BFM_PG_POOL_MAX`          | `pg_pool_max`          | `10`      |
| `BFM_HTTP_MAX_CONNECTIONS` | `http_max_connections` | `64`      |
| `BFM_PROJECTION_MEMORY_MB` | `projection_memory_mb` | `4096`    |

Only `BFM_CACHE_DRIVER` and `BFM_LOG_LEVEL` override a `bfm.toml` file; the rest apply when `bfm-server` builds its configuration from the environment. An empty or whitespace-only value counts as unset.

BFM keeps its engine catalog tables in schema `bfm` (override with `?schema=<name>` in `database_url`) and creates an isolated PostgreSQL schema per named graph.

## In-memory projection cache

Recall and graph reads serve the current revision of each graph from an in-memory per-graph projection (records, lexical index, facts, and graph topology). Each graph builds and refreshes independently.

| Key                    | Default | Meaning                                                                            |
| ---------------------- | ------- | ---------------------------------------------------------------------------------- |
| `projection_memory_mb` | `4096`  | Megabytes of projections kept in memory across all graphs, 1 to 1048576; read-only |

When total estimated projection memory exceeds the budget, the least recently used graph's projection is evicted and rebuilt on its next read. Historical `revision` reads are answered directly from PostgreSQL without building an in-memory projection. (Named, versioned subgraph projections managed via `/v1/graphs/{graph}/projections` are separate API resources; see [api.md](api.md#named-projections).)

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
- `grants`: per-graph scope map (`"*"` for all graphs, or specific graph names) with scopes from `["read", "write", "lifecycle", "ontology-admin", "erase"]`.
- `delegate`: optional boolean (`true` allows service tokens to pass `BFM-On-Behalf-Of`).

```toml
auth_mode = "tokens"

[[users]]
id = "ada"                  # 1 to 64 lowercase letters, digits, _ or -; not local
name = "Ada Lovelace"
kind = "user"               # "user" or "service"
email = "ada@example.com"   # optional
disabled = false            # optional

[[tokens]]
id = "ada-laptop"
user = "ada"
hash = "<64 hex characters>"  # SHA-256 of the token
catalog = ["admin", "graph-create"]
grants = { "*" = ["read", "write", "lifecycle", "ontology-admin", "erase"] }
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

Generate a token and hash with `token="$(openssl rand -hex 32)"` and `printf %s "$token" | shasum -a 256`. At least one active token of an enabled user must hold `catalog = ["admin"]`.
