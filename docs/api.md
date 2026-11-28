# HTTP API

JSON over HTTP on port `8787` (default). [openapi.json](openapi.json) is the authoritative schema for every route, parameter, and response body. Errors return `{"error": {"code": "...", "message": "..."}}` with a stable `code`.

When `auth_mode = "tokens"` is enabled, every `/v1` and `/mcp` request requires `Authorization: Bearer <token>`. Service tokens with `delegate = true` may also send `BFM-On-Behalf-Of: <origin_token_id>` to operate within the intersection of both tokens' grants while attributing writes to the origin token.

Most read, search, query, projection, and graph-algorithm endpoints accept two optional point-in-time filters:

- `revision` (integer): pin an exact graph commit (transaction time).
- `as_of` (RFC 3339 timestamp): filter to nodes and edges valid at that instant (valid time).

## Graphs

BFM supports multiple named graphs. Each graph is isolated in its own PostgreSQL schema with its own revision counter, ontology, vector spaces, projections, community runs, and per-graph token grants (`read`, `write`, `lifecycle`, `ontology-admin`, `erase`). A graph named `default` is created automatically.

| Method & Path               | Scope          | Purpose                                       |
| --------------------------- | -------------- | --------------------------------------------- |
| `GET /v1/graphs`            | `admin`        | List all graphs in the catalog                |
| `POST /v1/graphs`           | `graph-create` | Create a named graph with an ontology binding |
| `GET /v1/graphs/{graph}`    | `read`         | Inspect a graph, its ontology, and `revision` |
| `DELETE /v1/graphs/{graph}` | `admin`        | Drop a graph and its PostgreSQL schema        |

`POST /v1/graphs` accepts `name` and an optional `ontology` binding: `"default"`, `"none"`, `"metamodel"`, or `{"graph": "<source_graph>", "revision": <n>}` to bind to another graph's ontology.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs \
  -H 'Content-Type: application/json' \
  -d '{"name": "orbit", "ontology": "default"}'

curl -fsS http://127.0.0.1:8787/v1/graphs/orbit
```

## Ontologies

Each graph has its own versioned ontology defining node types, edge types, properties, and constraints. You can export a graph's ontology at any revision and import a replacement or extension in JSON or TOML. No built-in type is locked: a graph can start with `ontology: "none"` or replace any type in `default`.

| Method & Path                             | Scope            | Query params                        | Purpose                              |
| ----------------------------------------- | ---------------- | ----------------------------------- | ------------------------------------ |
| `GET /v1/graphs/{graph}/ontology`         | `read`           | `format=json\|toml`, `revision=<n>` | Export the graph's ontology document |
| `POST /v1/graphs/{graph}/ontology/import` | `ontology-admin` | `format=json\|toml`                 | Import a JSON or TOML ontology       |

```bash
# Export as JSON (or ?format=toml)
curl -fsS 'http://127.0.0.1:8787/v1/graphs/orbit/ontology?format=json'

# Import a custom ontology (JSON)
curl -fsS -X POST 'http://127.0.0.1:8787/v1/graphs/orbit/ontology/import?format=json' \
  -H 'Content-Type: application/json' \
  -d '{
    "name": "orbit-ops",
    "node_types": [
      {"name": "service", "description": "A deployed service"},
      {"name": "incident", "description": "A production incident"}
    ],
    "edge_types": [
      {"name": "affects", "from": ["incident"], "to": ["service"], "weight": 0.8}
    ]
  }'
