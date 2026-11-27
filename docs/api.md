# HTTP API

JSON over HTTP on port 8787. [openapi.json](openapi.json) lists every route.
Errors answer `{error: {code, message}}` with a stable `code`.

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

## Say where a memory came from

A direct write can carry its evidence. `sources` records where the claim came
from: each source needs a `quote` (2,000 characters at most), an `id` or a
`url`, and may add `kind`, `title`, `author`, `channel`, `observedAt` and
`turnId`. `links` draws edges to stored memories: `kind` is `supports`,
`contradicts`, `elaborates`, `corrects` or `relation`, `targetId` names a
memory the caller can read, a `relation` link needs a `label`, and `weight`
from 0 to 1 is optional. Both are stored on the memory under `sources` and
`links`, the keys extraction writes.

```bash
curl -fsS localhost:8787/v1/memories -H 'Content-Type: application/json' \
  -d '{"content":"Orbit moves off Redis in Q3.","category":"decision","idempotencyKey":"orbit-redis-1",
       "sources":[{"kind":"slack","url":"https://example.test/archives/C1/p17","author":"ada",
                   "quote":"we are moving Orbit off Redis next quarter"}],
       "links":[{"kind":"contradicts","targetId":"mem-c54d686ee84cb4196aa70fc8"},
                {"kind":"relation","label":"rests_on","targetId":"mem-0b1f2a3c4d5e6f708192a3b4","weight":0.4}]}'
```

An unknown link kind, a target that is not stored, a missing label or an
overlong quote refuses the whole write with `400`. A write that repeats a stored
memory or an `idempotencyKey` answers `duplicate: true` and stores nothing, so
its sources and links are not added to the memory already held.

## Add links to a stored memory

`POST /v1/memories/{id}/links` adds links from a memory that is already stored.
`links` takes the entries a write takes, so a link back to a memory written
later can close a cycle. The memory is changed in place and the reply is the
updated memory.

```bash
curl -fsS localhost:8787/v1/memories/mem-c54d686ee84cb4196aa70fc8/links \
  -H 'Content-Type: application/json' \
  -d '{"links":[{"kind":"supports","targetId":"mem-0b1f2a3c4d5e6f708192a3b4"}]}'
```

A link the memory already holds, by `kind` and `targetId`, is kept as stored,
so sending it again changes nothing. An invalid link, a link to the memory
itself or a target that is not stored refuses the whole request with `400`, and
an unknown `{id}` answers `404`. A memory holds at most 50 links.

## Change a memory's attributes

`PATCH /v1/memories/{id}` merges keys into `structuredAttributes`. A string
sets a key, `null` removes it and keys left out are kept. The memory is changed
in place: same id, same content, no new memory. Each change is appended to the
memory's `attributeEdits` with the instant, the keys set and removed, and the
values they replaced; the newest 50 are kept.

```bash
curl -fsS -X PATCH localhost:8787/v1/memories/mem-c54d686ee84cb4196aa70fc8 \
  -H 'Content-Type: application/json' \
  -d '{"structuredAttributes":{"owner":"platform","draft":null}}'
```

A patch does not supersede anything by itself. Supersession compares a new
write's `entityRef` and attributes with the stored ones, so a patched memory is
matched on its new attributes by later writes.

## Read a replaced memory

`GET /v1/memories/{id}` returns a replaced memory with `status: "superseded"`
and `supersededBy` naming its successor, so a trail can show what was replaced.
A forgotten memory answers `404`. Lists, search and recall return current
memories only.

## See what was contradicted

`GET /v1/memories/changes` lists what changed over a window. A `contradicted`
change names both sides and the edge between them:

```json
{
  "kind": "contradicted",
  "id": "mem-c54d686ee84cb4196aa70fc8",
  "at": "2026-03-01T10:00:00.000Z",
  "contradictedBy": ["mem-9e8d7c6b5a4f3e2d1c0b9a88"],
  "edge": {
    "from": "mem-9e8d7c6b5a4f3e2d1c0b9a88",
    "to": "mem-c54d686ee84cb4196aa70fc8",
    "kind": "contradicts",
    "weight": 0.85
  }
}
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
as it was believed at that instant. Each edge carries `kind`, `weight` and
`confidence`; a `relation` edge also carries its `label`, and an edge built
from a written link carries the weight its writer gave it. Recall still walks
an edge at the weight of its kind. `attributes=true` adds
`structuredAttributes` to each memory node that has any.

```bash
curl -fsS localhost:8787/v1/graph | jq '.edges[] | select(.to == "entity:project:orbit")'
curl -fsS 'localhost:8787/v1/graph?asOf=2026-01-01T00:00:00Z' | jq '.nodes | length'
curl -fsS 'localhost:8787/v1/graph?attributes=true' | jq '.nodes[] | select(.structuredAttributes)'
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

## Erase, purge, and backups

`POST /v1/memories/erase` and `POST /v1/purge` remove the target memory, its
node and source-turn vectors across configured and legacy embedding spaces, and
scrub matching records in derived ledgers and logs (`corrections.jsonl`,
`recall-feedback.jsonl`, `recall-log.jsonl`, `ingest-log.jsonl`, `audit.jsonl`).
Point-in-time backups taken before an erase or purge are immutable snapshots
and continue to retain the prior content until those backup snapshots expire or
are deleted.
