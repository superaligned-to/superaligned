# memory by superaligned

The OSS app is a local 3D memory-graph viewer, not a dashboard or control plane. The graph canvas owns the screen; compact controls and a basic read-only inspector stay out of its way.

## Interaction

The graph is always three-dimensional. Drag to orbit, scroll to zoom, select a node to inspect its text and basic metadata, reset the camera, or toggle automatic rotation. The app reads the server's actual `GET /v1/graph` payload and does not invent fallback data. Inspector text is untrusted and remains plain text.

## Palette and type

Tokens in `src/index.css` own surfaces, borders, text, and accents. Geist is used for interface text. Preserve visible keyboard focus and contrast across the dark palette.

## Local operation

Vite serves the app at port 5273 and forwards `/v1` to the local Rust server at `http://127.0.0.1:8787` by default. `MEMORY_URL` changes that upstream. The UI sends no credentials or query parameters.
