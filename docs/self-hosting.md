# Self-hosting

BFM self-hosts as one Docker image, `bfm-server`, plus a PostgreSQL database. Updating means pulling a new image tag. The image holds no embedded database and runs as a single replica for one organization.

## Quickstart

The repository ships a `compose.yml` with `bfm-server` and a pgvector PostgreSQL. This path needs no provider keys: extraction and embeddings are off, and recall is keyword-only.

```bash
git clone git@github.com:superaligned-to/bfm.git
cd bfm
export POSTGRES_PASSWORD="$(openssl rand -hex 16)"
export BFM_ADMIN_TOKEN="$(openssl rand -hex 32)"
docker compose up -d --build --wait
curl -i http://127.0.0.1:8787/readyz
curl -s http://127.0.0.1:8787/v1/me -H "authorization: Bearer $BFM_ADMIN_TOKEN"
```

`/readyz` answers `200` with `{"ok":true}` once the database is reachable and migrated. `--build` builds the image locally as `ghcr.io/superaligned-to/bfm:local`. To run a released image instead, use `BFM_VERSION=0.2.0 docker compose up -d --no-build --wait`; releases are tagged `ghcr.io/superaligned-to/bfm:<version>` for amd64 and arm64. The port is published on loopback only. The image runs with `BFM_AUTH_MODE=tokens`, so every `/v1` and `/mcp` request needs the header `Authorization: Bearer <token>`; `BFM_ADMIN_TOKEN` is the token of the account `admin`, and `/v1/me` answers that account. Keep the token: the server stores only its SHA-256. Edit the `ports` entry in `compose.yml` to use a host port other than `8787`.

Check that it works: link two facts to one entity, look at the graph, and recall through the link.

```bash
auth="authorization: Bearer $BFM_ADMIN_TOKEN"
for fact in 'Orbit stores everything in PostgreSQL 18.' 'Orbit deploys go through Coolify.'; do
  curl -s http://127.0.0.1:8787/v1/memories -H "$auth" -H 'content-type: application/json' \
    -d "{\"content\":\"$fact\",\"category\":\"fact\",\"entityRef\":\"project:orbit\"}"
done
curl -s http://127.0.0.1:8787/v1/graph -H "$auth" | jq '.edges'
curl -s http://127.0.0.1:8787/v1/recalls -H "$auth" -H 'content-type: application/json' \
  -d '{"prompt":"How do we ship Orbit?"}' | jq -r .context
```

More calls, including turns and document ingest, are in [api.md](api.md).

Stop the stack with `docker compose down`; add `-v` to delete the database and `/data` volumes.

### Add provider keys

`compose.yml` passes only a few variables to the container. Put the rest in a `compose.override.yml` next to it; Compose loads it automatically.

```yaml
services:
  bfm:
    environment:
      BFM_LLM_API_KEY: ${BFM_LLM_API_KEY:?set BFM_LLM_API_KEY}
      BFM_EMBEDDING_MODEL: text-embedding-3-small
      BFM_EMBEDDING_API_KEY: ${BFM_EMBEDDING_API_KEY:?set BFM_EMBEDDING_API_KEY}
```

Export both keys, then run `docker compose up -d --wait` again. `BFM_LLM_API_KEY` turns on extraction. Embeddings stay off until you delete the embedding driver line from the `environment` block of `compose.yml`. Point `BFM_LLM_BASE_URL` and `BFM_EMBEDDING_BASE_URL` at any OpenAI-compatible endpoint.

## Authentication

The image sets `BFM_AUTH_MODE=tokens`. A request to `/v1` or `/mcp` without the bearer token of an account answers `401` with code `unauthenticated`; `/healthz` and `/readyz` need no token. The token is looked up on every request.

