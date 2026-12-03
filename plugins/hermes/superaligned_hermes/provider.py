from __future__ import annotations

import importlib
import json
import logging
import os
import threading
from abc import ABC, abstractmethod
from collections.abc import Mapping, Sequence
from concurrent.futures import Future, ThreadPoolExecutor
from pathlib import Path
from typing import TYPE_CHECKING, Any, Literal, cast

import aclp
import httpx
import superaligned
from aclp.events import ClientInfo, EventMethod
from pydantic import JsonValue
from superaligned import RecalledMemory
from superaligned.aclp import build_context_items, is_filler_prompt

from .config import (
    SuperalignedHermesConfig,
    config_schema,
    has_local_config,
    resolve_config,
)

PLUGIN_NAME = "superaligned"
PLUGIN_VERSION = "0.1.0"

_LOGGER = logging.getLogger("superaligned_hermes")


class LocalMemoryProvider(ABC):
    @property
    @abstractmethod
    def name(self) -> str: ...

    @abstractmethod
    def is_available(self) -> bool: ...

    @abstractmethod
    def initialize(self, session_id: str, **kwargs: object) -> None: ...

    def system_prompt_block(self) -> str:
        return ""

    def prefetch(self, query: str, session_id: str = "") -> str:
        return ""

    def queue_prefetch(self, query: str, session_id: str = "") -> None:
        return None

    def sync_turn(
        self,
        user: str,
        assistant: str,
        session_id: str = "",
        messages: Sequence[Mapping[str, object]] | None = None,
    ) -> None:
        return None

    def on_pre_compress(self, messages: Sequence[Mapping[str, object]] | None = None) -> None:
        return None

    def on_session_end(self, messages: Sequence[Mapping[str, object]] | None = None) -> None:
        return None

    def on_memory_write(
        self,
        action: str,
        target: str,
        content: str,
        metadata: Mapping[str, object] | None = None,
    ) -> None:
        return None

    def get_tool_schemas(self) -> list[dict[str, object]]:
        return []

    def handle_tool_call(
        self,
        name: str,
        arguments: Mapping[str, object],
        **kwargs: object,
    ) -> str:
        return "{}"

    def get_config_schema(self) -> list[dict[str, object]]:
        return []

    def shutdown(self) -> None:
        return None


def _resolve_memory_provider_base() -> type[Any]:
    for module_name in ("agent.memory_provider", "hermes_agent.agent.memory_provider"):
        try:
            module = importlib.import_module(module_name)
        except ImportError:
            continue
        candidate = getattr(module, "MemoryProvider", None)
        if isinstance(candidate, type):
            return candidate
    return LocalMemoryProvider


if TYPE_CHECKING:
    MemoryProviderBase = LocalMemoryProvider
else:
    MemoryProviderBase = _resolve_memory_provider_base()


def _non_empty(value: object) -> str | None:
    if not isinstance(value, str):
        return None
    stripped = value.strip()
    return stripped or None


def _optional_int(value: object) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int):
        return None
    return value


def _optional_bool(value: object) -> bool | None:
    return value if isinstance(value, bool) else None


def _basename(path_value: str | None) -> str | None:
    if path_value is None:
        return None
    cleaned = path_value.strip().rstrip("/\\")
    if not cleaned:
        return None
    base = os.path.basename(cleaned.replace("\\", "/"))
    return base or None


def _extract_content_text(content: object) -> str | None:
    direct = _non_empty(content)
    if direct is not None:
        return direct
    if not isinstance(content, Sequence) or isinstance(content, str | bytes):
        return None
    parts: list[str] = []
    for block in content:
        if isinstance(block, Mapping) and block.get("type") in ("text", "output_text"):
            text = _non_empty(block.get("text"))
            if text is not None:
                parts.append(text)
    return "\n".join(parts) if parts else None


def _last_message_by_role(
    messages: Sequence[Mapping[str, object]] | None,
    role: str,
) -> str | None:
    if not messages:
        return None
    for msg in reversed(messages):
        if msg.get("role") == role:
            text = _extract_content_text(msg.get("content"))
            if text is not None:
                return text
    return None


