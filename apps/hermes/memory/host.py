from __future__ import annotations

import hashlib
import html
import json
import math
import os
import subprocess
import threading
import time
import uuid
from typing import Any, Callable, Optional

VERSION = "0.1"
PRE_INIT_FRAME = 65536
INIT_TIMEOUT_S = 5.0
MAX_ID_BYTES = 128
MAX_STDERR_LINES = 64
BOUNDARY = "model.before_request"
EVENTS = ("message.received", "tool.completed", "session.ended")
FIELDS = ("current_task", "message_text", "tool_name", "tool_arguments")
BUDGET = {"max_tokens": 2000, "max_items": 8, "max_bytes": 8192,
          "tokenizer": {"id": "aclp-hermes-estimate", "revision": "1"}}
HOST = {"name": "hermes-memory", "version": "0.1.0"}

Spawn = Callable[..., threading.Thread]
Log = Callable[[str], None]


class ProtocolError(Exception):
    pass


def _thread(target: Callable[[], None], *, name: str) -> threading.Thread:
    return threading.Thread(target=target, name=name, daemon=True)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for k, v in pairs:
        if k in out:
            raise ProtocolError("duplicate key")
        out[k] = v
    return out


def _const(_: str) -> Any:
    raise ProtocolError("non-finite number")


def _float(raw: str) -> float:
    val = float(raw)
    if not math.isfinite(val):
        raise ProtocolError("non-finite number")
    return val


def is_id(val: Any) -> bool:
    return isinstance(val, str) and 0 < len(val.encode("utf-8")) <= MAX_ID_BYTES


def _is_count(val: Any) -> bool:
    return isinstance(val, int) and not isinstance(val, bool) and 0 <= val <= 9007199254740991


def _error_ok(err: Any) -> bool:
    if not isinstance(err, dict) or not set(err) <= {"code", "message", "data"}:
        return False
    if not isinstance(err.get("code"), int) or isinstance(err.get("code"), bool):
        return False
    if not isinstance(err.get("message"), str):
        return False
    if "data" not in err:
        return True
    data = err["data"]
    return isinstance(data, dict) and set(data) == {"reason"} and isinstance(data["reason"], str)


def decode(line: bytes) -> dict[str, Any]:
    try:
        text = line.decode("utf-8")
    except UnicodeDecodeError as e:
        raise ProtocolError("invalid utf-8") from e
    try:
        msg = json.loads(text, object_pairs_hook=_pairs, parse_constant=_const, parse_float=_float)
    except ValueError as e:
        raise ProtocolError("invalid json") from e
    if not isinstance(msg, dict) or msg.get("jsonrpc") != "2.0":
        raise ProtocolError("invalid envelope")
    keys = set(msg)
    if "method" in msg:
        if not keys <= {"jsonrpc", "id", "method", "params"} or not isinstance(msg["method"], str):
            raise ProtocolError("invalid envelope")
        if "id" in msg and not is_id(msg["id"]):
            raise ProtocolError("invalid envelope")
        return msg
    if keys == {"jsonrpc", "id", "result"} and is_id(msg["id"]):
        return msg
    if keys == {"jsonrpc", "id", "error"} and (msg["id"] is None or is_id(msg["id"])) and _error_ok(msg["error"]):
        return msg
    raise ProtocolError("invalid envelope")


