from __future__ import annotations

import importlib
import inspect
import json
import re
from collections.abc import Awaitable, Callable, Mapping, Sequence
from dataclasses import dataclass
from typing import Protocol, cast

from ._client_async import AsyncClient
from ._client_sync import Client
from ._models import RecallResult

__all__ = [
    "CONTEXT_RESULT_SCHEMA",
    "DEFAULT_MAX_BYTES",
    "DEFAULT_MAX_ITEMS",
    "AclpMemoryConfig",
    "CapturedTurn",
    "FlushEvent",
    "build_context_items",
    "extract_model_reply",
    "extract_prompt",
    "extract_workspace",
    "is_filler_prompt",
    "make_aclp_callbacks",
    "recall_for_input",
    "recall_for_input_async",
    "summarize_tool_finished",
]

DEFAULT_MAX_ITEMS = 8
DEFAULT_MAX_BYTES = 8192

_WORD_SPLIT = re.compile(r"[^a-z0-9]+")

_FILLER_WORDS = frozenset(
    {
        "again",
        "alright",
        "and",
        "anything",
        "carry",
        "continue",
        "doing",
        "done",
        "else",
        "going",
        "good",
        "great",
        "just",
        "keep",
        "next",
        "now",
        "okay",
        "please",
        "proceed",
        "right",
        "same",
        "still",
        "sure",
        "thank",
        "thanks",
        "that",
        "the",
        "then",
        "this",
        "what",
        "whatever",
        "with",
        "yeah",
        "yes",
        "you",
        "your",
    }
)

_MUTATING_TOOLS = frozenset(
    {
        "write",
        "edit",
        "multiedit",
        "bash",
        "apply_patch",
        "exec_command",
        "patch",
        "shell",
        "exec",
        "process",
        "message",
        "browser",
        "memory_write",
        "memory_set",
        "canvas",
        "cron",
        "nodes",
        "gateway",
        "sessions_send",
        "sessions_spawn",
        "run_shell_command",
        "write_file",
        "replace",
        "run_command",
        "write_code",
        "write_to_file",
        "replace_file_content",
        "multi_replace_file_content",
        "send_command_input",
        "execute_command",
        "replace_in_file",
        "run_commands",
        "apply_diff",
        "insert_content",
        "search_and_replace",
        "fs_write",
        "execute_bash",
        "str_replace",
        "str_replace_editor",
        "file_editor",
        "terminal",
        "execute_ipython_cell",
        "execute_code",
        "create_new_file",
        "edit_existing_file",
        "single_find_and_replace",
        "multi_edit",
        "run_terminal_command",
        "run_terminal_cmd",
        "str-replace-editor",
        "save-file",
        "remove-files",
        "launch-process",
        "write-process",
        "notebookedit",
        "strreplace",
        "delete",
        "delete_file",
        "edit_file",
        "create_file",
        "create",
        "execute",
        "applypatch",
        "shell_command",
        "local_shell",
        "write_stdin",
        "replace_string_in_file",
        "insert_edit_into_file",
        "run_in_terminal",
        "powershell",
        "developer__text_editor",
        "developer__shell",
        "text_editor",
    }
)

_SUMMARY_KEYS = (
    "file_path",
    "filePath",
    "path",
    "command",
    "description",
    "pattern",
    "action",
    "url",
    "channel",
    "cmd",
    "command_line",
    "CommandLine",
    "TargetFile",
    "filepath",
    "file_paths",
)
_PATH_KEYS = frozenset({"path", "file_path", "filePath", "file_paths"})

CONTEXT_RESULT_SCHEMA: dict[str, object] = {
    "type": "object",
    "properties": {
        "context": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "minLength": 1},
                    "content": {"type": "string"},
                },
                "required": ["content"],
                "additionalProperties": False,
            },
        }
    },
    "required": ["context"],
    "additionalProperties": False,
}


