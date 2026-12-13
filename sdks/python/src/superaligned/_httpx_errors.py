from __future__ import annotations

import httpx

from ._core import Request
from ._errors import SuperalignedError, SuperalignedTimeoutError, TransportError

MAX_RESPONSE_BYTES = 64 * 1024 * 1024

_NOT_SENT = (httpx.ConnectTimeout, httpx.ConnectError, httpx.PoolTimeout)


def failure_of(
    err: httpx.HTTPError | TimeoutError, request: Request, started: bool = False
) -> SuperalignedError:
    if started:
        sent: bool | None = True
    else:
        sent = None if isinstance(err, TimeoutError) else not isinstance(err, _NOT_SENT)
    timed_out = isinstance(err, (TimeoutError, httpx.TimeoutException))
    cls = SuperalignedTimeoutError if timed_out else TransportError
    text = "the call timed out" if timed_out else "no response arrived"
    return cls(text, request_sent=sent, method=request.method, path=request.path)


def too_large(request: Request) -> SuperalignedError:
    return TransportError(
        f"the response is over {MAX_RESPONSE_BYTES} bytes",
        request_sent=True,
        method=request.method,
        path=request.path,
    )
