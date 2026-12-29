from __future__ import annotations

import contextlib
import json
import logging
import os
import threading
from pathlib import Path
from typing import Any

from agent.memory_provider import (
    MemoryProvider,
    RecallStatus,
    is_trivial_prompt,
    spawn_context_thread,
)
from agent.secret_scope import get_secret

from .client import Client, ConflictError, SuperalignedError, valid_url

logger = logging.getLogger(__name__)

DEFAULT_URL = "http://127.0.0.1:8787"
DEFAULT_GRAPH = "default"
PROMPT_TIMEOUT_SECONDS = 2.0
TOOL_TIMEOUT_SECONDS = 10.0
LOOKUP_MIN_RELEVANCE = 0.1
TYPES = ["fact", "preference", "decision", "principle", "procedure"]

SYSTEM_PROMPT = (
    "Superaligned is a memory you share with the user's other AI tools. Memories that fit the "
    "message are added for you. Use superaligned_recall to look for more. Use "
    "superaligned_remember when the user states something that will still matter later: a "
    "decision, a preference, how they do something. Use superaligned_correct when a memory is "
    "wrong or out of date. Never save passwords, keys or other secrets."
)


def _config_path(hermes_home: str) -> Path:
    return Path(hermes_home) / "superaligned" / "config.json"