def encode(msg: dict[str, Any]) -> bytes:
    return json.dumps(msg, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode("utf-8") + b"\n"


class Conn:
    def __init__(self, argv: list[str], env: dict[str, str], *, spawn: Spawn = _thread, log: Log = lambda _: None):
        self.argv = argv
        self.env = env
        self.spawn = spawn
        self.log = log
        self.max_in = PRE_INIT_FRAME
        self.max_out = PRE_INIT_FRAME
        self.closed = False
        self.reason = ""
        self.connection_id = ""
        self._lock = threading.Lock()
        self._wlock = threading.Lock()
        self._pending: dict[str, list[Any]] = {}
        self._seq = 0
        self._proc: Optional[subprocess.Popen[bytes]] = None

    def start(self) -> None:
        self._proc = subprocess.Popen(self.argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=subprocess.PIPE, env=self.env, close_fds=True)
        self.spawn(self._read, name="memory-aclp-reader").start()
        self.spawn(self._stderr, name="memory-aclp-stderr").start()

    def _stderr(self) -> None:
        proc = self._proc
        if proc is None or proc.stderr is None:
            return
        n = 0
        for raw in iter(lambda: proc.stderr.readline(4096), b""):
            n += 1
            if n <= MAX_STDERR_LINES:
                self.log("memory aclp: " + raw.decode("utf-8", "replace").rstrip())
        proc.stderr.close()

    def _read(self) -> None:
        proc = self._proc
        if proc is None or proc.stdout is None:
            return
        self._frames(proc.stdout)
        proc.stdout.close()

    def _frames(self, out: Any) -> None:
        while True:
            line = out.readline(self.max_in + 2)
            if not line:
                self.close("eof")
                return
            if not line.endswith(b"\n"):
                self.close("frame too large" if len(line) > self.max_in else "unterminated frame")
                return
            body = line[:-1]
            if body.endswith(b"\r"):
                body = body[:-1]
            if len(body) > self.max_in:
                self.close("frame too large")
                return
            try:
                msg = decode(body)
            except ProtocolError as e:
                self.close(f"malformed frame: {e}")
                return
            self._dispatch(msg)

    def _dispatch(self, msg: dict[str, Any]) -> None:
        if "method" in msg:
            if "id" in msg:
                self.write({"jsonrpc": "2.0", "id": msg["id"],
                            "error": {"code": -32601, "message": "Method not found"}})
            return
        with self._lock:
            slot = self._pending.pop(msg["id"], None) if msg["id"] is not None else None
        if slot is None:
            return
        slot[1] = msg
        slot[0].set()

    def write(self, msg: dict[str, Any]) -> bool:
        data = encode(msg)
        if len(data) - 1 > self.max_out:
            raise ValueError("frame too large")
        proc = self._proc
        if self.closed or proc is None or proc.stdin is None:
            return False
        with self._wlock:
            try:
                proc.stdin.write(data)
                proc.stdin.flush()
            except (BrokenPipeError, OSError, ValueError):
                self.close("write failed")
                return False
        return True

    def fits(self, msg: dict[str, Any]) -> bool:
        return len(encode(msg)) - 1 <= self.max_out

    def send(self, method: str, params: dict[str, Any]) -> Optional[list[Any]]:
        with self._lock:
            self._seq += 1
            rid = f"h{self._seq}"
            slot = [threading.Event(), None, rid]
            self._pending[rid] = slot
        if not self.write({"jsonrpc": "2.0", "id": rid, "method": method, "params": params}):
            with self._lock:
                self._pending.pop(rid, None)
            return None
        return slot

    def wait(self, slot: list[Any], timeout: float) -> Optional[dict[str, Any]]:
        slot[0].wait(timeout)
        with self._lock:
            if slot[1] is None:
                self._pending.pop(slot[2], None)
        return slot[1]

    def notify(self, method: str, params: dict[str, Any]) -> bool:
        return self.write({"jsonrpc": "2.0", "method": method, "params": params})

    def close(self, reason: str) -> None:
        with self._lock:
            if self.closed:
                return
            self.closed = True
            self.reason = reason
            slots = list(self._pending.values())
            self._pending.clear()
        if reason not in ("eof", "shutdown", "replaced"):
            self.log(f"memory aclp: connection closed: {reason}")
        for slot in slots:
            slot[0].set()
        proc = self._proc
        if proc is not None and proc.stdin is not None:
            try:
                proc.stdin.close()
            except OSError:
                pass

    def shutdown(self, grace: float) -> None:
        self.close("shutdown")
        proc = self._proc
        if proc is None:
            return
        try:
            proc.wait(grace)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()

    def kill(self) -> None:
        self.close("replaced")
        proc = self._proc
        if proc is not None and proc.poll() is None:
            proc.kill()
            proc.wait()


def tool_call_id(raw: Any, name: str, args: Any) -> str:
    if is_id(raw):
        return raw
    canon = json.dumps([name, args], sort_keys=True, ensure_ascii=False, separators=(",", ":"), default=str)
    return hashlib.sha256(canon.encode("utf-8")).hexdigest()[:32]


def render(name: str, contents: list[str]) -> str:
    if not contents:
        return ""
    body = "\n\n".join(c.strip() for c in contents)
    return f'<aclp-context server="{html.escape(name, quote=True)}">\n{body}\n</aclp-context>'


def tokens(text: str) -> int:
    return math.ceil(len(text) / 4)


def select(name: str, items: list[dict[str, Any]], scope: dict[str, str], budget: dict[str, Any]
           ) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    if len(items) > budget["max_items"]:
        return [], []
    size = len(json.dumps(items, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
    if size > budget["max_bytes"]:
        return [], []
    ids = [it.get("id") if isinstance(it, dict) else None for it in items]
    dup = {i for i in ids if is_id(i) and ids.count(i) > 1}
    chosen: list[dict[str, Any]] = []
    marks: list[dict[str, Any]] = []
    for idx, it in enumerate(items):
        ref: dict[str, Any] = {"id": it["id"]} if isinstance(it, dict) and is_id(it.get("id")) and it["id"] not in dup \
            else {"response_index": idx}
        if not isinstance(it, dict) or not is_id(it.get("id")) or it["id"] in dup or not isinstance(it.get("content"), str):
            marks.append({**ref, "status": "rejected", "reason": "invalid"})
            continue
        rel = it.get("relevance")
        if rel is not None and (not isinstance(rel, (int, float)) or isinstance(rel, bool) or not 0 <= rel <= 1):
            marks.append({**ref, "status": "rejected", "reason": "invalid"})
            continue
        sc = it.get("scope")
        if not isinstance(sc, dict) or sc.get("kind") != scope["kind"] or sc.get("id") != scope["id"]:
            marks.append({**ref, "status": "rejected", "reason": "scope"})
            continue
        if tokens(render(name, [c["content"] for c in chosen] + [it["content"]])) > budget["max_tokens"]:
            marks.append({**ref, "status": "omitted", "reason": "budget"})
            continue
        chosen.append(it)
        marks.append({**ref, "status": "selected"})
    return chosen, marks


def _validate_init(res: Any, offered: list[str]) -> Optional[dict[str, Any]]:
    if not isinstance(res, dict) or res.get("version") != VERSION:
        return None
    server = res.get("server")
    profiles = res.get("profiles")
    limits = res.get("limits")
    if not isinstance(server, dict) or not is_id(server.get("id")) or not isinstance(server.get("name"), str):
        return None
    if not isinstance(profiles, list) or not all(isinstance(p, str) and p in offered for p in profiles):
        return None
    if not isinstance(limits, dict):
        return None
    frame, inflight = limits.get("max_frame_bytes"), limits.get("max_inflight_resolves")
    if not (_is_count(frame) and frame > 0 and _is_count(inflight) and inflight > 0):
        return None
    return res


class Host:
    def __init__(self, cfg: dict[str, Any], *, spawn: Spawn = _thread, log: Log = lambda _: None,
                 limits: Optional[dict[str, int]] = None):
        self.cfg = cfg
        self.spawn = spawn
        self.log = log
        self.limits = limits or {"max_frame_bytes": 1048576, "max_inflight_resolves": 4}
        self.scope = {"kind": "project", "id": cfg["namespace"]}
        self.grants = {"events": list(EVENTS), "input_fields": list(FIELDS), "scopes": [self.scope]}
        self.conn: Optional[Conn] = None
        self.name = "memory"
        self.events = False
        self.inflight = 4
        self.pending: Optional[dict[str, Any]] = None
        self._abandoned: dict[str, float] = {}
        self._seqs: dict[str, int] = {}
        self._lock = threading.Lock()
        self._clock = threading.Lock()

    def _env(self) -> dict[str, str]:
        env = {k: os.environ[k] for k in ("PATH", "HOME") if k in os.environ}
        env.update(self.cfg.get("env") or {})
        return env

    def connect(self) -> bool:
        with self._clock:
            return self._connect()

    def _connect(self) -> bool:
        if self.conn is not None and not self.conn.closed:
            return True
        if self.conn is not None:
            self.conn.kill()
        conn = Conn([self.cfg["command"], *self.cfg.get("args", [])], self._env(), spawn=self.spawn, log=self.log)
        self.conn = conn
        self._abandoned.clear()
        try:
            conn.start()
        except OSError as e:
            self.log(f"memory aclp: could not start {self.cfg['command']}: {e}")
            conn.close("spawn failed")
            return False
        profiles = ["events-v1"]
        params = {
            "versions": [VERSION],
            "installation_id": self.cfg["installation_id"],
            "connection_id": uuid.uuid4().hex,
            "host": HOST,
            "capabilities": {"boundaries": [BOUNDARY], "profiles": profiles, "residency": "append_only"},
            "grants": self.grants,
            "limits": self.limits,
        }
        slot = conn.send("initialize", params)
        reply = conn.wait(slot, INIT_TIMEOUT_S) if slot else None
        res = _validate_init(reply.get("result") if reply else None, profiles)
        if res is None:
            conn.close("initialize failed")
            return False
        conn.connection_id = params["connection_id"]
        conn.max_in = min(self.limits["max_frame_bytes"], res["limits"]["max_frame_bytes"])
        conn.max_out = conn.max_in
        self.inflight = min(self.limits["max_inflight_resolves"], res["limits"]["max_inflight_resolves"])
        self.name = res["server"]["name"] or res["server"]["id"]
        self.events = "events-v1" in res["profiles"]
        return True

    def _sequence(self, session: str) -> int:
        prev = self._seqs.get(session, 0)
        seq = max(prev + 1, time.time_ns() // 1000)
        self._seqs[session] = seq
        return seq

    def event(self, session: str, kind: str, data: dict[str, Any], call_id: Optional[str] = None) -> bool:
        conn = self.conn
        if conn is None or conn.closed or not self.events or kind not in self.grants["events"] or not is_id(session):
            return False
        data = {k: v for k, v in data.items() if k in self.grants["input_fields"] or k == "outcome"}
        cuts: list[dict[str, str]] = []
        with self._lock:
            ev: dict[str, Any] = {"event_id": uuid.uuid4().hex, "session_id": session,
                                  "sequence": self._sequence(session), "type": kind}
        if call_id is not None:
            ev["tool_call_id"] = call_id
        msg = {"jsonrpc": "2.0", "method": "events/notify",
               "params": {"connection_id": conn.connection_id, "event": ev}}
        for field in ("tool_arguments", "message_text", "tool_name", None):
            ev["data"] = data
            ev["truncations"] = cuts
            if conn.fits(msg):
                return conn.notify("events/notify", msg["params"])
            if field in data:
                data = {k: v for k, v in data.items() if k != field}
                cuts = [*cuts, {"field": field, "reason": "byte_limit"}]
        return False

    def _busy(self) -> bool:
        now = time.monotonic()
        for rid, until in list(self._abandoned.items()):
            if until <= now:
                self._abandoned.pop(rid, None)
        return len(self._abandoned) >= self.inflight

    def resolve(self, session: str, task: str) -> tuple[str, int]:
        if not is_id(session) or not task.strip():
            return "", 0
        deadline = time.monotonic() + self.cfg["timeout_ms"] / 1000
        if not self.connect():
            return "", 0
        conn = self.conn
        timeout_ms = int((deadline - time.monotonic()) * 1000)
        if conn is None or timeout_ms <= 0 or self._busy():
            return "", 0
        mrid = uuid.uuid4().hex
        params: dict[str, Any] = {
            "connection_id": conn.connection_id, "session_id": session, "model_request_id": mrid,
            "boundary": BOUNDARY, "generation": 0, "scope": self.scope, "cause_event_ids": [],
            "input": {"current_task": task}, "truncations": [], "budget": BUDGET, "timeout_ms": timeout_ms,
        }
        if not conn.fits({"jsonrpc": "2.0", "id": "h0000000000", "method": "context/resolve", "params": params}):
            params["input"] = {}
            params["truncations"] = [{"field": "current_task", "reason": "byte_limit"}]
        slot = conn.send("context/resolve", params)
        if slot is None:
            return "", 0
        rid = slot[2]
        reply = conn.wait(slot, timeout_ms / 1000)
        base = {"connection": conn, "session_id": session, "model_request_id": mrid, "resolve_request_id": rid}
        if reply is None:
            self._abandoned[rid] = time.monotonic() + timeout_ms / 1000
            self._receipt({**base, "marks": []}, "aborted")
            return "", 0
        items = reply.get("result", {}).get("items") if isinstance(reply.get("result"), dict) else None
        chosen, marks = select(self.name, items, self.scope, BUDGET) if isinstance(items, list) else ([], [])
        with self._lock:
            self.pending = {**base, "marks": marks}
        return render(self.name, [c["content"] for c in chosen]), len(chosen)

    def settle(self, outcome: str) -> None:
        with self._lock:
            pending, self.pending = self.pending, None
        if pending is None:
            return
        if outcome == "dispatched" and not any(m["status"] == "selected" for m in pending["marks"]):
            outcome = "no_context"
        self._receipt(pending, outcome)

    def _receipt(self, pending: dict[str, Any], outcome: str) -> None:
        conn = pending["connection"]
        if conn.closed:
            return
        status = {"dispatched": "included", "unknown": "unknown"}.get(outcome)
        items = []
        for m in pending["marks"]:
            if m["status"] != "selected":
                items.append(m)
            elif status is not None:
                items.append({**m, "status": status})
            else:
                items.append({**m, "status": "omitted", "reason": "aborted"})
        conn.notify("context/receipt", {
            "receipt_id": uuid.uuid4().hex, "connection_id": conn.connection_id,
            "session_id": pending["session_id"], "model_request_id": pending["model_request_id"],
            "resolve_request_id": pending["resolve_request_id"], "outcome": outcome, "items": items,
        })

    def close(self, grace: float = 5.0) -> None:
        self.settle("unknown")
        conn, self.conn = self.conn, None
        if conn is not None:
            conn.shutdown(grace)