```

## Atomic mutation batches

`POST /v1/graphs/{graph}/mutate` (requires `write` scope) executes an ordered array of operations atomically in a single transaction, advancing the graph's `revision` by one. Passing `idempotency_key` makes retries safe: a repeated key returns `idempotent_replay: true` with the original results.

Supported `operations` entries (`"op"` field):

| `op`                | Key fields                                                                                                                                                          | Behavior                                                                                                                                                                                      |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `write`             | `content`, `category`, `entity_ref?`, `subject?`, `structured_attributes?`, `tags?`, `valid_at?`, `observed_at?`, `confidence?`, `sources?`, `links?`, `condition?` | Write a memory node with optional `condition`: `"always"` (default), `"if_absent_by_hash"`, or `"supersede_by_key"` / `{"supersede_by_key": {"cause": "direct"\|"correction"\|"dependency"}}` |
| `add_node`          | `type`, `ref_id?`, `properties?`, `valid_at?`, `invalid_at?`, `provenance?`                                                                                         | Create a typed graph node. `ref_id` lets later `add_edge` ops in the same batch reference it                                                                                                  |
| `set_node`          | `id`, `type`, `properties?`, `valid_at?`, `invalid_at?`, `provenance?`                                                                                              | Create a new version of an open node                                                                                                                                                          |
| `close_node`        | `id`                                                                                                                                                                | Close an open node and its incident edges at this revision                                                                                                                                    |
| `add_edge`          | `type`, `from`, `to`, `properties?`, `valid_at?`, `invalid_at?`, `provenance?`                                                                                      | Create a typed edge between existing node IDs or intra-batch `ref_id`s                                                                                                                        |
| `set_edge`          | `id`, `type`, `from`, `to`, `properties?`, `valid_at?`, `invalid_at?`, `provenance?`                                                                                | Create a new version of an open edge                                                                                                                                                          |
| `close_edge`        | `id`                                                                                                                                                                | Close an open edge at this revision                                                                                                                                                           |
| `retract`           | `target_id`, `cause?`, `reason?`, `session_key?`, `trigger?`                                                                                                        | Retract a node (`cause`: `"direct"`, `"correction"`, or `"dependency"`)                                                                                                                       |
| `add_links`         | `target_id`, `links`                                                                                                                                                | Append typed links (`supports`, `contradicts`, `elaborates`, `corrects`, `relation`) to a node                                                                                                |
| `update_attributes` | `target_id`, `patch`                                                                                                                                                | Merge keys into `structured_attributes` (`null` removes a key)                                                                                                                                |

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/orbit/mutate \
  -H 'Content-Type: application/json' \
  -d '{
    "idempotency_key": "orbit-init-1",
    "operations": [
      {
        "op": "add_node",
        "ref_id": "svc-api",
        "type": "service",
        "properties": {"name": "orbit-api", "owner": "platform"}
      },
      {
        "op": "add_node",
        "ref_id": "inc-42",
        "type": "incident",
        "properties": {"title": "Redis OOM on retry queue", "severity": "p1"}
      },
      {
        "op": "add_edge",
        "type": "affects",
        "from": "inc-42",
        "to": "svc-api"
      },
      {
        "op": "write",
        "content": "Orbit moved its job queue from Redis to PostgreSQL 18.",
        "category": "decision",
        "entity_ref": "project:orbit",
        "structured_attributes": {"owner": "platform"},
        "condition": {"supersede_by_key": {"cause": "direct"}},
        "sources": [{"kind": "slack", "url": "https://example.test/p17", "quote": "moving Orbit off Redis"}]
      }
    ]
  }'
```

## Reading and erasing nodes and edges

| Method & Path                          | Scope   | Query params                                       | Purpose                                                        |
| -------------------------------------- | ------- | -------------------------------------------------- | -------------------------------------------------------------- |
| `GET /v1/graphs/{graph}/nodes`         | `read`  | `type`, `limit`, `revision`, `as_of`               | List nodes in a graph                                          |
| `GET /v1/graphs/{graph}/nodes/{id}`    | `read`  | `revision`, `as_of`                                | Read a single node                                             |
| `DELETE /v1/graphs/{graph}/nodes/{id}` | `erase` | —                                                  | Hard-erase a node, all its versions, vectors, and derived rows |
| `GET /v1/graphs/{graph}/edges`         | `read`  | `type`, `from`, `to`, `limit`, `revision`, `as_of` | List edges in a graph                                          |
| `GET /v1/graphs/{graph}/edges/{id}`    | `read`  | `revision`, `as_of`                                | Read a single edge                                             |
| `GET /v1/graph`                        | `read`  | `asOf`, `attributes`                               | Read the `default` graph snapshot (nodes and edges)            |

`DELETE /v1/graphs/{graph}/nodes/{id}` is the hard-erase primitive: unlike `close_node` or `retract` (which preserve bitemporal history), `DELETE` permanently removes the node, its versions, and its vectors across all embedding spaces. Point-in-time backups taken before an erase remain immutable until those snapshots expire or are deleted.

## Retrieval primitives

Every retrieval route is graph-scoped and supports `revision` and `as_of` (and `timeout_ms` on search/query routes).

### Lexical search

`POST /v1/graphs/{graph}/search/lexical` searches node text with full-text ranking (no embedding model required).

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/orbit/search/lexical \
  -H 'Content-Type: application/json' \
  -d '{"text": "PostgreSQL job queue", "limit": 10}'