@dataclass(frozen=True, slots=True)
class AclpMemoryConfig:
    graph: str | None = None
    limit: int | None = None
    max_items: int = DEFAULT_MAX_ITEMS
    max_bytes: int = DEFAULT_MAX_BYTES
    abstain: bool = True
    skip_filler: bool = True


@dataclass(frozen=True, slots=True)
class CapturedTurn:
    session_id: str
    role: str
    content: str
    event: str
    workspace: str | None = None


@dataclass(frozen=True, slots=True)
class FlushEvent:
    session_id: str
    reason: str


class _AclpModule(Protocol):
    def ResultSchema(self, schema: Mapping[str, object]) -> object: ...
    def Callback(
        self,
        *,
        handle: Callable[[Mapping[str, object], object], object],
        result: object = None,
    ) -> object: ...


def _text_blocks(blocks: object) -> str:
    if not isinstance(blocks, Sequence) or isinstance(blocks, str | bytes):
        return ""
    parts: list[str] = []
    for block in cast(Sequence[object], blocks):
        if isinstance(block, Mapping):
            mapped = cast(Mapping[str, object], block)
            if mapped.get("type") == "text":
                text = mapped.get("text")
                if isinstance(text, str):
                    parts.append(text)
    return "\n".join(parts)


def extract_prompt(params: Mapping[str, object]) -> str:
    return _text_blocks(params.get("content"))


def extract_workspace(structured: object) -> str | None:
    if not isinstance(structured, Mapping):
        return None
    mapped = cast(Mapping[str, object], structured)
    repo = mapped.get("repo")
    if isinstance(repo, str) and repo.strip():
        return repo.strip()
    cwd = mapped.get("cwd")
    if isinstance(cwd, str) and cwd.strip():
        parts = [part for part in cwd.strip().split("/") if part]
        if parts:
            return parts[-1]
    return None


def is_filler_prompt(prompt: str) -> bool:
    trimmed = prompt.strip()
    if not trimmed or trimmed.startswith("<task-notification"):
        return True
    informative = 0
    for word in _WORD_SPLIT.split(trimmed.lower()):
        if len(word) >= 3 and word not in _FILLER_WORDS:
            informative += 1
            if informative >= 2:
                return False
    return True


def summarize_tool_finished(params: Mapping[str, object]) -> str | None:
    call_raw = params.get("call")
    outcome_raw = params.get("outcome")
    if not isinstance(call_raw, Mapping) or not isinstance(outcome_raw, Mapping):
        return None
    call = cast(Mapping[str, object], call_raw)
    outcome = cast(Mapping[str, object], outcome_raw)
    name = call.get("name")
    if not isinstance(name, str) or name.strip().lower() not in _MUTATING_TOOLS:
        return None
    raw_status = outcome.get("status")
    if raw_status == "denied":
        return None
    status_map = {
        "succeeded": "success",
        "failed": "failure",
        "cancelled": "cancelled",
        "unknown": None,
    }
    if not isinstance(raw_status, str) or raw_status not in status_map:
        return None
    status = status_map[raw_status]
    lines = [f"tool: {name}"]
    args_raw = call.get("arguments")
    if isinstance(args_raw, Mapping):
        args = cast(Mapping[str, object], args_raw)
        for key in _SUMMARY_KEYS:
            value = args.get(key)
            if isinstance(value, str) and value:
                lines.append(f"{key}: {value}")
            elif (
                key in _PATH_KEYS
                and isinstance(value, Sequence)
                and not isinstance(value, str | bytes)
            ):
                for entry in list(cast(Sequence[object], value))[:32]:
                    if isinstance(entry, str) and entry:
                        lines.append(f"{key}: {entry}")
    if status is not None:
        lines.append(f"status: {status}")
    return "\n".join(lines)