_LIVE_LOOP_GUIDANCE = (
    "Use superaligned_recall, superaligned_search, or superaligned_traverse for deeper context, "
    "and superaligned_apply to record durable decisions, preferences, facts, or corrections as you work."
)


def _format_recalled_memory(memory: RecalledMemory) -> str:
    category = _non_empty(memory.category)
    entity_ref = _non_empty(memory.entity_ref)
    rel_lines: list[str] = []
    for rel in memory.relations:
        if len(rel_lines) >= 2:
            break
        edge = _non_empty(rel.edge)
        target = _non_empty(rel.target_label) or _non_empty(rel.target)
        if edge is not None and target is not None:
            rel_lines.append(f"  -> {edge} {target}")
    if category is None and entity_ref is None and not rel_lines:
        return memory.content
    if category is not None or entity_ref is not None:
        meta: list[str] = []
        if category is not None:
            meta.append(category)
        mem_id = _non_empty(memory.id)
        if mem_id is not None:
            meta.append(f"id:{mem_id}")
        if entity_ref is not None:
            meta.append(f"about {entity_ref}")
        out = f"[{' | '.join(meta)}] {memory.content}"
    else:
        out = memory.content
    if rel_lines:
        out = f"{out}\n" + "\n".join(rel_lines)
    return out


def _format_memory_block(graph: str, items: Sequence[Mapping[str, str]]) -> str:
    if not items:
        return ""
    lines: list[str] = []
    for item in items:
        raw = item.get("content")
        if not raw:
            continue
        text = raw.strip()
        if not text:
            continue
        lines.append(text if text.startswith(("- ", "* ")) else f"- {text}")
    if not lines:
        return ""
    body = "\n".join(lines)
    return (
        f'<superaligned-memory graph="{graph}">\n'
        f"{body}\n\n"
        f"{_LIVE_LOOP_GUIDANCE}\n"
        "</superaligned-memory>"
    )


def _parse_direction(value: object) -> Literal["outgoing", "incoming", "both"] | None:
    if value == "outgoing":
        return "outgoing"
    if value == "incoming":
        return "incoming"
    if value == "both":
        return "both"
    return None


