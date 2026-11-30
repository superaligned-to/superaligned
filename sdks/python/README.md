# bfm

Python client for [BFM](https://github.com/superaligned-to/bfm), the Blazingly Fast Memory server. It stores what your agents learn and recalls it for a prompt. Use it from a service, a script or an agent that calls a BFM server over HTTP.

The client has a synchronous `Client` and an asynchronous `AsyncClient` with the same methods. It depends on `httpx` and `pydantic` and nothing else.

## Install

The package is not published yet. Install it from a checkout of the BFM repository:

```sh
pip install ./sdks/python
```

You need a running BFM server. Start a local one with `bfm serve`; it listens on `http://127.0.0.1:8787`.

## Recall

Write a fact, then recall it with a prompt:

```python
from bfm import Client

with Client("http://127.0.0.1:8787") as client:
    client.graphs.mutate(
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

from bfm import AsyncClient


async def main() -> None:
    async with AsyncClient("http://127.0.0.1:8787") as client:
        await client.graphs.mutate(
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
| `client.recalls` | `run()`, `list()`, `iter()` |
| `client.graphs` | Graph catalog CRUD, nodes, edges, `mutate()`, vectors, search, `query()`, ontology import/export, projections, `traverse()`, `paths()`, `pagerank()`, community runs |

`graphs.mutate()` applies one atomic batch. A `write` operation takes `sources`, where the claim came from, and `links`, edges to stored memories; `add_links` and `update_attributes` change a stored memory in the same batch.

Community detection lives on `client.graphs`: `create_community_run()`, `list_community_runs()`, `get_community_run()`, `delete_community_run()`, `cancel_community_run()`, `community_run_levels()`, `community_run_members()`, and `community_evolution()` between two runs.

## Errors

Every error is a `BfmError`. The server's own text is on `error.message`; `str(error)` holds only the kind, the status and the route, so it is safe to log.

```python
from bfm import Client, NotFoundError, RateLimitedError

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
| `TransportError`, `BfmTimeoutError` | No usable response; `request_sent` says whether the request left |
| `DecodeError` | The response did not match its model |
| `ConfigError` | The client was configured with an invalid value |

The client makes one request per call. It does not retry, follow redirects or log. Set `timeout=` on the client or on a call; the default is 30 seconds.

## Versions

This release matches the BFM HTTP API recorded in `contracts/bfm.json`. It covers the routes in the table above.

## License

MIT. See `LICENSE`.
