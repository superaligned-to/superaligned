# bfm-worker

Turns agent activity into graph writes. It is an ordinary client of the BFM HTTP API: the engine knows nothing about it, and nothing in `bfm` starts, configures or checks it.

- **ACLP server.** Agent harnesses send their lifecycle events to the worker on `127.0.0.1:8788/aclp`. A submitted prompt is answered with recalled context (`POST /v1/recalls` with `abstain`); prompts, model replies, mutating tool summaries and workspace changes go into the session buffer.
- **Session buffer.** Each session's turns are held in memory and appended to `~/.bfm/worker/spool.jsonl`, so a crash or restart loses nothing. A session is extracted when it ends or after `idle_flush_ms` of quiet, then removed from the spool.
- **Extraction.** Reads the graph's ontology and up to 20 related nodes from lexical search, runs the configured provider (passthrough, an OpenAI-compatible endpoint, or a harness CLI: `claude-code`, `codex`, `opencode`, `agy`, `pi`), and writes one `POST /v1/graphs/{graph}/mutate` batch: the `turn` node, the memories linked to it by `source` edges, graph nodes and edges, and `alias` nodes. Turns and aliases are written only when the graph's ontology declares those types.
- **Documents.** `bfm-worker import` chunks files and writes them the same way.

## Use

```sh
bfm-worker                                # run: serves ACLP, flushes sessions
bfm-worker install claude-code            # install the ACLP hook and register the worker with aclp
bfm-worker --check                        # one synthetic extraction through the provider
bfm-worker import --graph ops notes.md    # import documents, or - for stdin
```

Configuration lives in `~/.bfm/worker.toml` (override with `--config` or `BFM_WORKER_CONFIG`); see [docs/worker.md](../../docs/worker.md).

## In-process

```rust
bfm_worker::run(cfg, shutdown).await?;            // cfg: bfm_worker::config::WorkerConfig
bfm_worker::serve(cfg, listener, shutdown).await?; // with a listener you bound
```

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

The tests need no database: the engine is a local mock HTTP server.
