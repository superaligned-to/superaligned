from __future__ import annotations

import math
from collections.abc import Callable
from dataclasses import dataclass
from functools import cache
from typing import Generic, TypeGuard, TypeVar
from urllib.parse import urlparse

from pydantic import BaseModel, JsonValue, TypeAdapter, ValidationError

from ._errors import (
    ConfigError,
    ConflictError,
    CursorInvalidError,
    DecodeError,
    ForbiddenError,
    InternalError,
    InvalidRequestError,
    NotFoundError,
    RateLimitedError,
    SuperalignedError,
    TooLargeError,
    UnauthenticatedError,
    UnavailableError,
)

T = TypeVar("T")

MAX_BODY_BYTES = 1_000_000
DEFAULT_TIMEOUT = 30.0
USER_AGENT = "superaligned-py/0.4.0"

QueryValue = str | int | float | bool | None
_OK = frozenset({200})

_BY_CODE: dict[str, type[SuperalignedError]] = {
    "invalid_request": InvalidRequestError,
    "unauthenticated": UnauthenticatedError,
    "forbidden": ForbiddenError,
    "not_found": NotFoundError,
    "conflict": ConflictError,
    "too_large": TooLargeError,
    "rate_limited": RateLimitedError,
    "cursor_invalid": CursorInvalidError,
    "unavailable": UnavailableError,
    "internal": InternalError,
}

_BY_STATUS: dict[int, type[SuperalignedError]] = {
    400: InvalidRequestError,
    401: UnauthenticatedError,
    403: ForbiddenError,
    404: NotFoundError,
    409: ConflictError,
    413: TooLargeError,
    429: RateLimitedError,
    503: UnavailableError,
}


@dataclass(frozen=True, slots=True)
class Request:
    method: str
    url: str
    path: str
    query: tuple[tuple[str, str], ...]
    headers: tuple[tuple[str, str], ...]
    body: bytes | None


@dataclass(frozen=True, slots=True)
class Response:
    status: int
    headers: tuple[tuple[str, str], ...]
    body: bytes


@dataclass(frozen=True, slots=True)
class Call(Generic[T]):
    method: str
    path: str
    query: tuple[tuple[str, str], ...]
    body: bytes | None
    parse: Callable[[bytes], T]
    ok: frozenset[int]
    on_behalf_of: str | None = None


@dataclass(frozen=True, slots=True, repr=False)
class Settings:
    base_url: str
    bearer: str | None
    on_behalf_of: str | None
    timeout: float
    graph: str | None = None

    def __repr__(self) -> str:
        token = "'***'" if self.bearer else "None"
        return (
            f"Settings(base_url={self.base_url!r}, bearer={token},"
            f" on_behalf_of={self.on_behalf_of!r}, graph={self.graph!r}, timeout={self.timeout})"
        )


def valid_timeout(value: object) -> TypeGuard[float]:
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(value)
        and value > 0
    )


def _valid_token_id(value: str) -> bool:
    return bool(value) and all(33 <= ord(ch) <= 126 for ch in value)


def settings(
    base_url: str,
    bearer: str | None,
    timeout: object,
    *,
    on_behalf_of: str | None = None,
    graph: object = None,
) -> Settings:
    parsed = urlparse(base_url)
    if parsed.scheme not in {"http", "https"} or not parsed.netloc:
        raise ConfigError("base_url must be an http or https URL")
    if bearer is not None and not bearer:
        raise ConfigError("bearer must not be empty")
    if on_behalf_of is not None and not _valid_token_id(on_behalf_of):
        raise ConfigError(
            "on_behalf_of must be a non-empty token id without spaces or control characters"
        )
    if graph is not None and not isinstance(graph, str):
        raise ConfigError("graph must be a string")
    if graph is not None and not graph.strip():
        raise ConfigError("graph must not be empty")
    if not valid_timeout(timeout):
        raise ConfigError("timeout must be a finite positive number")
    return Settings(base_url.rstrip("/"), bearer, on_behalf_of, timeout, graph)


@cache
def _json_adapter() -> TypeAdapter[JsonValue]:
    return TypeAdapter(JsonValue)


def query_of(**params: QueryValue) -> tuple[tuple[str, str], ...]:
    out: list[tuple[str, str]] = []
    for key, value in params.items():
        if value is None:
            continue
        out.append((key, str(value).lower() if isinstance(value, bool) else str(value)))
    return tuple(out)


def build_call(
    method: str,
    path: str,
    parse: Callable[[bytes], T],
    *,
    query: tuple[tuple[str, str], ...] = (),
    body: BaseModel | None = None,
    ok: frozenset[int] = _OK,
    on_behalf_of: str | None = None,
) -> Call[T]:
    if on_behalf_of is not None and not _valid_token_id(on_behalf_of):
        raise InvalidRequestError(
            "on_behalf_of must be a non-empty token id without spaces or control characters",
            request_sent=False,
            method=method,
            path=path,
        )
    payload = (
        None if body is None else body.model_dump_json(by_alias=True, exclude_none=True).encode()
    )
    if payload is not None and len(payload) > MAX_BODY_BYTES:
        raise TooLargeError(
            f"the request body is over {MAX_BODY_BYTES} bytes",
            request_sent=False,
            method=method,
            path=path,
        )
    return Call(method, path, query, payload, parse, ok, on_behalf_of=on_behalf_of)


def make_request(cfg: Settings, call: Call[T]) -> Request:
    headers = [("accept", "application/json"), ("user-agent", USER_AGENT)]
    if call.body is not None or call.method != "GET":
        headers.append(("content-type", "application/json"))
    if cfg.bearer:
        headers.append(("authorization", f"Bearer {cfg.bearer}"))
    effective_on_behalf = call.on_behalf_of if call.on_behalf_of is not None else cfg.on_behalf_of
    if effective_on_behalf:
        headers.append(("superaligned-on-behalf-of", effective_on_behalf))
    return Request(
        call.method, cfg.base_url + call.path, call.path, call.query, tuple(headers), call.body
    )


def decode(call: Call[T], response: Response) -> T:
    if response.status in call.ok:
        try:
            return call.parse(response.body)
        except (ValidationError, UnicodeDecodeError) as err:
            raise DecodeError(
                "the response does not match its model",
                status=response.status,
                request_sent=True,
                method=call.method,
                path=call.path,
            ) from err
    raise error_of(call, response)


def error_of(call: Call[T], response: Response) -> SuperalignedError:
    code: str | None = None
    message = f"HTTP {response.status}"
    details: JsonValue = None
    try:
        parsed = _json_adapter().validate_json(response.body)
    except ValidationError:
        parsed = None
    if isinstance(parsed, dict):
        inner = parsed.get("error")
        if isinstance(inner, dict):
            raw_code = inner.get("code")
            raw_message = inner.get("message")
            code = raw_code if isinstance(raw_code, str) else None
            message = raw_message if isinstance(raw_message, str) else message
            details = inner.get("details")
    cls = _BY_CODE.get(code or "") or _BY_STATUS.get(response.status)
    if cls is None:
        cls = InternalError if response.status >= 500 else SuperalignedError
    return cls(
        message,
        status=response.status,
        code=code,
        details=details,
        retry_after=_retry_after(response),
        request_sent=True,
        method=call.method,
        path=call.path,
    )


def _retry_after(response: Response) -> float | None:
    for key, value in response.headers:
        if key.lower() == "retry-after":
            try:
                seconds = float(value)
            except ValueError:
                return None
            return seconds if math.isfinite(seconds) and seconds >= 0 else None
    return None
