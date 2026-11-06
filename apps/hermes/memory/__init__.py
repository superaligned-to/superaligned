from __future__ import annotations

import json
import logging
import os
import shutil
import threading
from pathlib import Path
from typing import Any, Optional

from agent.memory_provider import MemoryProvider as HermesMemoryProvider, RecallStatus, spawn_context_thread

from .host import Host, is_id, tool_call_id

logger = logging.getLogger(__name__)

CONFIG = "memory.json"
MAX_SEEN = 4096


def _home() -> Path:
    try:
        from hermes_constants import get_hermes_home

        return Path(get_hermes_home())
    except Exception:
        raw = os.environ.get("HERMES_HOME", "").strip()
        return Path(raw).expanduser() if raw else Path.home() / ".hermes"


def load_config(home: Path) -> Optional[dict[str, Any]]:
    try:
        cfg = json.loads((home / CONFIG).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(cfg, dict):
        return None
    args, env, timeout = cfg.get("args", []), cfg.get("env", {}), cfg.get("timeout_ms")
    ok = (
        is_id(cfg.get("installation_id"))
        and is_id(cfg.get("namespace"))
        and isinstance(cfg.get("command"), str) and cfg["command"] != ""
        and isinstance(args, list) and all(isinstance(a, str) for a in args)
        and isinstance(env, dict) and all(isinstance(k, str) and isinstance(v, str) for k, v in env.items())
        and isinstance(timeout, int) and not isinstance(timeout, bool) and timeout > 0
    )
    return cfg if ok else None


def runnable(cmd: str) -> bool:
    if os.path.isabs(cmd):
        return os.path.isfile(cmd) and os.access(cmd, os.X_OK)
    return shutil.which(cmd) is not None


def _outcome(content: Any) -> str:
    if isinstance(content, str):
        try:
            parsed = json.loads(content)
        except ValueError:
            return "success"
        if isinstance(parsed, dict) and "error" in parsed:
            return "failure"
    return "success"


def _arguments(raw: Any) -> Any:
    if not isinstance(raw, str):
        return raw
    try:
        return json.loads(raw)
    except ValueError:
        return raw


def tool_events(messages: list[dict[str, Any]]) -> list[tuple[str, dict[str, Any]]]:
    start = 0
    for idx, msg in enumerate(messages):
        if isinstance(msg, dict) and msg.get("role") == "user":
            start = idx + 1
    calls: dict[str, tuple[str, Any]] = {}
    out: list[tuple[str, dict[str, Any]]] = []
    for msg in messages[start:]:
        if not isinstance(msg, dict):
            continue
        if msg.get("role") == "assistant":
            for tc in msg.get("tool_calls") or []:
                fn = tc.get("function") if isinstance(tc, dict) else None
                if isinstance(fn, dict) and isinstance(tc.get("id"), str):
                    calls[tc["id"]] = (str(fn.get("name") or ""), _arguments(fn.get("arguments")))
        if msg.get("role") != "tool":
            continue
        raw = msg.get("tool_call_id")
        name, args = calls.get(raw, ("", None)) if isinstance(raw, str) else ("", None)
        name = msg.get("name") if isinstance(msg.get("name"), str) and msg.get("name") else name
        data: dict[str, Any] = {"outcome": _outcome(msg.get("content"))}
        if name:
            data["tool_name"] = name
        if args is not None:
            data["tool_arguments"] = args
        out.append((tool_call_id(raw, name, args), data))
    return out


class MemoryProvider(HermesMemoryProvider):
    def __init__(self) -> None:
        self._host: Optional[Host] = None
        self._session = ""
        self._primary = True
        self._count = 0
        self._seen: set[str] = set()
        self._lock = threading.Lock()

    @property
    def name(self) -> str:
        return "memory"

    def is_available(self) -> bool:
        cfg = load_config(_home())
        return cfg is not None and runnable(cfg["command"])

    def unavailable_reason(self) -> str:
        return "run `memory install hermes` to write $HERMES_HOME/memory.json"

    def initialize(self, session_id: str, **kwargs: Any) -> None:
        home = Path(kwargs["hermes_home"]) if kwargs.get("hermes_home") else _home()
        cfg = load_config(home)
        if cfg is None:
            logger.warning("memory: no valid %s; run `memory install hermes`", home / CONFIG)
            return
        self._session = session_id
        self._primary = kwargs.get("agent_context", "primary") == "primary"
        self._host = Host(cfg, spawn=lambda target, name: spawn_context_thread(target, name=name),
                          log=logger.warning)
        self._host.connect()

    def system_prompt_block(self) -> str:
        return ""

    def prefetch(self, query: str, *, session_id: str = "") -> str:
        host = self._host
        if host is None:
            return ""
        host.settle("unknown")
        text, self._count = host.resolve(session_id or self._session, query)
        return text

    def recall_status(self) -> Optional[RecallStatus]:
        return RecallStatus(provider_label="memory", count=self._count) if self._count else None

    def sync_turn(self, user_content: str, assistant_content: str, *, session_id: str = "",
                  messages: Optional[list[dict[str, Any]]] = None, **kwargs: Any) -> None:
        host = self._host
        if host is None:
            return
        host.settle("dispatched")
        if not self._primary:
            return
        sid = session_id or self._session
        host.event(sid, "message.received", {"message_text": user_content})
        for call_id, data in tool_events(messages or []):
            with self._lock:
                if call_id in self._seen:
                    continue
                if len(self._seen) >= MAX_SEEN:
                    self._seen.clear()
                self._seen.add(call_id)
            host.event(sid, "tool.completed", data, call_id)

    def on_session_end(self, messages: list[dict[str, Any]]) -> None:
        if self._host is not None and self._primary:
            self._host.event(self._session, "session.ended", {})

    def on_session_switch(self, new_session_id: str, *, parent_session_id: str = "", reset: bool = False,
                          rewound: bool = False, **kwargs: Any) -> None:
        self._session = new_session_id

    def get_tool_schemas(self) -> list[dict[str, Any]]:
        return []

    def get_config_schema(self) -> list[dict[str, Any]]:
        return []

    def shutdown(self) -> None:
        host, self._host = self._host, None
        if host is not None:
            host.close(5.0)


def register(ctx: Any) -> None:
    ctx.register_memory_provider(MemoryProvider())