```

### Vector storage and search

Callers can attach vectors directly to any node in a named vector space (even when `embedding_driver = "none"`), and search either by `text` (using the configured embedding driver) or by caller-supplied `space` + `vector`:

- `PUT /v1/graphs/{graph}/nodes/{id}/vectors` (scope `write`): body `{"space": {"id": "custom-384", "model": "...", "dimensions": 384}, "vector": [...]}`.
- `POST /v1/graphs/{graph}/vectors/search` (scope `read`): body `{"text": "..."}` or `{"space": "custom-384", "vector": [...], "limit": 10}`.

### Hybrid search

`POST /v1/graphs/{graph}/search/hybrid` combines lexical, vector, and optional community scores with explicit `weights` (`lexical`, `vector`, `community`).

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/orbit/search/hybrid \
  -H 'Content-Type: application/json' \
  -d '{"text": "job queue datastore", "weights": {"lexical": 0.4, "vector": 0.6}, "limit": 10}'
```

### Structured node query

`POST /v1/graphs/{graph}/query` filters nodes by `type` and property predicates in `where`, with `order_by`, `order` (`"asc"` or `"desc"`), and `limit`.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/orbit/query \
  -H 'Content-Type: application/json' \
  -d '{"type": "service", "where": {"owner": "platform"}, "order_by": "name", "order": "asc", "limit": 20}'
```

### Traversal, path discovery, and PageRank

- `POST /v1/graphs/{graph}/traverse` — Best-first neighborhood traversal from `seeds` (array of node IDs or `{"id": "...", "score": 1.0}`), with `edge_types`, `edge_weights`, `direction` (`"outgoing"`, `"incoming"`, `"both"`), `max_hops`, `beam_width`, `min_score`, `hop_decay`, `max_nodes`, `max_edges`.
- `POST /v1/graphs/{graph}/paths` — Shortest-path discovery between `from` and `to`, with `edge_types`, `edge_weights`, `direction`, `max_hops`, `max_nodes`, `max_edges`.
- `POST /v1/graphs/{graph}/pagerank` — Personalized PageRank from `seeds`, with `edge_types`, `edge_weights`, `direction`, `damping`, `tolerance`, `max_iters`, `max_nodes`, `max_edges`, `limit`.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/orbit/traverse \
  -H 'Content-Type: application/json' \
  -d '{"seeds": ["node_1"], "edge_types": ["affects"], "direction": "both", "max_hops": 2, "beam_width": 20}'

curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/orbit/paths \
  -H 'Content-Type: application/json' \
  -d '{"from": "node_1", "to": "node_9", "max_hops": 4}'

curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/orbit/pagerank \
  -H 'Content-Type: application/json' \
  -d '{"seeds": [{"id": "node_1", "score": 1.0}], "damping": 0.85, "limit": 10}'
```

### Community-aware retrieval

`search/lexical`, `vectors/search`, `search/hybrid`, and `query` accept an optional `community` object referencing a stored community run:

```json
{
  "text": "retry queue",
  "community": {
    "run_id": "crun_01...",
    "level": 0,
    "expand": true,
    "community_ids": [2, 5],
    "weight": 0.25
  }
}
```

- `community_id` or `community_ids` filters results to specific communities.
- `expand: true` expands seed hits to all visible nodes sharing their communities.
- `weight` (on lexical, vector, and hybrid search; or `weights.community` on hybrid search) boosts community peers and scores expanded hits.

### Prompt-ready recall

`POST /v1/recalls` packs relevant context under a token budget into Markdown (`context`) ready for a prompt, with optional `maxHops`, `asOf`, `budgetTokens`, `withMemories`, and `trace`. Related routes: `GET /v1/recalls` (recall log), `POST /v1/recalls/feedback`, and `POST /v1/recalls/diagnoses`.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/recalls \
  -H 'Content-Type: application/json' \
  -d '{"prompt": "How do we ship Orbit?", "maxHops": 2, "trace": true}'
