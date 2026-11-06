# List and search pagination

GET `/v1/tokens`, `/v1/namespaces`, `/v1/documents` and `/v1/janitor/runs` accept `limit` (1–100, default 50) and `cursor`. Keep all original filters when following a cursor. Read the next cursor from `X-Next-Cursor`; an empty header ends the list. `X-Total-Count` counts matching records before pagination. Existing JSON array bodies remain arrays. Tokens and documents additionally return `nextCursor`, `total`, and `limit` beside their existing list property.

GET `/v1/memories` accepts `search`, `tier`, `limit` and `cursor` alongside namespace/scope/forceOwner. It returns `items`, `nextCursor`, matching `total`, and full-scope `summary`. CLI: `nevermem memories --limit 50 --search phrase --cursor CURSOR`.

GET `/v1/costs/calls` takes the exact `since` and `until` from `/v1/costs`, plus `limit` and `cursor`. Cost summaries cover the full window even when only the first calls page is loaded.

GET `/v1/ingest-journal` adds `cursor` and returns `nextCursor` and `total`. Existing journal limit bounds are unchanged. Refused persist entries carry stable `factIndex` values for Keep.

POST `/v1/search` accepts a page `limit` and `cursor` with the same text/namespace/scope. The response keeps its array body and uses the continuation headers above. MCP `nevermem.search` returns `{ items, nextCursor, total, limit }`. It pages a ranked search snapshot, not the entire corpus. Cursors last ten minutes on the process that created them. Repeat the initial query if a cursor expires. Continuing a search does not invoke the model again. Access is checked again for every returned memory; removed/revoked results can shorten later pages.

MCP `nevermem.list_namespaces` likewise returns a page object; `nevermem.ingest_journal` accepts its returned `nextCursor`.

Cursors are opaque continuation positions, not credentials. Normal authorization applies to every request.