def _load_config(hermes_home: str) -> dict[str, str]:
    try:
        stored = json.loads(_config_path(hermes_home).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        stored = {}
    if not isinstance(stored, dict):
        stored = {}
    return {
        "url": str(stored.get("url") or DEFAULT_URL),
        "graph": str(stored.get("graph") or DEFAULT_GRAPH),
    }


def _project(cwd: str) -> str:
    if not cwd:
        return ""
    for folder in (Path(cwd), *Path(cwd).parents):
        if (folder / ".git").exists():
            return folder.name
    return ""


def _text(args: dict[str, Any], key: str) -> str:
    return str(args.get(key) or "").strip()


class SuperalignedMemoryProvider(MemoryProvider):
    def __init__(self) -> None:
        self._home = ""
        self._session_id = ""
        self._project = ""
        self._primary = True
        self._recall_client: Client | None = None
        self._tool_client: Client | None = None
        self._lock = threading.Lock()
        self._status: RecallStatus | None = None

    @property
    def name(self) -> str:
        return "superaligned"

    def is_available(self) -> bool:
        try:
            valid_url(_load_config(self._home or os.environ.get("HERMES_HOME", ""))["url"])
        except ValueError:
            return False
        return True

    def unavailable_reason(self) -> str:
        return "The Superaligned url is not valid. Run `hermes memory setup` to fix it."

    def initialize(self, session_id: str, **kwargs: Any) -> None:
        self._home = str(kwargs.get("hermes_home") or "")
        self._session_id = session_id
        self._project = _project(str(kwargs.get("cwd") or ""))
        self._primary = str(kwargs.get("agent_context") or "primary") == "primary"
        config = _load_config(self._home)
        token = get_secret("SUPERALIGNED_TOKEN") or ""
        self._recall_client = Client(config["url"], config["graph"], token, PROMPT_TIMEOUT_SECONDS)
        self._tool_client = Client(config["url"], config["graph"], token, TOOL_TIMEOUT_SECONDS)
        self._set_status(None)

    def system_prompt_block(self) -> str:
        return SYSTEM_PROMPT

    def _set_status(self, status: RecallStatus | None) -> None:
        with self._lock:
            self._status = status

    def recall_status(self) -> RecallStatus | None:
        with self._lock:
            return self._status

    def prefetch(self, query: str, *, session_id: str = "") -> str:
        self._set_status(None)
        if self._recall_client is None or is_trivial_prompt(query):
            return ""
        found: list[dict[str, Any]] = []

        def look() -> None:
            try:
                found.append(
                    self._recall_client.recall(
                        query.strip(), self._project, session_id or self._session_id
                    )
                )
            except SuperalignedError as error:
                logger.debug("recall skipped: %s", error)

        thread = spawn_context_thread(look, name="superaligned-recall")
        thread.start()
        thread.join(PROMPT_TIMEOUT_SECONDS)
        if not found or not found[0].get("memories"):
            return ""
        self._set_status(
            RecallStatus(provider_label="Superaligned", count=len(found[0]["memories"]))
        )
        return str(found[0].get("context") or "")

    def sync_turn(
        self, user_content: str, assistant_content: str, *, session_id: str = "", **kwargs: Any
    ) -> None:
        return None

    def on_session_switch(self, new_session_id: str, **kwargs: Any) -> None:
        self._session_id = new_session_id
        self._set_status(None)

    def shutdown(self) -> None:
        self._set_status(None)

    def get_tool_schemas(self) -> list[dict[str, Any]]:
        return [
            {
                "name": "superaligned_recall",
                "description": "Look up what is already known: decisions, preferences, facts and how things are done.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "question": {"type": "string", "description": "What you want to know."}
                    },
                    "required": ["question"],
                },
            },
            {
                "name": "superaligned_remember",
                "description": "Save one thing that will still matter in later conversations. The user's other AI tools will see it too.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "content": {
                            "type": "string",
                            "description": "One clear sentence that makes sense on its own.",
                        },
                        "type": {"type": "string", "enum": TYPES, "default": "fact"},
                        "this_project_only": {
                            "type": "boolean",
                            "description": "True if it matters only in the current repository.",
                            "default": False,
                        },
                    },
                    "required": ["content"],
                },
            },
            {
                "name": "superaligned_correct",
                "description": "Replace a memory that is wrong or out of date. The old one stays in the history.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "description": "The id shown with the memory, for example mem-48f14c55.",
                        },
                        "content": {"type": "string", "description": "What is true now."},
                        "this_project_only": {
                            "type": "boolean",
                            "description": "True if it matters only in the current repository.",
                            "default": False,
                        },
                    },
                    "required": ["id", "content"],
                },
            },
        ]

    def handle_tool_call(self, tool_name: str, args: dict[str, Any], **kwargs: Any) -> str:
        try:
            return json.dumps(self._run(tool_name, args))
        except SuperalignedError as error:
            return json.dumps({"error": str(error)})

    def _run(self, tool_name: str, args: dict[str, Any]) -> dict[str, Any]:
        if self._tool_client is None:
            return {"error": "Superaligned is not set up yet"}
        if tool_name == "superaligned_recall":
            question = _text(args, "question")
            if not question:
                return {"error": "question is required"}
            answer = self._tool_client.recall(
                question, self._project, self._session_id, LOOKUP_MIN_RELEVANCE
            )
            return {"memories": answer.get("memories") or []}
        if tool_name not in ("superaligned_remember", "superaligned_correct"):
            return {"error": f"unknown tool {tool_name}"}
        if not self._primary:
            return {"error": "memories are not saved from background runs"}
        content = _text(args, "content")
        if not content:
            return {"error": "content is required"}
        write: dict[str, Any] = {"op": "write", "content": content, "origin": "explicit"}
        if args.get("this_project_only") is True:
            if not self._project:
                return {"error": "this conversation is not in a repository"}
            write["workspace"] = self._project
        if tool_name == "superaligned_remember":
            kind = _text(args, "type") or "fact"
            if kind not in TYPES:
                return {"error": f"type must be one of {', '.join(TYPES)}"}
            write |= {"category": kind, "condition": "if_absent_by_hash"}
            operations = [write]
        else:
            old = _text(args, "id")
            if not old:
                return {"error": "id is required"}
            write |= {
                "ref_id": "c1",
                "category": "correction",
                "status": "active",
                "supersedes": [old],
                "supersession_cause": "correction",
                "retraction_reason": "corrected by newer memory",
            }
            operations = [write, {"op": "add_edge", "type": "corrects", "from": "c1", "to": old}]
        result = self._apply(operations)
        kept = result.get("kept_id")
        if tool_name == "superaligned_correct" and kept and kept != old:
            with contextlib.suppress(ConflictError):
                self._apply([{"op": "retract", "target_id": old, "cause": "correction"}])
        return {"result": result.get("kind"), "id": result.get("id") or kept}

    def _apply(self, operations: list[dict[str, Any]]) -> dict[str, Any]:
        answer = self._tool_client.apply(operations, self._session_id)
        return (answer.get("results") or [{}])[0]

    def get_config_schema(self) -> list[dict[str, Any]]:
        return [
            {
                "key": "url",
                "description": "Where Superaligned runs",
                "default": DEFAULT_URL,
                "required": True,
            },
            {
                "key": "graph",
                "description": "Which memory to use. Give a profile its own graph to keep it separate",
                "default": DEFAULT_GRAPH,
                "required": True,
            },
            {
                "key": "token",
                "description": "Access token, needed only for Personal Cloud or a protected server",
                "secret": True,
                "required": False,
                "env_var": "SUPERALIGNED_TOKEN",
            },
        ]

    def save_config(self, values: dict[str, Any], hermes_home: str) -> None:
        config = _load_config(hermes_home)
        if values.get("url"):
            config["url"] = valid_url(str(values["url"]))
        if values.get("graph"):
            config["graph"] = str(values["graph"]).strip()
        path = _config_path(hermes_home)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")


def register(ctx: Any) -> None:
    ctx.register_memory_provider(SuperalignedMemoryProvider())
