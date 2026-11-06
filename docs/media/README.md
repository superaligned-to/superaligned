# README media

Everything here is synthetic (a fake project, `notes-app-demo`) and was produced by a real run of the release `memory` binary against a temporary data dir on a loopback port. No LLM key and no embedding provider were configured (`embeddingDriver: none`, so recall is lexical).

Recreate all assets:

```bash
export CARGO_TARGET_DIR=$HOME/.cache/memory-target CARGO_INCREMENTAL=0
scripts/record-demo.sh
```

Needs `asciinema`, `agg`, `ffmpeg`, `jq`, `node`, `pnpm` and Google Chrome. `SHOTS=0` skips the screenshots, `MEMORY_BIN` points at a prebuilt binary, `MEMORY_PORT` changes the port. The scene script is `scripts/demo-steps.sh`.

| File | What it is |
|---|---|
| `handoff.cast` | asciinema recording, about 65 s |
| `handoff.gif` | the cast rendered with `agg --theme dracula --font-size 22 --fps-cap 15` |
| `handoff.mp4` | the GIF re-encoded with `ffmpeg` (H.264, yuv420p) |
| `ui-graph.png` | graph viewer (`memory serve` hosts it at `/graph`) with the synthetic memories, entities and edges |
| `ui-memories.png` | memory tiers page listing the synthetic memories |
| `ui-overview.png` | overview page for the same data |

## Caption for the handoff recording

Session A writes three facts about a fake project through the HTTP write path (`POST /v1/write`). A fourth write about the same entity and setting closes the old port fact (`status: superseded`, `supersededBy`, `supersededAt`); both stay on disk as markdown. Session B is a fresh process: the ACLP hook adapter that `memory install claude-code` installed is fed a Claude Code `UserPromptSubmit` payload on stdin, starts `memory aclp serve` from the registry, and prints the `<aclp-context>` block it would inject. An `asOf` recall returns the old port; a current recall returns 4100 with the reason.

Limits, stated plainly:

- The hook payload is typed by hand. No live agent (Claude Code or other) ran, and no model wrote or read these memories.
- Memories were written directly with `/v1/write`, which bypasses extraction. The correction works because both writes share an entity (`entityRef`) and one structured attribute (`setting: service-port`); a write without both supersedes nothing.
- The hook shown is the vendored ACLP adapter (`~/.config/aclp/bin/aclp-hook.mjs`, from `crates/memory-cli/assets/aclp/`). It reaches memory through `memory aclp serve`, not over HTTP.
- The media files in this directory were recorded before the ACLP adapter replaced the HTTP hook runner; rerun `scripts/record-demo.sh` to refresh them.
- Recall is lexical (no embeddings), so ranking here says nothing about embedding-backed quality.