class SuperalignedMemoryProvider(MemoryProviderBase):
    def __init__(
        self,
        config: SuperalignedHermesConfig | Mapping[str, object] | None = None,
        *,
        env: Mapping[str, str] | None = None,
        cwd: Path | None = None,
        httpx_transport: httpx.BaseTransport | None = None,
    ) -> None:
        if isinstance(config, SuperalignedHermesConfig):
            self._config = config
        else:
            self._config = resolve_config(config, env=env)
        self._env = env
        self._cwd = cwd
        self._httpx_transport = httpx_transport
        self._session_id: str | None = None
        self._workspace_cwd: str | None = str(cwd) if cwd is not None else None
        self._workspace: str | None = None
        self._client: superaligned.Client | None = None
        self._aclp_client: aclp.Client | None = None
        self._executor: ThreadPoolExecutor | None = None
        self._pending_prefetch: dict[tuple[str, str], Future[str]] = {}
        self._lock = threading.Lock()

    @property
    def name(self) -> str:
        return PLUGIN_NAME

    @property
    def config(self) -> SuperalignedHermesConfig:
        return self._config

    def is_available(self) -> bool:
        if not self._config.enabled:
            return False
        if self._config.configured_explicitly:
            return True
        return has_local_config(env=self._env, cwd=self._cwd)

    def _ensure_client(self) -> superaligned.Client:
        with self._lock:
            if self._client is None:
                self._client = superaligned.Client(
                    self._config.url,
                    bearer=self._config.token,
                    timeout=self._config.timeout_s,
                    httpx_transport=self._httpx_transport,
                )
            return self._client

    def _ensure_aclp_client(self) -> aclp.Client:
        with self._lock:
            if self._aclp_client is None:
                aclp_token = self._config.aclp_token or self._config.token
                auth = f"Bearer {aclp_token}" if aclp_token is not None else None
                client_info: ClientInfo = {
                    "name": "hermes-superaligned",
                    "version": PLUGIN_VERSION,
                    "harness": {"name": "hermes"},
                }
                aclp_client = aclp.Client(
                    self._config.aclp_url,
                    authorization=auth,
                    timeout=self._config.timeout_s,
                    client=client_info,
                    on_error=lambda err: _LOGGER.warning("aclp notification error: %s", err),
                )
                aclp_client.__enter__()
                self._aclp_client = aclp_client
            return self._aclp_client

    def _ensure_executor(self) -> ThreadPoolExecutor:
        with self._lock:
            if self._executor is None:
                self._executor = ThreadPoolExecutor(
                    max_workers=1,
                    thread_name_prefix="superaligned-prefetch",
                )
            return self._executor

    def _emit_aclp(self, method: EventMethod, params: Mapping[str, object]) -> None:
        try:
            aclp_client = self._ensure_aclp_client()
            aclp_client.notify(method, params)
            aclp_client.flush()
        except Exception as err:
            _LOGGER.warning("aclp emit %s failed: %s", method, err)

    def _emit_aclp_batch(
        self,
        events: Sequence[tuple[EventMethod, Mapping[str, object]]],
    ) -> None:
        if not events:
            return
        try:
            aclp_client = self._ensure_aclp_client()
            for method, params in events:
                aclp_client.notify(method, params)
            aclp_client.flush()
        except Exception as err:
            _LOGGER.warning("aclp batch emit failed: %s", err)

    def _structured_content(self, *, capture_only: bool = False) -> dict[str, object] | None:
        structured: dict[str, object] = {}
        if self._workspace_cwd is not None:
            structured["cwd"] = self._workspace_cwd
        if self._workspace is not None:
            structured["repo"] = self._workspace
        if capture_only:
            structured["captureOnly"] = True
        return structured or None

    def initialize(self, session_id: str, **kwargs: object) -> None:
        self._session_id = _non_empty(session_id) or "hermes-session"
        raw_cwd = _non_empty(kwargs.get("cwd"))
        if raw_cwd is not None:
            self._workspace_cwd = raw_cwd
        workspace = (
            _non_empty(kwargs.get("workspace"))
            or _non_empty(kwargs.get("repo"))
            or _basename(self._workspace_cwd)
        )
        if workspace is not None:
            self._workspace = workspace
        self._ensure_client()
        self._ensure_executor()
        self._emit_aclp("session.started", {"sessionId": self._session_id})

    def system_prompt_block(self) -> str:
        return (
            f'Superaligned persistent knowledge graph memory is active on graph "{self._config.graph}" '
            "alongside built-in MEMORY.md and USER.md. "
            "Use superaligned_recall before answering questions about prior decisions, user preferences, "
            "or project history. Use superaligned_search for exact names or identifiers, "
            "superaligned_traverse to inspect related nodes, and superaligned_apply to persist durable facts "
            "or corrections without creating duplicates."
        )

    def _recall_sync(self, query: str, session_id: str) -> str:
        if not query.strip() or is_filler_prompt(query):
            return ""
        try:
            client = self._ensure_client()
            result = client.graphs.recall(
                self._config.graph,
                query,
                session_key=session_id or None,
                limit=self._config.recall_limit,
                with_memories=True,
                include_source=False,
                abstain=True,
                workspace=self._workspace,
            )
            raw_items: list[dict[str, str]] = []
            if result.memories is not None:
                for memory in result.memories:
                    formatted = _format_recalled_memory(memory)
                    raw_items.append(
                        {"id": memory.id, "content": formatted}
                        if memory.id
                        else {"content": formatted}
                    )
            elif result.context.strip():
                raw_items.append({"content": result.context})
            items = build_context_items(raw_items, max_items=self._config.recall_limit)
            return _format_memory_block(self._config.graph, items)
        except Exception as err:
            _LOGGER.warning("superaligned recall failed: %s", err)
            return ""

    def queue_prefetch(self, query: str, session_id: str = "") -> None:
        cleaned = _non_empty(query)
        if cleaned is None or is_filler_prompt(cleaned):
            return
        sid = _non_empty(session_id) or self._session_id or "hermes-session"
        key = (sid, cleaned)
        executor = self._ensure_executor()
        with self._lock:
            existing = self._pending_prefetch.get(key)
            if existing is not None and not existing.done():
                return
            self._pending_prefetch[key] = executor.submit(self._recall_sync, cleaned, sid)

    def prefetch(self, query: str, session_id: str = "") -> str:
        cleaned = _non_empty(query)
        if cleaned is None:
            return ""
        sid = _non_empty(session_id) or self._session_id or "hermes-session"
        key = (sid, cleaned)
        with self._lock:
            future = self._pending_prefetch.pop(key, None)
        if future is not None:
            try:
                return future.result(timeout=self._config.timeout_s)
            except Exception as err:
                _LOGGER.warning("superaligned queued prefetch failed: %s", err)
                return ""
        return self._recall_sync(cleaned, sid)

    def sync_turn(
        self,
        user: str,
        assistant: str,
        session_id: str = "",
        messages: Sequence[Mapping[str, object]] | None = None,
    ) -> None:
        sid = _non_empty(session_id) or self._session_id
        if sid is None:
            return
        user_text = _non_empty(user) or _last_message_by_role(messages, "user")
        assistant_text = _non_empty(assistant) or _last_message_by_role(messages, "assistant")

        events: list[tuple[EventMethod, Mapping[str, object]]] = []
        if user_text is not None:
            input_params: dict[str, object] = {
                "sessionId": sid,
                "content": [{"type": "text", "text": user_text}],
            }
            structured = self._structured_content(capture_only=True)
            if structured is not None:
                input_params["structuredContent"] = structured
            events.append(("input.submitted", input_params))
        if assistant_text is not None:
            model_params: dict[str, object] = {
                "sessionId": sid,
                "outcome": {
                    "status": "succeeded",
                    "output": {"content": [{"type": "text", "text": assistant_text}]},
                },
            }
            events.append(("model.finished", model_params))
        self._emit_aclp_batch(events)

    def on_pre_compress(self, messages: Sequence[Mapping[str, object]] | None = None) -> None:
        sid = self._session_id
        if sid is None:
            return
        self._emit_aclp(
            "context.compaction.requested",
            {"sessionId": sid, "reason": "pre_compress"},
        )

    def on_session_end(self, messages: Sequence[Mapping[str, object]] | None = None) -> None:
        sid = self._session_id
        if sid is None:
            return
        self._emit_aclp("session.ended", {"sessionId": sid, "reason": "completed"})

    def on_memory_write(
        self,
        action: str,
        target: str,
        content: str,
        metadata: Mapping[str, object] | None = None,
    ) -> None:
        normalized_action = action.strip().lower()
        meta = {} if metadata is None else dict(metadata)
        graph = _non_empty(meta.get("graph")) or self._config.graph

        try:
            client = self._ensure_client()
            if normalized_action in ("remove", "delete"):
                node_id = _non_empty(meta.get("node_id"))
                if node_id is not None:
                    client.graphs.erase_node(graph, node_id)
                return

            cleaned = _non_empty(content)
            if cleaned is None:
                return

            default_category = "preference" if "user" in target.lower() else "fact"
            category = _non_empty(meta.get("category")) or default_category
            write_op: dict[str, JsonValue] = {
                "op": "write",
                "content": cleaned,
                "category": category,
            }
            session_key = _non_empty(meta.get("session_key")) or self._session_id
            if session_key is not None:
                write_op["session_key"] = session_key
            workspace = _non_empty(meta.get("workspace")) or self._workspace
            if workspace is not None:
                write_op["workspace"] = workspace
            entity_ref = _non_empty(meta.get("entity_ref"))
            if entity_ref is not None:
                write_op["entity_ref"] = entity_ref
            idempotency_key = _non_empty(meta.get("idempotency_key"))

            client.graphs.apply(
                graph,
                [write_op],
                idempotency_key=idempotency_key,
                session_key=session_key,
            )
        except Exception as err:
            _LOGGER.warning("superaligned on_memory_write failed: %s", err)

    def get_tool_schemas(self) -> list[dict[str, object]]:
        return [
            {
                "name": "superaligned_recall",
                "description": "Recall token-budgeted memories from the Superaligned knowledge graph.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": False,
                    "required": ["prompt"],
                    "properties": {
                        "prompt": {"type": "string", "minLength": 1},
                        "graph": {"type": "string", "minLength": 1},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 50},
                        "workspace": {"type": "string"},
                        "abstain": {"type": "boolean"},
                    },
                },
            },
            {
                "name": "superaligned_search",
                "description": "Run BM25 lexical search over nodes in a Superaligned graph.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": False,
                    "required": ["text"],
                    "properties": {
                        "text": {"type": "string", "minLength": 1},
                        "graph": {"type": "string", "minLength": 1},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 1000},
                        "as_of": {"type": "string"},
                        "revision": {"type": "integer", "minimum": 0},
                    },
                },
            },
            {
                "name": "superaligned_traverse",
                "description": "Walk edges from one or more seed node IDs in a Superaligned graph.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": False,
                    "required": ["seeds"],
                    "properties": {
                        "seeds": {
                            "type": "array",
                            "minItems": 1,
                            "items": {"type": "string", "minLength": 1},
                        },
                        "graph": {"type": "string", "minLength": 1},
                        "edge_types": {
                            "type": "array",
                            "items": {"type": "string", "minLength": 1},
                        },
                        "direction": {
                            "type": "string",
                            "enum": ["outgoing", "incoming", "both"],
                        },
                        "max_hops": {"type": "integer", "minimum": 0},
                        "max_nodes": {"type": "integer", "minimum": 1},
                    },
                },
            },
            {
                "name": "superaligned_apply",
                "description": "Apply atomic graph operations or write a durable memory fact to Superaligned.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": False,
                    "properties": {
                        "graph": {"type": "string", "minLength": 1},
                        "operations": {
                            "type": "array",
                            "minItems": 1,
                            "items": {"type": "object"},
                        },
                        "content": {"type": "string", "minLength": 1},
                        "category": {"type": "string", "minLength": 1},
                        "workspace": {"type": "string"},
                        "entity_ref": {"type": "string"},
                        "idempotency_key": {"type": "string"},
                    },
                },
            },
        ]

    def handle_tool_call(
        self,
        name: str,
        arguments: Mapping[str, object],
        **kwargs: object,
    ) -> str:
        graph = _non_empty(arguments.get("graph")) or self._config.graph
        try:
            client = self._ensure_client()
            if name == "superaligned_recall":
                prompt = _non_empty(arguments.get("prompt"))
                if prompt is None:
                    return json.dumps({"error": "superaligned_recall requires prompt"})
                result = client.graphs.recall(
                    graph,
                    prompt,
                    session_key=self._session_id,
                    limit=_optional_int(arguments.get("limit")) or self._config.recall_limit,
                    with_memories=True,
                    workspace=_non_empty(arguments.get("workspace")) or self._workspace,
                    abstain=_optional_bool(arguments.get("abstain")),
                )
                return result.model_dump_json(by_alias=True, exclude_none=True)

            if name == "superaligned_search":
                text = _non_empty(arguments.get("text"))
                if text is None:
                    return json.dumps({"error": "superaligned_search requires text"})
                search_res = client.graphs.search_lexical(
                    graph,
                    text,
                    limit=_optional_int(arguments.get("limit")),
                    as_of=_non_empty(arguments.get("as_of")),
                    revision=_optional_int(arguments.get("revision")),
                )
                return search_res.model_dump_json(by_alias=True, exclude_none=True)

            if name == "superaligned_traverse":
                raw_seeds = arguments.get("seeds")
                if not isinstance(raw_seeds, Sequence) or isinstance(raw_seeds, str | bytes):
                    return json.dumps({"error": "superaligned_traverse requires seeds"})
                seeds = [s for s in (_non_empty(item) for item in raw_seeds) if s is not None]
                if not seeds:
                    return json.dumps({"error": "superaligned_traverse requires non-empty seeds"})
                raw_edges = arguments.get("edge_types")
                edge_types: list[str] | None = None
                if isinstance(raw_edges, Sequence) and not isinstance(raw_edges, str | bytes):
                    edge_types = [
                        e for e in (_non_empty(item) for item in raw_edges) if e is not None
                    ]
                traverse_res = client.graphs.traverse(
                    graph,
                    seeds,
                    edge_types=edge_types,
                    direction=_parse_direction(arguments.get("direction")),
                    max_hops=_optional_int(arguments.get("max_hops")),
                    max_nodes=_optional_int(arguments.get("max_nodes")),
                )
                return traverse_res.model_dump_json(by_alias=True, exclude_none=True)

            if name == "superaligned_apply":
                raw_ops = arguments.get("operations")
                idempotency_key = _non_empty(arguments.get("idempotency_key"))
                if isinstance(raw_ops, Sequence) and not isinstance(raw_ops, str | bytes):
                    ops: list[Mapping[str, JsonValue]] = []
                    for entry in raw_ops:
                        if not isinstance(entry, Mapping):
                            return json.dumps(
                                {"error": "superaligned_apply operations entries must be objects"}
                            )
                        ops.append(cast(Mapping[str, JsonValue], dict(entry)))
                    if not ops:
                        return json.dumps(
                            {"error": "superaligned_apply operations must be non-empty"}
                        )
                    apply_res = client.graphs.apply(
                        graph,
                        ops,
                        idempotency_key=idempotency_key,
                        session_key=self._session_id,
                    )
                    return apply_res.model_dump_json(by_alias=True, exclude_none=True)

                content = _non_empty(arguments.get("content"))
                if content is None:
                    return json.dumps(
                        {"error": "superaligned_apply requires operations or content"}
                    )
                write_op: dict[str, JsonValue] = {
                    "op": "write",
                    "content": content,
                    "category": _non_empty(arguments.get("category")) or "fact",
                }
                if self._session_id is not None:
                    write_op["session_key"] = self._session_id
                workspace = _non_empty(arguments.get("workspace")) or self._workspace
                if workspace is not None:
                    write_op["workspace"] = workspace
                entity_ref = _non_empty(arguments.get("entity_ref"))
                if entity_ref is not None:
                    write_op["entity_ref"] = entity_ref
                apply_res = client.graphs.apply(
                    graph,
                    [write_op],
                    idempotency_key=idempotency_key,
                    session_key=self._session_id,
                )
                return apply_res.model_dump_json(by_alias=True, exclude_none=True)

            return json.dumps({"error": f"unknown tool: {name}"})
        except Exception as err:
            _LOGGER.warning("superaligned tool %s failed: %s", name, err)
            return json.dumps({"error": str(err)})

    def get_config_schema(self) -> list[dict[str, object]]:
        return config_schema()

    def shutdown(self) -> None:
        with self._lock:
            pending = list(self._pending_prefetch.values())
            self._pending_prefetch.clear()
            executor = self._executor
            self._executor = None
            client = self._client
            self._client = None
            aclp_client = self._aclp_client
            self._aclp_client = None

        for future in pending:
            future.cancel()
        if executor is not None:
            executor.shutdown(wait=False, cancel_futures=True)
        if aclp_client is not None:
            try:
                aclp_client.close()
            except Exception as err:
                _LOGGER.warning("aclp close failed: %s", err)
        if client is not None:
            try:
                client.close()
            except Exception as err:
                _LOGGER.warning("superaligned client close failed: %s", err)
