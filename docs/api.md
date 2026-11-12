# HTTP API

```bash
curl -fsS http://127.0.0.1:8787/v1/memories -H 'Content-Type: application/json' \
  -d '{"content":"Use PostgreSQL for the project datastore.","category":"decision"}'

curl -fsS http://127.0.0.1:8787/v1/recalls -H 'Content-Type: application/json' \
  -d '{"prompt":"Which datastore should this project use?","trace":true}'
```

Ask what was believed at a point in time:

```bash
curl -fsS http://127.0.0.1:8787/v1/recalls -H 'Content-Type: application/json' \
  -d '{"prompt":"Which datastore did we use in March?","asOf":"2026-03-31T00:00:00Z"}'
```

Anything else can feed BFM through `POST /v1/ingest` (a batch) and `POST /v1/ingest/stream` (NDJSON); see [ingest.md](ingest.md). `GET /v1/ingest-log` shows what became of each observation, and [openapi.json](openapi.json) describes every route. Errors answer `{error: {code, message}}` with a stable `code`.