def extract_model_reply(params: Mapping[str, object]) -> str | None:
    outcome_raw = params.get("outcome")
    if not isinstance(outcome_raw, Mapping):
        return None
    outcome = cast(Mapping[str, object], outcome_raw)
    if outcome.get("status") != "succeeded":
        return None
    output_raw = outcome.get("output")
    if not isinstance(output_raw, Mapping):
        return None
    output = cast(Mapping[str, object], output_raw)
    calls = output.get("calls")
    if (
        isinstance(calls, Sequence)
        and not isinstance(calls, str | bytes)
        and len(cast(Sequence[object], calls)) > 0
    ):
        return None
    text = _text_blocks(output.get("content")).strip()
    return text or None


def build_context_items(
    items: Sequence[Mapping[str, str]],
    *,
    max_items: int = DEFAULT_MAX_ITEMS,
    max_bytes: int = DEFAULT_MAX_BYTES,
) -> list[dict[str, str]]:
    kept: list[dict[str, str]] = []
    used_bytes = 2
    for raw in items:
        if len(kept) >= max_items:
            break
        content = raw.get("content", "")
        item_id = raw.get("id")
        item: dict[str, str] = {"content": content}
        if item_id:
            item = {"id": item_id, "content": content}
        encoded = len(json.dumps(item, separators=(",", ":")).encode("utf-8"))
        extra = 1 if kept else 0
        if used_bytes + encoded + extra > max_bytes:
            break
        used_bytes += encoded + extra
        kept.append(item)
    return kept


def _pack_recall(result: RecallResult, cfg: AclpMemoryConfig) -> dict[str, list[dict[str, str]]]:
    raw_items: list[dict[str, str]]
    if result.memories is not None:
        raw_items = [
            {"id": memory.id, "content": memory.content}
            if memory.id
            else {"content": memory.content}
            for memory in result.memories
        ]
    elif result.context.strip():
        raw_items = [{"content": result.context}]
    else:
        raw_items = []
    return {
        "context": build_context_items(
            raw_items,
            max_items=cfg.max_items,
            max_bytes=cfg.max_bytes,
        )
    }


def _recall_inputs(
    params: Mapping[str, object], cfg: AclpMemoryConfig
) -> tuple[str, str | None, str | None, int] | None:
    prompt = extract_prompt(params)
    if not prompt.strip() or (cfg.skip_filler and is_filler_prompt(prompt)):
        return None
    session_raw = params.get("sessionId")
    session_key = session_raw if isinstance(session_raw, str) and session_raw else None
    workspace = extract_workspace(params.get("structuredContent"))
    limit = cfg.limit if cfg.limit is not None else cfg.max_items
    return prompt, session_key, workspace, limit


def recall_for_input(
    client: Client,
    params: Mapping[str, object],
    config: AclpMemoryConfig | None = None,
) -> dict[str, list[dict[str, str]]]:
    cfg = config if config is not None else AclpMemoryConfig()
    prepared = _recall_inputs(params, cfg)
    if prepared is None:
        return {"context": []}
    prompt, session_key, workspace, limit = prepared
    if cfg.graph is not None:
        result = client.graphs.recall(
            cfg.graph,
            prompt,
            session_key=session_key,
            limit=limit,
            with_memories=True,
            workspace=workspace,
            abstain=cfg.abstain,
        )
    else:
        result = client.recalls.run(
            prompt,
            session_key=session_key,
            limit=limit,
            with_memories=True,
            workspace=workspace,
            abstain=cfg.abstain,
        )
    return _pack_recall(result, cfg)


async def recall_for_input_async(
    client: AsyncClient,
    params: Mapping[str, object],
    config: AclpMemoryConfig | None = None,
) -> dict[str, list[dict[str, str]]]:
    cfg = config if config is not None else AclpMemoryConfig()
    prepared = _recall_inputs(params, cfg)
    if prepared is None:
        return {"context": []}
    prompt, session_key, workspace, limit = prepared
    if cfg.graph is not None:
        result = await client.graphs.recall(
            cfg.graph,
            prompt,
            session_key=session_key,
            limit=limit,
            with_memories=True,
            workspace=workspace,
            abstain=cfg.abstain,
        )
    else:
        result = await client.recalls.run(
            prompt,
            session_key=session_key,
            limit=limit,
            with_memories=True,
            workspace=workspace,
            abstain=cfg.abstain,
        )
    return _pack_recall(result, cfg)


