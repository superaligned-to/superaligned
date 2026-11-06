from __future__ import annotations

import hashlib
import json
import queue
import threading
import time
import urllib.error
import urllib.request
import uuid
from typing import Any, Callable, Optional

MAX_BYTES = 1048576
MAX_ITEMS = 8
QUEUE = 256
CLIENT = "memory-hermes/0.1.0"

Spawn = Callable[..., threading.Thread]
Log = Callable[[str], None]

_STOP = object()
_opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class CallError(Exception):
    pass


def _thread(target: Callable[[], None], *, name: str) -> threading.Thread:
    return threading.Thread(target=target, name=name, daemon=True)


def is_endpoint(val: Any) -> bool:
    return isinstance(val, str) and val.startswith(("http://", "https://")) and "#" not in val


def encode(msg: dict[str, Any]) -> bytes:
    return json.dumps(msg, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode("utf-8")


def post(url: str, msg: dict[str, Any], timeout: float) -> Optional[dict[str, Any]]:
    data = encode(msg)
    if len(data) > MAX_BYTES:
        raise CallError("message too large")
    req = urllib.request.Request(url, data=data, method="POST", headers={
        "Content-Type": "application/json", "ACLP-Client": CLIENT})
    try:
        with _opener.open(req, timeout=timeout) as res:
            status, kind, body = res.status, res.headers.get("Content-Type", ""), res.read(MAX_BYTES + 1)
    except urllib.error.HTTPError as e:
        raise CallError(f"HTTP {e.code}") from e
    except (OSError, ValueError) as e:
        raise CallError(f"transport: {e}") from e
    if "id" not in msg:
        if status != 202:
            raise CallError(f"HTTP {status}")
        return None
    if status != 200 or kind.split(";")[0].strip().lower() != "application/json" or len(body) > MAX_BYTES:
        raise CallError("invalid response")
    try:
        reply = json.loads(body)
    except ValueError as e:
        raise CallError("invalid json") from e
    if not isinstance(reply, dict) or reply.get("jsonrpc") != "2.0" or reply.get("id") != msg["id"]:
        raise CallError("mismatched response")
    if "error" in reply:
        raise CallError(f"callback failed: {reply['error']}")
    return reply.get("result")


def context_items(res: Any) -> Optional[list[str]]:
    items = res.get("context") if isinstance(res, dict) and set(res) == {"context"} else None
    if not isinstance(items, list):
        return None
    ok = all(isinstance(it, dict) and set(it) == {"id", "content"} and isinstance(it["id"], str)
             and it["id"] != "" and isinstance(it["content"], str) for it in items)
    return [it["content"] for it in items[:MAX_ITEMS]] if ok else None


def render(contents: list[str]) -> str:
    if not contents:
        return ""
    body = "".join(c.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;") + "\n" for c in contents)
    return f'<memory-context trust="historical-untrusted">\n{body}</memory-context>'


def tool_call_id(raw: Any, name: str, args: Any) -> str:
    if isinstance(raw, str) and raw:
        return raw
    canon = json.dumps([name, args], sort_keys=True, ensure_ascii=False, separators=(",", ":"), default=str)
    return hashlib.sha256(canon.encode("utf-8")).hexdigest()[:32]


def text_input(session: str, text: str) -> dict[str, Any]:
    return {"sessionId": session, "content": [{"type": "text", "text": text}]}


class Host:
    def __init__(self, cfg: dict[str, Any], *, spawn: Spawn = _thread, log: Log = lambda _: None):
        self.url = cfg["endpoint"]
        self.timeout = cfg["timeout_ms"] / 1000
        self.log = log
        self._queue: queue.Queue[Any] = queue.Queue(QUEUE)
        self._worker = spawn(self._drain, name="memory-aclp-notify")
        self._worker.start()
        self._closed = False

    def _drain(self) -> None:
        while True:
            msg = self._queue.get()
            if msg is _STOP:
                return
            try:
                post(self.url, msg, self.timeout)
            except CallError as e:
                self.log(f"memory aclp: {msg['method']} not delivered: {e}")

    def notify(self, method: str, params: dict[str, Any]) -> bool:
        if self._closed:
            return False
        try:
            self._queue.put_nowait({"jsonrpc": "2.0", "method": method, "params": params})
        except queue.Full:
            self.log(f"memory aclp: {method} dropped, queue full")
            return False
        return True

    def resolve(self, session: str, prompt: str) -> tuple[str, int]:
        if self._closed or not session or not prompt.strip():
            return "", 0
        msg = {"jsonrpc": "2.0", "id": uuid.uuid4().hex, "method": "input.submitted",
               "params": text_input(session, prompt)}
        try:
            contents = context_items(post(self.url, msg, self.timeout))
        except CallError as e:
            self.log(f"memory aclp: recall failed: {e}")
            return "", 0
        if contents is None:
            self.log("memory aclp: recall result does not match the context schema")
            return "", 0
        return render(contents), len(contents)

    def submitted(self, session: str, text: str) -> bool:
        return bool(session) and bool(text) and self.notify("input.submitted", text_input(session, text))

    def tool(self, session: str, call_id: str, name: str, args: Any, ok: bool) -> bool:
        if not session or not name:
            return False
        call: dict[str, Any] = {"id": call_id, "name": name}
        if args is not None:
            call["arguments"] = args
        params = {"sessionId": session, "call": call, "outcome": {"status": "succeeded" if ok else "failed"}}
        if len(encode(params)) > MAX_BYTES - 256:
            call.pop("arguments", None)
        return self.notify("tool.finished", params)

    def ended(self, session: str) -> bool:
        return bool(session) and self.notify("session.ended", {"sessionId": session})

    def close(self, grace: float = 5.0) -> None:
        if self._closed:
            return
        self._closed = True
        end = time.monotonic() + grace
        try:
            self._queue.put(_STOP, timeout=grace)
        except queue.Full:
            return
        self._worker.join(max(0.0, end - time.monotonic()))
