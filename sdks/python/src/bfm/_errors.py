"""Exceptions raised by the BFM client."""

from __future__ import annotations

from pydantic import JsonValue

__all__ = [
    "BfmError",
    "BfmTimeoutError",
    "ConfigError",
    "ConflictError",
    "CursorInvalidError",
    "DecodeError",
    "ForbiddenError",
    "InternalError",
    "InvalidRequestError",
    "NotAvailableOnEditionError",
    "NotFoundError",
    "RateLimitedError",
    "TooLargeError",
    "TransportError",
    "UnauthenticatedError",
    "UnavailableError",
]


class BfmError(Exception):
    """Base class of every error the client raises.

    ``str(error)`` names the kind, the HTTP status and the route only. It never
    holds a request body, a token or a prompt. The server's own text is on
    ``message`` and its structured detail on ``details``.

    >>> error = NotFoundError("no such memory", status=404, method="GET", path="/v1/memories/m")
    >>> str(error)
    'not_found: HTTP 404 on GET /v1/memories/m'
    >>> error.message
    'no such memory'
    """

    kind = "error"

    def __init__(
        self,
        message: str,
        *,
        status: int | None = None,
        code: str | None = None,
        details: JsonValue = None,
        retry_after: float | None = None,
        request_sent: bool | None = None,
        method: str | None = None,
        path: str | None = None,
    ) -> None:
        super().__init__(message)
        self.message = message
        self.status = status
        self.code = code
        self.details = details
        self.retry_after = retry_after
        self.request_sent = request_sent
        self.method = method
        self.path = path

    def __str__(self) -> str:
        parts = [self.kind]
        if self.status is not None:
            parts[0] = f"{self.kind}: HTTP {self.status}"
        if self.method and self.path:
            parts.append(f"on {self.method} {self.path}")
        return " ".join(parts)


class InvalidRequestError(BfmError):
    """The request is malformed or a value is out of range."""

    kind = "invalid_request"


class UnauthenticatedError(BfmError):
    """The server needs a bearer token or refused the one sent."""

    kind = "unauthenticated"


class ForbiddenError(BfmError):
    """The caller may not do this."""

    kind = "forbidden"


class NotFoundError(BfmError):
    """No such record."""

    kind = "not_found"


class ConflictError(BfmError):
    """The request conflicts with the current state."""

    kind = "conflict"


class TooLargeError(BfmError):
    """The request is over a size limit, on the client or on the server."""

    kind = "too_large"


class RateLimitedError(BfmError):
    """The server asked the caller to slow down; see ``retry_after``."""

    kind = "rate_limited"


class CursorInvalidError(BfmError):
    """A paging cursor expired or does not belong to this query."""

    kind = "cursor_invalid"


class UnavailableError(BfmError):
    """The server cannot serve the request now."""

    kind = "unavailable"


class InternalError(BfmError):
    """The server failed."""

    kind = "internal"


class NotAvailableOnEditionError(BfmError):
    """The route exists only in the hosted edition."""

    kind = "not_available_on_edition"


class ConfigError(BfmError):
    """The client was configured with an invalid value; raised before any request."""

    kind = "config"


class TransportError(BfmError):
    """No usable response arrived; ``request_sent`` says whether the request left."""

    kind = "transport"


class BfmTimeoutError(BfmError):
    """The call did not finish within its timeout; ``request_sent`` says whether it left."""

    kind = "timeout"


class DecodeError(BfmError):
    """A response did not match the expected shape."""

    kind = "decode"