async def _maybe_await(value: object) -> None:
    if inspect.isawaitable(value):
        await cast(Awaitable[object], value)


def make_aclp_callbacks(
    client: AsyncClient,
    config: AclpMemoryConfig | None = None,
    *,
    on_capture: Callable[[CapturedTurn, object], object] | None = None,
    on_flush: Callable[[FlushEvent, object], object] | None = None,
) -> dict[str, object]:
    try:
        aclp_mod = cast(_AclpModule, importlib.import_module("aclp"))
    except ImportError as err:
        raise ImportError(
            "superaligned-aclp is required for make_aclp_callbacks; install superaligned-aclp"
        ) from err

    cfg = config if config is not None else AclpMemoryConfig()
    result_schema = aclp_mod.ResultSchema(CONTEXT_RESULT_SCHEMA)

    async def handle_input(
        params: Mapping[str, object], ctx: object
    ) -> dict[str, list[dict[str, str]]]:
        prompt = extract_prompt(params)
        if on_capture is not None and prompt.strip():
            session_raw = params.get("sessionId")
            session_id = session_raw if isinstance(session_raw, str) else ""
            turn = CapturedTurn(
                session_id=session_id,
                role="user",
                content=prompt,
                event="input.submitted",
                workspace=extract_workspace(params.get("structuredContent")),
            )
            await _maybe_await(on_capture(turn, ctx))
        return await recall_for_input_async(client, params, cfg)

    callbacks: dict[str, object] = {
        "input.submitted": aclp_mod.Callback(handle=handle_input, result=result_schema),
    }

    if on_capture is not None:
        capture = on_capture

        async def handle_tool(params: Mapping[str, object], ctx: object) -> None:
            summary = summarize_tool_finished(params)
            if summary is not None:
                session_raw = params.get("sessionId")
                session_id = session_raw if isinstance(session_raw, str) else ""
                turn = CapturedTurn(
                    session_id=session_id,
                    role="assistant",
                    content=summary,
                    event="tool.finished",
                )
                await _maybe_await(capture(turn, ctx))

        async def handle_model(params: Mapping[str, object], ctx: object) -> None:
            text = extract_model_reply(params)
            if text is not None:
                session_raw = params.get("sessionId")
                session_id = session_raw if isinstance(session_raw, str) else ""
                turn = CapturedTurn(
                    session_id=session_id,
                    role="assistant",
                    content=text,
                    event="model.finished",
                )
                await _maybe_await(capture(turn, ctx))

        callbacks["tool.finished"] = aclp_mod.Callback(handle=handle_tool)
        callbacks["model.finished"] = aclp_mod.Callback(handle=handle_model)

    if on_flush is not None:
        flush = on_flush

        async def handle_session_ended(params: Mapping[str, object], ctx: object) -> None:
            session_raw = params.get("sessionId")
            session_id = session_raw if isinstance(session_raw, str) else ""
            await _maybe_await(
                flush(FlushEvent(session_id=session_id, reason="session.ended"), ctx)
            )

        async def handle_compaction(params: Mapping[str, object], ctx: object) -> None:
            session_raw = params.get("sessionId")
            session_id = session_raw if isinstance(session_raw, str) else ""
            await _maybe_await(
                flush(
                    FlushEvent(session_id=session_id, reason="context.compaction.requested"),
                    ctx,
                )
            )

        callbacks["session.ended"] = aclp_mod.Callback(handle=handle_session_ended)
        callbacks["context.compaction.requested"] = aclp_mod.Callback(handle=handle_compaction)

    return callbacks