```

## Named projections

Projections define reusable, versioned subgraph views over a graph's nodes, weighted edge types, and temporal window (`{"kind": "any"}`, `{"kind": "as_of", "at": "..."}`, or `{"kind": "within", "from": "...", "to": "..."}`).

| Method & Path                                      | Scope            | Purpose                                                 |
| -------------------------------------------------- | ---------------- | ------------------------------------------------------- |
| `GET /v1/graphs/{graph}/projections`               | `read`           | List named projections                                  |
| `PUT /v1/graphs/{graph}/projections/{id}`          | `ontology-admin` | Create or publish a new version of a projection         |
| `GET /v1/graphs/{graph}/projections/{id}`          | `read`           | Read a projection (optional `?version=<n>`)             |
| `DELETE /v1/graphs/{graph}/projections/{id}`       | `ontology-admin` | Delete a projection                                     |
| `GET /v1/graphs/{graph}/projections/{id}/versions` | `read`           | List all versions of a projection                       |
| `GET /v1/graphs/{graph}/projections/{id}/resolve`  | `read`           | Resolve matching subgraph (`?version=<n>&revision=<r>`) |

```bash
curl -fsS -X PUT http://127.0.0.1:8787/v1/graphs/orbit/projections/incidents \
  -H 'Content-Type: application/json' \
  -d '{
    "definition": {
      "node_types": ["service", "incident"],
      "edge_types": {"affects": 1.0},
      "temporal": {"kind": "any"}
    }
  }'

curl -fsS http://127.0.0.1:8787/v1/graphs/orbit/projections/incidents/resolve
```

## Derived communities

Community detection runs Leiden clustering over a graph revision (or over a named projection) and stores hierarchical levels and memberships as derived data without mutating canonical nodes or edges.

| Method & Path                                          | Scope   | Purpose                                                                                                                                           |
| ------------------------------------------------------ | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `POST /v1/graphs/{graph}/communities/runs`             | `read`  | Create or look up a Leiden run (`revision`, `projection`, `projection_version`, `resolution`, `max_iterations`, `max_nodes`, `max_edges`, `seed`) |
| `GET /v1/graphs/{graph}/communities/runs`              | `read`  | List stored community runs                                                                                                                        |
| `GET /v1/graphs/{graph}/communities/runs/{id}`         | `read`  | Inspect a run and its hierarchy level summaries                                                                                                   |
| `DELETE /v1/graphs/{graph}/communities/runs/{id}`      | `write` | Delete a stored run and its levels/memberships                                                                                                    |
| `POST /v1/graphs/{graph}/communities/runs/{id}/cancel` | `read`  | Request cooperative cancellation of an in-flight run                                                                                              |
| `GET /v1/graphs/{graph}/communities/runs/{id}/levels`  | `read`  | Query hierarchy levels and parent-child community links                                                                                           |
| `GET /v1/graphs/{graph}/communities/runs/{id}/members` | `read`  | Query node memberships (`?level=<n>&community=<c>`)                                                                                               |
| `GET /v1/graphs/{graph}/communities/evolution`         | `read`  | Compare two runs (`?from=<run_a>&to=<run_b>&level=<n>`): classifies `continued`, `split`, `merged`, `born`, `dissolved`                           |

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/orbit/communities/runs \
  -H 'Content-Type: application/json' \
  -d '{"projection": "incidents", "resolution": 1.0, "seed": 42}'
```

## Ingestion, worker helpers, and lifecycle

Raw turns, documents, and external events go through the ingestion queue, which `bfm-worker` processes asynchronously and writes back via `/v1/graphs/{graph}/mutate`:

- **Ingestion**: `POST /v1/turns`, `POST /v1/ingest`, `POST /v1/ingest/stream`, `GET /v1/ingest-log`, `GET /v1/ingest-log/health`, `GET /v1/ingest-queue`, `GET /v1/ingest-queue/stats`, `POST /v1/ingest-queue/retry`, `GET /v1/activity`, `POST /v1/imports`, `GET /v1/imports/{id}`, `GET /v1/documents`. See [ingest.md](ingest.md).
- **Worker & provenance helpers**: `GET/POST /v1/graphs/{graph}/aliases`, `POST/GET /v1/graphs/{graph}/source-turns`, `GET /v1/graphs/{graph}/source-turns/{id}`, `POST /v1/graphs/{graph}/nodes/{id}/recurrence`, `POST /v1/graphs/{graph}/corrections/candidates`, `GET /v1/graphs/{graph}/extraction/snapshot`.
- **Lifecycle & purge**: `POST /v1/corrections/{id}/undo` (scope `lifecycle`) and `POST /v1/purges` (scope `erase`; dry-run first, then pass `apply: true` with `expect: <count>`).
- **Operational**: `GET /v1/health`, `GET /v1/me`, `GET /v1/diagnostics`, `GET /v1/settings` (plus unauthenticated `/healthz` and `/readyz`).
