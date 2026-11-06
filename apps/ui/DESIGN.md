# memory by superaligned

The OSS app is a local 3D memory-graph viewer. The canvas owns the screen; the brand, search and graph controls occupy separate floating islands. A read-only inspector opens for a selected memory or recall.

## Interaction

The graph is always three-dimensional. Drag to orbit; wheel zoom keeps the memory node or entity cluster under the cursor anchored. Empty-space zoom uses the camera-facing target plane. Fit / reset restores the overview, and automatic rotation is optional.

Selecting a memory on the canvas or in search focuses its position and stops automatic rotation. Labels are enabled by default. The Labels switch bypasses text preparation, measurement and painting while leaving graph geometry, focus rings and recall paths visible. Label placement rejects offscreen anchors, avoids collisions and favors the largest entity clusters at a distance; closer views progressively reveal memory labels.

The search box filters and highlights local graph nodes while typing. Selecting a result focuses that node. Submitting the box calls `POST /v1/recall` with tracing enabled, draws the returned traversal paths and highlights the memories actually packed into the returned context.

Live recalls are enabled by default. New agent recalls from `GET /v1/recall-journal` animate their recorded parent-to-child traversal edges in green. Arrivals and recent-recall replay preserve the camera. The viewer excludes its own submitted recalls by session key. The Live control opens status, recorded token/session attribution and recent replay on demand.

Idle polling reads only the newest journal entry. A changed head starts bounded older-cursor catch-up, stopping at the previous head; do not replace this with sparse `since` polling, which makes the current server expand through journal history. Playback buffers at most 20 events and keeps eight recent recalls.

The app reads the server's actual `GET /v1/graph` payload and does not invent fallback graph data or recall edges. Inspector and recalled context text are untrusted and remain plain text.

## Palette and type

Use the controls in `src/controls/` and their stylesheet. Its dark `--ui-*` tokens own interface surfaces, borders, text and accents, and Geist is the interface face; `src/index.css` only arranges the graph controls and panels. Add a control there only when a screen needs it. Preserve keyboard focus, contrast and reduced-motion behavior.

## State and network ownership

TanStack Query owns graph and journal requests and their shared cache. Effect Schema validates responses at the API boundary; expected request and decode failures are tagged errors. Manual and live XState machines own selection, cancellation, catch-up and playback. TanStack Form owns the search/recall input, and the `/` and `/graph` file routes remain thin.

A selected memory supersedes an older submitted recall, including one whose successful response arrives later. Cancelling one consumer of a shared graph refresh does not cancel the refresh for Live. Live request cancellation follows namespace, visibility and component lifecycle changes. The renderer retains selection, matches and trails when the graph payload refreshes.

## Local operation

Vite serves the app at port 5273 and forwards `/v1` to the local Rust server at `http://127.0.0.1:8787` by default. `MEMORY_URL` changes that upstream. The local UI sends no login credentials. Graph refreshes, submitted recalls and live journal reads use the namespace returned by the graph API.
