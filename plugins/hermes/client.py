from __future__ import annotations

import json
import urllib.error
import urllib.request
from typing import Any
from urllib.parse import quote, urlsplit

MAX_RESPONSE_BYTES = 1_000_000


class SuperalignedError(Exception):
    pass


class ConflictError(SuperalignedError):
    pass


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


_opener = urllib.request.build_opener(_NoRedirect)


def valid_url(raw: str) -> str:
    url = raw.strip().rstrip("/")
    parts = urlsplit(url)
    if parts.scheme not in ("http", "https") or not parts.hostname:
        raise ValueError("url must start with http:// or https://")
    if parts.username or parts.password:
        raise ValueError("put the token in SUPERALIGNED_TOKEN, not in the url")
    return url


class Client:
    def __init__(self, url: str, graph: str, token: str, timeout: float) -> None:
        self._base = f"{valid_url(url)}/v1/graphs/{quote(graph, safe='')}"
        self._timeout = timeout
        self._headers = {"Content-Type": "application/json", "User-Agent": "superaligned-hermes"}
        if token:
            self._headers["Authorization"] = f"Bearer {token}"

    def recall(
        self, prompt: str, workspace: str, session_id: str, min_relevance: float | None = None
    ) -> dict[str, Any]:
        body: dict[str, Any] = {"prompt": prompt, "agent": "hermes", "withMemories": True}
        if min_relevance is not None:
            body["minRelevance"] = min_relevance
        if workspace:
            body["workspace"] = workspace
        if session_id:
            body["sessionKey"] = session_id
        return self._post("/recalls", body)

    def apply(self, operations: list[dict[str, Any]], session_id: str) -> dict[str, Any]:
        body: dict[str, Any] = {"operations": operations, "agent": "hermes"}
        if session_id:
            body["session_key"] = session_id
        return self._post("/apply", body)

    def _post(self, path: str, body: dict[str, Any]) -> dict[str, Any]:
        request = urllib.request.Request(
            self._base + path,
            data=json.dumps(body).encode(),
            headers=self._headers,
            method="POST",
        )
        try:
            with _opener.open(request, timeout=self._timeout) as response:
                raw = response.read(MAX_RESPONSE_BYTES + 1)
        except urllib.error.HTTPError as error:
            error.close()
            if error.code in (401, 403):
                raise SuperalignedError("Superaligned refused the token") from None
            if error.code == 409:
                raise ConflictError("Superaligned answered with HTTP 409") from None
            raise SuperalignedError(f"Superaligned answered with HTTP {error.code}") from None
        except OSError:
            raise SuperalignedError("Superaligned is not reachable") from None
        if len(raw) > MAX_RESPONSE_BYTES:
            raise SuperalignedError("Superaligned sent too much data")
        try:
            parsed = json.loads(raw)
        except ValueError:
            raise SuperalignedError("Superaligned sent an answer that is not JSON") from None
        if not isinstance(parsed, dict):
            raise SuperalignedError("Superaligned sent an unexpected answer")
        return parsed
