# superaligned

Python client for [Superaligned](https://github.com/superaligned-to/superaligned). It stores what your agents learn and recalls it for a prompt. Use it from a service, a script or an agent that calls a Superaligned server over HTTP.

The client has a synchronous `Client` and an asynchronous `AsyncClient` with the same methods. It depends on `httpx` and `pydantic` and nothing else.

## Install

The package is not published yet. Install it from a checkout of the repository:

```sh
pip install ./sdks/python
```

You need a running Superaligned server. Start a local one with `superaligned serve`; it listens on `http://127.0.0.1:8787`.

## Recall

Write a fact, then recall it with a prompt:

```python
from superaligned import Client

with Client("http://127.0.0.1:8787") as client:
    client.graphs.apply(
        "default",
        [
            {
                "op": "write",
                "content": "Use PostgreSQL for the project datastore.",
                "category": "decision",
            }
        ],
        idempotency_key="datastore-decision",
    )
    recall = client.recalls.run("Which datastore do we use?", with_memories=True)
    print(recall.context)
    for memory in recall.memories or []:
        print(memory.id, memory.content)
```

A `write` of content the graph already holds is not an error: its result names the memory it kept. The `idempotency_key` makes a retry of the same batch a replay, so this example can run more than once.

`recall.context` is Markdown that fits in a prompt as it is. `with_memories=True` also returns each packed memory's id and text. Set `trace=True` to see which candidates recall considered.

The same call in asyncio code:

```python
import asyncio

from superaligned import AsyncClient


async def main() -> None:
    async with AsyncClient("http://127.0.0.1:8787") as client:
        await client.graphs.apply(
            "default",
            [
                {
                    "op": "write",
                    "content": "Use PostgreSQL for the project datastore.",
                    "category": "decision",
                }
            ],
            idempotency_key="datastore-decision",
        )
        recall = await client.recalls.run("Which datastore do we use?", with_memories=True)
        print(recall.context)


asyncio.run(main())
```

## What you can call

| Group | Methods |
| --- | --- |
| `client` | `health()` |
| `client.recalls` | `run()` |
| `client.graphs` | Graph catalog CRUD, nodes, edges, `apply()`, lexical search, `query()`, ontology import/export, `traverse()`, `recall()` |

`graphs.apply()` applies one atomic batch. A `write` operation takes `sources`, where the claim came from, and `links`, edges to stored memories; `add_links` and `update_attributes` change a stored memory in the same batch.

## Errors

Every error is a `SuperalignedError` (with `BfmError` as a compatibility alias). The server's own text is on `error.message`; `str(error)` holds only the kind, the status and the route, so it is safe to log.

```python
from superaligned import Client, NotFoundError, RateLimitedError

with Client("http://127.0.0.1:8787") as client:
    try:
        client.graphs.get_node("default", "mem-000000000000000000000000")
    except NotFoundError:
        print("no such node")
    except RateLimitedError as err:
        print("retry in", err.retry_after)
```

| Class | When |
| --- | --- |
| `InvalidRequestError`, `CursorInvalidError` | The request or a cursor is invalid, on the client or the server |
| `UnauthenticatedError`, `ForbiddenError` | A bearer token is missing, refused or not allowed to do this |
| `NotFoundError`, `ConflictError` | The record does not exist, or the request conflicts with its state |
| `TooLargeError` | The request is over 1,000,000 bytes, or the server refused its size |
| `RateLimitedError` | The server asked you to slow down; read `retry_after` |
| `UnavailableError`, `InternalError` | The server cannot serve the call |
| `TransportError`, `SuperalignedTimeoutError` | No usable response; `request_sent` says whether the request left |
| `DecodeError` | The response did not match its model |
| `ConfigError` | The client was configured with an invalid value |

The client makes one request per call. It does not retry, follow redirects or log. Set `timeout=` on the client or on a call; the default is 30 seconds.

## ACLP

Use `superaligned.aclp` to turn ACLP `input.submitted` events into bounded context replies without adding a runtime dependency on `superaligned-aclp`:

```python
from superaligned import Client
from superaligned.aclp import AclpMemoryConfig, recall_for_input

with Client("http://127.0.0.1:8787") as client:
    reply = recall_for_input(
        client,
        {
            "sessionId": "session-1",
            "content": [{"type": "text", "text": "Which datastore do we use?"}],
        },
        AclpMemoryConfig(limit=5),
    )
    print(reply)
```

When `superaligned-aclp` is installed, pass `make_aclp_callbacks(async_client, config, on_capture=..., on_flush=...)` directly to `aclp.create_app(...)` to serve `input.submitted`, `tool.finished`, `model.finished`, `context.compaction.requested`, and `session.ended`. For Python agent frameworks:

- **Google ADK**: call `recall_for_input_async` in a `before_model_callback` to prepend retrieved context, and write durable facts with `client.graphs.apply` in `after_agent_callback`.
- **AutoGen**: back a custom `Memory` adapter's `query()` with `recall_for_input_async` and its `add()` with `client.graphs.apply`.
- **CrewAI**: call `recall_for_input` from a custom memory backend or task hook before execution, and persist task findings with `client.graphs.apply`.

## Versions

This release matches the HTTP API recorded in `contracts/bfm.json`. It covers the routes in the table above.

## License

MIT. See `LICENSE`.