`BFM_ADMIN_TOKEN` declares one account, `admin`, whose token it is. It must be at least 32 letters, digits, `_` or `-`; `openssl rand -hex 32` makes one. The server refuses to start in this mode without an administrator, and prints that it needs one. To change the token, set a new value and restart: the old token stops working at that start. More accounts need a config file, which `bfm serve` reads and `bfm-server` does not; see [configuration.md](configuration.md#authentication).

`BFM_AUTH_MODE=none` admits every caller as an administrator. It is accepted on a loopback `BFM_LISTEN_ADDRESS` only, so it cannot serve from a container, and it is refused while `BFM_ADMIN_TOKEN` is set. The ACLP listener for agent hooks runs only in that mode.

## Environment reference

`bfm-server` reads no config file. Every setting is an environment variable, and an empty or whitespace-only value counts as unset. Secrets are `BFM_DATABASE_URL`, `BFM_ADMIN_TOKEN`, `BFM_LLM_API_KEY` and `BFM_EMBEDDING_API_KEY`.

| Variable                   | Default             | Rule                                                                                      |
| -------------------------- | ------------------- | ----------------------------------------------------------------------------------------- |
| `BFM_DATABASE_URL`         | none                | Required. A `postgres://` URL; see [Postgres](#postgres) for `sslmode` and `sslrootcert`  |
| `BFM_LLM_API_KEY`          | none                | Optional. Turns on extraction                                                             |
| `BFM_LLM_BASE_URL`         | none                | OpenAI-compatible endpoint for extraction                                                 |
| `BFM_MODEL_FAST`           | none                | Model for extraction                                                                      |
| `BFM_MODEL_DEEP`           | none                | Model for the deeper passes                                                               |
| `BFM_EMBEDDING_API_KEY`    | none                | Optional                                                                                  |
| `BFM_EMBEDDING_DRIVER`     | `openai-compatible` | `openai-compatible` or `none`; `none` turns embeddings off                                |
| `BFM_EMBEDDING_MODEL`      | none                | Embedding model name                                                                      |
| `BFM_EMBEDDING_BASE_URL`   | none                | Must be a URL                                                                             |
| `BFM_EMBEDDING_DIMENSIONS` | none                | Integer                                                                                   |
| `BFM_LISTEN_ADDRESS`       | `0.0.0.0`           | An IP address; `localhost` is refused                                                     |
| `BFM_LISTEN_PORT`          | `8787`              | The image sets `8787`                                                                     |
| `BFM_AUTH_MODE`            | `none`              | `none` or `tokens`; the image sets `tokens`. `none` needs a loopback listen address       |
| `BFM_ADMIN_TOKEN`          | none                | Required with `tokens`. The bearer token of the account `admin`, 32 characters or more    |
| `BFM_PUBLIC_URL`           | none                | `http` or `https` URL with a host and no credentials; see [Reverse proxy](#reverse-proxy) |
| `BFM_PG_POOL_MAX`          | `10`                | Largest connection pool, 4 to 1000                                                        |
| `BFM_HTTP_MAX_CONNECTIONS` | `64`                | Open HTTP connections, 1 to 65535                                                         |
| `BFM_PROJECTION_MEMORY_MB` | `4096`              | Megabytes of projections kept in memory across all graphs, 1 to 1048576                   |
| `BFM_DEFAULT_ONTOLOGY`     | `default`           | A bundled or custom profile ID, or `none` to skip the base                                |
| `BFM_DATA_DIR`             | `/data`             | Scratch state directory; the image declares it a volume                                   |
| `BFM_STORAGE_DRIVER`       | `postgres`          | Only `postgres` is accepted; leave it unset                                               |
| `BFM_CACHE_DRIVER`         | `none`              | `none` or `memory`                                                                        |
| `BFM_LOG_LEVEL`            | `info`              | `error`, `warn` or `info`; see [Metrics and logs](#metrics-and-logs)                      |
| `BFM_METRICS_LISTEN`       | none                | `host:port` for the metrics listener; unset starts none                                   |

The server exits at boot if a value is invalid. For a custom ontology, set `HOME` and mount the [profile file](configuration.md#profiles) at `$HOME/.bfm/profiles/<id>.toml`. Restart the server after editing the file.

## Postgres

- PostgreSQL 13 or later.
- pgvector is optional. With the extension, embeddings are stored as `vector` and ranked in SQL. Without it, they fall back to `real[]` and are ranked in the server. `compose.yml` uses the `pgvector/pgvector` image.
- The role in `BFM_DATABASE_URL` needs `CREATE` on the database, because `bfm-server` creates and migrates its own tables on boot. Creating the `vector` extension also needs a role allowed to do it; otherwise the portable path is used.
- Keep the pool below the server's connection limit: `BFM_PG_POOL_MAX` connections are held at most.
- Tables live in the schema `bfm`. Add `?schema=<name>` to the URL to use another schema of the same database.

### TLS

Add `sslmode` to the URL query.

| `sslmode`                   | Behavior                                                                                        |
| --------------------------- | ----------------------------------------------------------------------------------------------- |
| `disable` (default, absent) | No TLS                                                                                          |
| `allow`, `prefer`           | TLS only if the server offers it, otherwise plaintext; certificate not verified                 |
| `require`, `no-verify`      | TLS always, connection fails without it; certificate not verified                               |
| `verify-ca`, `verify-full`  | TLS, chain and host name verified against `sslrootcert`, or the platform trust store when unset |

Any other value is refused at boot. For a provider with a private CA, mount the CA file into the container and give its path, URL-encoded, as `sslrootcert`:

```yaml
services:
  bfm:
    environment:
      BFM_DATABASE_URL: postgres://bfm:secret@db.example.com:5432/bfm?sslmode=verify-full&sslrootcert=%2Frun%2Fcerts%2Fca.pem
    volumes:
      - ./ca.pem:/run/certs/ca.pem:ro
```

An unreadable `sslrootcert` file stops the boot with an error.

## Health

| Path         | Meaning                                                 |
| ------------ | ------------------------------------------------------- |
| `/healthz`   | Liveness. Always `200` while the process runs           |
| `/readyz`    | Readiness. `200` `{"ok":true}`, or `503` `{"ok":false}` |
| `/v1/health` | Details, including the database state; needs the token  |

When `/readyz` answers `503`, the server log line `not ready` lists the reasons: `database_unreachable`, `schema_stale` or `embeddings_warming`. The image's Docker `HEALTHCHECK` runs `bfm-server probe`, which calls `/readyz` on `BFM_LISTEN_PORT`.

## Updating

1. Take a provider point-in-time-recovery marker or run `pg_dump`. Migrations only go forward; a new image cannot be rolled back onto an older schema.
2. Edit the `image` tag in `compose.yml` to the new tag and run `docker compose pull && docker compose up -d --wait`. Without a registry, run `docker compose up -d --build --wait` from the new source.
3. On boot the server applies pending migrations under a Postgres advisory lock, then `/readyz` turns `200`.

To go back, restore the database from step 1 and run the old tag.

## Backups

Back up the database through your provider's point-in-time recovery. With the bundled compose database, run `pg_dump` against the `db` service instead.

## Reverse proxy

`bfm-server` accepts requests only for loopback hosts and the host of `BFM_PUBLIC_URL` (and the bind address); any other `Host` header is refused. A request that carries an `Origin` header is refused unless the origin is the address the request was sent to, so a web page on another site cannot call the API; the server sends no CORS headers. Behind a proxy, set it to the public address:

```bash
export BFM_PUBLIC_URL=https://bfm.example.com
docker compose up -d --wait
```

A Caddy example that terminates TLS and forwards to the published port:

```caddyfile
bfm.example.com {
    reverse_proxy 127.0.0.1:8787
}
```

Caddy passes the original `Host` through, so no other setting is needed. Clients still send the bearer token, so serve the public address over TLS only.

## Coolify

Create a Docker Compose resource from this repository and select `compose.yml`.

1. Set `POSTGRES_PASSWORD`, `BFM_ADMIN_TOKEN` and `BFM_PUBLIC_URL` as environment variables, and the provider keys if you use them.
2. Assign your domain to the `bfm` service on port `8787`.
3. Set the health check path to `/readyz`.

Updating is a redeploy of a new tag, after the backup step in [Updating](#updating).

## Single replica

Run one `bfm-server` container. The cache and the metrics live in each process, and nothing coordinates two servers. Scaling out is not supported.

## Metrics and logs

Set `BFM_METRICS_LISTEN` to serve Prometheus metrics on a separate listener. Inside a container bind all interfaces, then scrape from the compose network:

```yaml
services:
  bfm:
    environment:
      BFM_METRICS_LISTEN: 0.0.0.0:9464
```

A non-loopback metrics address is accepted only with `BFM_AUTH_MODE=tokens`, and requests to it require an `Authorization: Bearer <token>` whose token holds `catalog = ["admin"]`. Loopback binds (`127.0.0.1` or `::1`) remain unauthenticated for local scraping.

`GET /metrics` on that listener returns Prometheus text format 0.0.4. The public listener never serves it, so do not publish port `9464` to the internet: leave it out of `ports` and let Prometheus reach it over the private network. The families are listed in [configuration.md](configuration.md#metrics). To check it from the host with an admin token, run `docker run --rm --network <project>_default alpine wget -qO- --header="Authorization: Bearer $BFM_ADMIN_TOKEN" http://bfm:9464/metrics`, where `<project>` is the Compose project name.

Logs are one JSON object per line on stdout, with `ts`, `level`, `component` and `msg`. `BFM_LOG_LEVEL` sets the lowest level written: `error`, `warn` or `info`. Read them with `docker compose logs bfm`.

## Upgrading from 0.1

0.2.0 removes features, and a 0.1 install refuses to start until its configuration and data match.

- Namespaces are gone. A store with data under a namespace other than `default` refuses to start and prints the SQL that renames it. Back up the database, run the SQL, then start again. Remove `default_namespace` and `namespaces` from the configuration; profile ids go in a top-level `profiles` list.
- Storage is PostgreSQL only. Move a SQLite store to PostgreSQL with 0.1 (`bfm migrate-store`) before upgrading.
- The Codex, Claude and opencode settings are gone; remove them. `llm_provider` now takes the values in [configuration.md](configuration.md#models), and the default is an OpenAI-compatible endpoint: `llm_base_url`, `llm_api_key`, `model_fast`, `model_deep`.
- Tuning settings became constants. A configuration that still holds a removed key fails with `Unrecognized key(s)` and names the key; delete it. [configuration.md](configuration.md) lists the settings that remain.
- `ui_origins` is replaced by `public_url`. Browser access from other origins is removed, with the dashboard.
- Settings are no longer stored in the database. A store that still holds a settings document refuses to start and prints the lines to copy into the config file and the SQL that deletes the document. Per-agent overrides are gone.
- A server on a non-loopback address needs `BFM_AUTH_MODE=tokens` and an administrator token. `BFM_ALLOW_OPEN_NETWORK` was removed.
- `POST /v1/purges` with `apply: true` needs `expect`, the count a dry run returned.
