# superaligned

Python client for [Superaligned](https://github.com/superaligned-to/superaligned). Store durable memories and retrieve token-budgeted context from any script, service, or custom agent over HTTP.

Exposes a synchronous `Client` and an asynchronous `AsyncClient` with identical methods. Depends only on `httpx` and `pydantic`.

## Install

```sh
pip install superaligned
```

Start a local server with `superaligned serve` (listens on `http://127.0.0.1:8787`), or pass your Personal Cloud URL (`https://app.superaligned.to`) and `bearer` API key.

## Quickstart

Store a memory with `remember`, then retrieve context with `recall`:

```python
from superaligned import Client

with Client("http://127.0.0.1:8787") as client:
    client.remember(
        "Use PostgreSQL for primary application storage.",
        type="decision",
        idempotency_key="datastore-decision",
    )
    recall = client.recall("Which database do we use?", with_memories=True)
    print(recall.context)
    for memory in recall.memories or []:
        print(memory.id, memory.content)
```

`remember` deduplicates identical content cleanly, and `idempotency_key` makes retries safe replays. `recall.context` is Markdown ready for a prompt; `with_memories=True` also returns each memory's id and text, and `trace=True` exposes ranking telemetry.

The same flow in `asyncio`:

```python
import asyncio

from superaligned import AsyncClient


async def main() -> None:
    async with AsyncClient("http://127.0.0.1:8787") as client:
        await client.remember(
            "Use PostgreSQL for primary application storage.",
            type="decision",
            idempotency_key="datastore-decision",
        )
        recall = await client.recall("Which database do we use?", with_memories=True)
        print(recall.context)


asyncio.run(main())
```

## Elemental API

All core verbs live directly on `Client` and `AsyncClient` (matching Superaligned's CLI and MCP tools) and target the client's default graph (`"default"`, configurable via `Client(url, graph="work")` or `client.with_graph("work")`):

| Surface | Methods |
| --- | --- |
| Memories & retrieval | `remember()`, `recall()`, `search()`, `get()`, `get_edge()`, `list()`, `list_edges()`, `update()`, `correct()`, `retract()`, `forget()` |
| Graph & entities | `link()`, `neighbors()`, `create_entity()`, `close_entity()`, `batch()`, `with_graph()` |
| Graph admin & ontologies | `client.graphs`: `list()`, `create()`, `get()`, `delete()`, `stats()`, `gc()`, `export_ontology()`, `bind_ontology()`, `import_ontology()`, plus low-level node/edge/query/apply/traverse/recall methods |
| Health | `health()` |

## Errors

Every error is a `SuperalignedError` (`BfmError` alias). The server's message is on `error.message`; `str(error)` contains only the kind, status, and route so it is safe to log.

```python
from superaligned import Client, NotFoundError, RateLimitedError

with Client("http://127.0.0.1:8787") as client:
    try:
        client.get("mem-000000000000000000000000")
    except NotFoundError:
        print("no such node")
    except RateLimitedError as err:
        print("retry in", err.retry_after)
```

| Class | When |
| --- | --- |
| `InvalidRequestError`, `CursorInvalidError` | The request or a cursor is invalid, on the client or the server |
| `UnauthenticatedError`, `ForbiddenError` | A bearer token is missing, refused, or not allowed to do this |
| `NotFoundError`, `ConflictError` | The record does not exist, or the request conflicts with its state |
| `TooLargeError` | The request is over 1,000,000 bytes, or the server refused its size |
| `RateLimitedError` | The server asked you to slow down; read `retry_after` |
| `UnavailableError`, `InternalError` | The server cannot serve the call |
| `TransportError`, `SuperalignedTimeoutError` | No usable response; `request_sent` says whether the request left |
| `DecodeError` | The response did not match its model |
| `ConfigError` | The client was configured with an invalid value |

The client makes one request per call. It does not retry, follow redirects, or log. Set `timeout=` on the client or on a call; the default is 30 seconds.

## ACLP

Use `superaligned.aclp` with [ACLP](https://github.com/superaligned-to/aclp) ([`superaligned-aclp`](https://github.com/superaligned-to/aclp-sdk)) to turn `input.submitted` events into bounded context replies without requiring a runtime dependency on `superaligned-aclp`:

```python
from superaligned import Client
from superaligned.aclp import AclpMemoryConfig, recall_for_input

with Client("http://127.0.0.1:8787") as client:
    reply = recall_for_input(
        client,
        {
            "sessionId": "session-1",
            "content": [{"type": "text", "text": "Which database do we use?"}],
        },
        AclpMemoryConfig(limit=5),
    )
    print(reply)
```

When `superaligned-aclp` is installed, pass `make_aclp_callbacks(async_client, config, on_capture=..., on_flush=...)` directly to `aclp.create_app(...)` to serve `input.submitted`, `tool.finished`, `model.finished`, `context.compaction.requested`, and `session.ended`. For Python agent frameworks:

- **Google ADK**: call `recall_for_input_async` in a `before_model_callback` to prepend retrieved context, and persist facts with `await client.remember(...)` in `after_agent_callback`.
- **AutoGen**: back a custom `Memory` adapter's `query()` with `recall_for_input_async` and its `add()` with `await client.remember(...)`.
- **CrewAI**: call `recall_for_input` from a custom memory backend or task hook before execution, and persist task findings with `client.remember(...)`.

## Versions

This release matches the HTTP API recorded in `contracts/bfm.json`.

## License

MIT. See `LICENSE`.
