# `superaligned-hermes`

Native Hermes Agent `MemoryProvider` plugin backed by the Python `superaligned` SDK and `superaligned-aclp` in-process with zero Node.js subprocesses.

## Overview

`SuperalignedMemoryProvider` subclasses `agent.memory_provider.MemoryProvider` when running inside Hermes Agent (with a standalone ABC fallback for isolated tests) and layers alongside Hermes's built-in `MEMORY.md` and `USER.md`:

- `is_available()`: fast local environment and config-file check with zero network calls.
- `initialize(session_id, **kwargs)`: initializes in-process `superaligned.Client` and `aclp.Client` and emits `session.started`.
- `system_prompt_block()`: provides concise guidance for the Superaligned graph tools.
- `prefetch(query, session_id)` and `queue_prefetch(query, session_id)`: runs token-budgeted recall via `superaligned.aclp.recall_for_input` synchronously or asynchronously on an in-process worker thread.
- `sync_turn(user, assistant, session_id, messages)`: emits `input.submitted` and `model.finished` to ACLP in-process.
- `on_pre_compress(messages)`: emits `context.compaction.requested` to flush spooled turns before context compression.
- `on_session_end(messages)`: emits `session.ended`.
- `on_memory_write(action, target, content, metadata)`: mirrors built-in `MEMORY.md` and `USER.md` updates into Superaligned via `/v1/graphs/{graph}/apply`.
- `get_tool_schemas()` and `handle_tool_call(name, arguments)`: exposes `superaligned_recall`, `superaligned_search`, `superaligned_traverse`, and `superaligned_apply`.
- `get_config_schema()`: returns field definitions for `hermes memory setup`.
- `shutdown()`: cancels pending prefetches and closes HTTP and ACLP clients cleanly.

## Install

Install into Hermes Agent or copy into `plugins/memory/superaligned/`:

```bash
hermes plugins install ./plugins/hermes
```

Enable the provider in `~/.hermes/config.yaml`:

```yaml
memory:
  provider: superaligned
```

## Configuration

| Key            | Environment variable                                        | Default                      | Description                                                                |
| -------------- | ----------------------------------------------------------- | ---------------------------- | -------------------------------------------------------------------------- |
| `url`          | `SUPERALIGNED_URL`                                          | `http://127.0.0.1:8787`      | Superaligned HTTP API base URL                                             |
| `aclp_url`     | `SUPERALIGNED_ACLP_URL`                                     | `http://127.0.0.1:8788/aclp` | ACLP endpoint URL                                                          |
| `graph`        | `SUPERALIGNED_GRAPH`                                        | `default`                    | Target Superaligned named graph                                            |
| `token`        | `SUPERALIGNED_TOKEN`                                        | none                         | Optional bearer token for Superaligned API (and ACLP fallback)             |
| `aclp_token`   | `SUPERALIGNED_ACLP_TOKEN`, `SUPERALIGNED_WORKER_TOKEN`      | none                         | Optional bearer token for ACLP worker endpoints (falls back to `token`)    |
| `recall_limit` | `SUPERALIGNED_RECALL_LIMIT`                                 | `8`                          | Max memories injected per turn (1 to 50)                                   |
| `timeout_s`    | `SUPERALIGNED_TIMEOUT_S`                                    | `5.0`                        | Request timeout in seconds                                                 |

## Development

```bash
cd plugins/hermes
uv run pytest
uv run ruff check .
uv run mypy
```
