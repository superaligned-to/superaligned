# memory by superaligned

A small local browser UI for viewing the Rust server's memory graph. The 3D canvas supports orbiting by dragging, zooming with the scroll wheel, selecting a node, and reading its text and basic metadata in the inspector. It requests the server's actual `GET /v1/graph` payload without credentials or fallback graph data.

## Run locally

Start the Memory Rust server on `http://127.0.0.1:8787`, then from this directory run:

```sh
pnpm install
pnpm dev
```

Vite serves the UI at `http://127.0.0.1:5273` and proxies `/v1` to the local server. Set `MEMORY_URL` to change the proxy target. A production build is created with `pnpm build` and can be served by the Rust server or previewed with `pnpm preview`.

The server's graph endpoint determines which local graph is returned. The UI does not attach credentials or send scope, owner, or force-owner parameters.

## Tests

`pnpm test` runs the retained 3D camera orbit and zoom regression tests.
