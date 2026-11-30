# Self-hosting

BFM self-hosts as the `bfm-server` Docker image (the graph engine) plus a PostgreSQL database. The image holds no embedded database and runs as a single engine replica.

## Quickstart

The repository ships a `compose.yml` with `bfm-server` and a `pgvector/pgvector:pg18` PostgreSQL database. This default path needs no provider keys: embeddings are off (`BFM_EMBEDDING_DRIVER=none`) and the engine serves all graph, lexical search, query, traversal, projection, community, and keyword-recall endpoints directly.

```bash
git clone git@github.com:superaligned-to/bfm.git
cd bfm
export POSTGRES_PASSWORD="$(openssl rand -hex 16)"
export BFM_ADMIN_TOKEN="$(openssl rand -hex 32)"
docker compose up -d --build --wait
curl -i http://127.0.0.1:8787/readyz
curl -s http://127.0.0.1:8787/v1/graphs -H "authorization: Bearer $BFM_ADMIN_TOKEN"
```

`/readyz` answers `200` with `{"ok":true}` once the database is reachable and migrated. `--build` builds the image locally as `ghcr.io/superaligned-to/bfm:local`. To run a released image instead, set `BFM_VERSION=0.2.0 docker compose up -d --no-build --wait`; releases are tagged `ghcr.io/superaligned-to/bfm:<version>` for amd64 and arm64.

The port is published on loopback (`127.0.0.1:8787`) by default. The image runs with `BFM_AUTH_MODE=tokens`, so every `/v1` and `/mcp` request requires `Authorization: Bearer <token>`. `BFM_ADMIN_TOKEN` declares the `admin` account with full catalog and graph scopes; the server stores only its SHA-256 hash.

Verify the running engine by applying a batch to the `default` graph, reading edges, and running recall:

```bash
auth="authorization: Bearer $BFM_ADMIN_TOKEN"

curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/default/apply \
  -H "$auth" -H 'content-type: application/json' \
  -d '{
    "idempotency_key": "selfhost-check-1",
    "operations": [
      {"op": "write", "content": "Orbit stores everything in PostgreSQL 18.", "category": "decision", "entity_ref": "project:orbit"},
      {"op": "write", "content": "Orbit deploys go through Coolify.", "category": "fact", "entity_ref": "project:orbit"}
    ]
  }'

curl -fsS http://127.0.0.1:8787/v1/graphs/default/edges -H "$auth" | jq '.edges'
curl -fsS -X POST http://127.0.0.1:8787/v1/recalls \
  -H "$auth" -H 'content-type: application/json' \
  -d '{"prompt": "How do we ship Orbit?"}' | jq -r .context
```

See [api.md](api.md) for creating named graphs, importing ontologies, running projections and Leiden communities, and querying with `revision` / `as_of`.

Stop the stack with `docker compose down`; add `-v` to delete the database and `/data` volumes.

### Add embeddings

Put additional environment variables in a `compose.override.yml` next to `compose.yml`:

```yaml
services:
  bfm:
    environment:
      BFM_EMBEDDING_DRIVER: openai-compatible
      BFM_EMBEDDING_MODEL: text-embedding-3-small
      BFM_EMBEDDING_API_KEY: ${BFM_EMBEDDING_API_KEY:?set BFM_EMBEDDING_API_KEY}
```

Point `BFM_EMBEDDING_BASE_URL` at any OpenAI-compatible endpoint. The server takes no model settings.

## Authentication

The image sets `BFM_AUTH_MODE=tokens`. Requests to `/v1` or `/mcp` without a valid bearer token return `401` (`unauthenticated`); `/healthz` and `/readyz` need no token.

