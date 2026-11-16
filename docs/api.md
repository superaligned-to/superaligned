# HTTP API

JSON over HTTP on port 8787. [openapi.json](openapi.json) lists every route.
Errors answer `{error: {code, message}}` with a stable `code`. Add
`?namespace=<name>` to any call to use another namespace.

## Link facts to an entity

`entityRef` puts a memory on an entity node. Every memory with
`project:orbit` hangs off `entity:project:orbit`, and recall walks those edges.

```bash
curl -fsS localhost:8787/v1/memories -H 'Content-Type: application/json' \
  -d '{"content":"Orbit stores everything in PostgreSQL 18.","category":"decision",
       "entityRef":"project:orbit","structuredAttributes":{"owner":"platform"}}'

curl -fsS localhost:8787/v1/memories -H 'Content-Type: application/json' \
  -d '{"content":"Orbit deploys go through Coolify.","category":"fact","entityRef":"project:orbit"}'
```

## Feed it raw material

Most memories should come from what already happened. Send conversation turns
and the server extracts facts, entities and the relations between them.
`flush` extracts now instead of waiting for more turns. Extraction needs a model;
see [configuration.md](configuration.md). Without a working key the call
answers `503 unavailable` naming `llm_api_key`, and the turn is still kept and
recalled as a source turn.

```bash
curl -fsS localhost:8787/v1/turns -H 'Content-Type: application/json' \
  -d '{"sessionKey":"chat-42","role":"user","content":"We are moving Orbit off Redis, it keeps running out of memory.","flush":true}'
```

Documents, facts and events from other systems go through the queue.
`externalId` makes a retry a duplicate instead of a second copy.

```bash
curl -fsS localhost:8787/v1/ingest -H 'Content-Type: application/json' \
  -d '{"items":[{"source":"wiki","kind":"document","externalId":"wiki:orbit-runbook",
       "payload":{"title":"Orbit runbook","text":"Orbit is owned by the platform team. Rollbacks use the previous image tag."}}]}'

curl -fsS 'localhost:8787/v1/ingest-log?limit=5'
```

Streams of NDJSON go to `POST /v1/ingest/stream`; see [ingest.md](ingest.md).

## Read the graph

Memory nodes, entity nodes and the edges recall walks. `asOf` returns the graph
as it was believed at that instant.

```bash
curl -fsS localhost:8787/v1/graph | jq '.edges[] | select(.to == "entity:project:orbit")'
curl -fsS 'localhost:8787/v1/graph?asOf=2026-01-01T00:00:00Z' | jq '.nodes | length'
```

## Recall

```bash
curl -fsS localhost:8787/v1/recalls -H 'Content-Type: application/json' \
  -d '{"prompt":"How do we ship Orbit?","maxHops":2,"trace":true}'

curl -fsS localhost:8787/v1/recalls -H 'Content-Type: application/json' \
  -d '{"prompt":"Which datastore did Orbit use in March?","asOf":"2026-03-31T00:00:00Z"}'
```

`context` is Markdown packed under a token budget, ready for a prompt. `trace`
returns the ranking behind it.
