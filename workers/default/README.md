# superaligned-worker

Turns agent activity into graph writes. It is an ordinary client of the Superaligned HTTP API: the engine knows nothing about it, while `superaligned start`, `superaligned stop`, `superaligned status`, and `superaligned config` run it, show its state, and change its settings.

- **ACLP server & smart injection.** Agent harnesses send their lifecycle events to the worker on `127.0.0.1:8788/aclp` and `/aclp/hooks/*`. A submitted prompt is answered with recalled context (`POST /v1/graphs/{graph}/recalls`) scoped strictly to the active workspace (`strict_workspace = true`) and filtered by the minimum relevance threshold (`min_relevance`, engine default `0.42`). Per-session deduplication (`session_dedup = true`) suppresses repeat injections of memories already delivered in the same session, unless a later prompt scores at least `1.25` times the score stored when the memory was last shown. Prompts, model replies, and mutating tool summaries go into the session buffer.
- **Async context curator & mid-turn injection.** An optional out-of-band curator (`[curator]` in `worker.toml`) runs on session start, prompts, and tool signals, synthesizes grounded guidance citing candidate memory IDs into a bounded per-session outbox, and drains queued items on the next hook boundary, including mid-turn on `tool.requested` (`PreToolUse`) and `tool.finished` hooks when `mid_turn_injection = true`.
- **Session buffer.** Each session's turns are held in memory and appended to `~/.superaligned/worker/spool.jsonl`, so a crash or restart loses nothing. A session is extracted when it ends, when `context.compaction.requested` arrives, or after `idle_flush_ms` of quiet, then removed from the spool.
- **Extraction.** An agent reads the session transcript and works the graph through the engine's MCP tools (`<server_url>/mcp`, limited to `schema_get`, `search`, `list`, `get`, `neighbors`, and `batch`). The agent is an OpenAI-compatible model driven by the worker's own tool loop, or a harness CLI (`claude-code`, `codex`, `opencode`, `antigravity`, `pi`, `plasma`, `cursor`, `amp`, `goose`, `copilot`) given the Superaligned MCP server. `cloud` sends the session text to Superaligned Cloud, which learns with the AI provider connected in the account. Secrets that Superaligned recognizes are removed on this computer first. `passthrough` uses no model and writes each turn as a memory.
- **Documents.** `superaligned-worker import` chunks files and gives each chunk to the agent.

## Use

```sh
superaligned-worker
superaligned-worker install claude-code
superaligned-worker --check
superaligned-worker import --graph ops notes.md
```

- `superaligned-worker`: serve ACLP and flush sessions.
- `superaligned-worker install claude-code`: install the ACLP hook and register the worker with `aclp`.
- `superaligned-worker --check`: verify the extraction agent can call read-only `schema_get`.
- `superaligned-worker import --graph ops notes.md`: chunk and import documents (pass `-` for stdin).

Configuration lives in `~/.superaligned/worker.toml` (override with `--config` or `SUPERALIGNED_WORKER_CONFIG`) and can be inspected or toggled with `superaligned config show|enable|disable|set|reset`; see [docs/worker.md](../../docs/worker.md).

## In-process

Pass a `superaligned_worker::config::WorkerConfig` as `cfg`:

```rust
superaligned_worker::run(cfg, shutdown).await?;
superaligned_worker::serve(cfg, listener, shutdown).await?;
superaligned_worker::import(&cfg, "ops", &paths).await?;
```

`serve` accepts a listener you bound, and `import` chunks and imports files into the named graph.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

The tests need no database: the engine is a local mock HTTP server.