`BFM_ADMIN_TOKEN` declares one account, `admin`, with full catalog (`admin`, `graph-create`) and per-graph (`*`) scopes. It must be at least 32 characters (`openssl rand -hex 32`). To rotate it, set a new value and restart. For multiple accounts, per-graph token grants, or delegating service tokens (`delegate = true`), run `bfm serve` with a `bfm.toml` config file; see [configuration.md](configuration.md#authentication).

`BFM_AUTH_MODE=none` admits every caller as an administrator and is accepted on loopback `BFM_LISTEN_ADDRESS` only (refused while `BFM_ADMIN_TOKEN` is set).

## Environment reference

`bfm-server` reads no config file. Every setting comes from environment variables; empty or whitespace-only values count as unset. Secrets are `BFM_DATABASE_URL`, `BFM_ADMIN_TOKEN`, and `BFM_EMBEDDING_API_KEY`.

| Variable                   | Default   | Rule                                                                                       |
| -------------------------- | --------- | ------------------------------------------------------------------------------------------ |
| `BFM_DATABASE_URL`         | none      | Required. A `postgres://` URL; see [Postgres](#postgres) for `sslmode` and `sslrootcert`   |
| `BFM_EMBEDDING_API_KEY`    | none      | Optional                                                                                   |
| `BFM_EMBEDDING_DRIVER`     | `none`    | `none` or `openai-compatible`; `none` makes no server-side embedding calls                 |
| `BFM_EMBEDDING_MODEL`      | none      | Embedding model name                                                                       |
| `BFM_EMBEDDING_BASE_URL`   | none      | Must be a URL                                                                              |
| `BFM_EMBEDDING_DIMENSIONS` | none      | Integer                                                                                    |
| `BFM_LISTEN_ADDRESS`       | `0.0.0.0` | An IP address; `localhost` is refused                                                      |
| `BFM_LISTEN_PORT`          | `8787`    | The image sets `8787`                                                                      |
| `BFM_AUTH_MODE`            | `none`    | `none` or `tokens`; the image sets `tokens`. `none` requires loopback `BFM_LISTEN_ADDRESS` |
| `BFM_ADMIN_TOKEN`          | none      | Required with `tokens`. Bearer token for `admin`, 32+ characters                           |
| `BFM_PUBLIC_URL`           | none      | `http` or `https` URL with a host and no credentials; see [Reverse proxy](#reverse-proxy)  |
| `BFM_PG_POOL_MAX`          | `10`      | Largest connection pool, 4 to 1000                                                         |
| `BFM_HTTP_MAX_CONNECTIONS` | `64`      | Open HTTP connections, 1 to 65535                                                          |
| `BFM_PROJECTION_MEMORY_MB` | `4096`    | Megabytes of in-memory projections across all graphs, 1 to 1048576                         |
| `BFM_DATA_DIR`             | `/data`   | Scratch state directory; declared as a volume in the image                                 |
| `BFM_CACHE_DRIVER`         | `none`    | `none` or `memory`                                                                         |
| `BFM_LOG_LEVEL`            | `info`    | `error`, `warn`, or `info`; see [Logs](#logs)                                              |

To change the startup ontology, import a JSON ontology at runtime via `POST /v1/graphs/{graph}/ontology/import`; see [Ontologies](configuration.md#ontologies).

## Postgres

- PostgreSQL 13 or later.
- `pgvector` is required. BFM creates the `vector` extension on boot and refuses to start without it. `compose.yml` uses `pgvector/pgvector:pg18`.
- The role in `BFM_DATABASE_URL` needs `CREATE` on the database so `bfm-server` can create the extension, the catalog schema (`bfm`) and per-graph schemas.
- Keep `BFM_PG_POOL_MAX` below your database's connection limit.
- Catalog tables live in schema `bfm` by default; add `?schema=<name>` to `BFM_DATABASE_URL` to use another schema.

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
  bfm:
    environment:
      BFM_DATABASE_URL: postgres://bfm:secret@db.example.com:5432/bfm?sslmode=verify-full&sslrootcert=%2Frun%2Fcerts%2Fca.pem
    volumes:
      - ./ca.pem:/run/certs/ca.pem:ro
```

## Health

| Path         | Meaning                                                 |
| ------------ | ------------------------------------------------------- |
| `/healthz`   | Liveness. Always `200` while the process runs           |
| `/readyz`    | Readiness. `200` `{"ok":true}`, or `503` `{"ok":false}` |
| `/v1/health` | Detailed health including database state; needs token   |

When `/readyz` returns `503`, the server log line `not ready` lists the reasons (`database_unreachable`, `schema_stale`, or `embeddings_warming`). The Docker `HEALTHCHECK` runs `bfm-server probe`.

## Updating

1. Take a point-in-time-recovery marker or `pg_dump`. Migrations only go forward.
2. Update the `image` tag in `compose.yml` and run `docker compose pull && docker compose up -d --wait` (or `--build` from source).
3. On boot, `bfm-server` creates any missing schema under a PostgreSQL advisory lock and refuses a database at another schema version, then `/readyz` turns `200`.

## Backups

Use your PostgreSQL provider's point-in-time recovery, or run `pg_dump` against the bundled `db` service.

## Reverse proxy

`bfm-server` accepts requests only for loopback hosts, its bind address, and the host of `BFM_PUBLIC_URL`; any other `Host` header is refused. Requests with a cross-origin `Origin` header are refused and no CORS headers are sent. Behind a proxy, set `BFM_PUBLIC_URL`:

```bash
export BFM_PUBLIC_URL=https://bfm.example.com
docker compose up -d --wait
```

Caddy example:

```caddyfile
bfm.example.com {
    reverse_proxy 127.0.0.1:8787
}
```

Serve public deployments over TLS only.

## Coolify

Create a Docker Compose resource from this repository and select `compose.yml`:

1. Set `POSTGRES_PASSWORD`, `BFM_ADMIN_TOKEN`, and `BFM_PUBLIC_URL` (plus provider keys if used).
2. Assign your domain to the `bfm` service on port `8787`.
3. Set the health check path to `/readyz`.

## Single replica

Run one `bfm-server` container. In-memory projections and caches are process-local and not coordinated across replicas.

## Logs

Logs are one JSON object per line on stdout (`ts`, `level`, `component`, `msg`), filtered by `BFM_LOG_LEVEL` (`error`, `warn`, `info`).
