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
    "NotFoundError",
    "RateLimitedError",
    "SuperalignedError",
    "SuperalignedTimeoutError",
    "TooLargeError",
    "TransportError",
    "UnauthenticatedError",
    "UnavailableError",
]


class SuperalignedError(Exception):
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


class InvalidRequestError(SuperalignedError):
    kind = "invalid_request"


class UnauthenticatedError(SuperalignedError):
    kind = "unauthenticated"


class ForbiddenError(SuperalignedError):
    kind = "forbidden"


class NotFoundError(SuperalignedError):
    kind = "not_found"


class ConflictError(SuperalignedError):
    kind = "conflict"


class TooLargeError(SuperalignedError):
    kind = "too_large"


class RateLimitedError(SuperalignedError):
    kind = "rate_limited"


class CursorInvalidError(SuperalignedError):
    kind = "cursor_invalid"


class UnavailableError(SuperalignedError):
    kind = "unavailable"


class InternalError(SuperalignedError):
    kind = "internal"


class ConfigError(SuperalignedError):
    kind = "config"


class TransportError(SuperalignedError):
    kind = "transport"


class SuperalignedTimeoutError(SuperalignedError):
    kind = "timeout"


class DecodeError(SuperalignedError):
    kind = "decode"


BfmError = SuperalignedError
BfmTimeoutError = SuperalignedTimeoutError
