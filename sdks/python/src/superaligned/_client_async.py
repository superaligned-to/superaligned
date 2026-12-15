from __future__ import annotations

from collections.abc import Mapping, Sequence
from types import TracebackType
from typing import Literal, TypeVar

import httpx
from pydantic import JsonValue

from ._core import (
    DEFAULT_TIMEOUT,
    Call,
    Settings,
    build_call,
    decode,
    make_request,
    settings,
    valid_timeout,
)
from ._errors import ConfigError, InvalidRequestError
from ._graphs_async import AsyncGraphs
from ._models import Health, RecallResult
from ._models_graphs import (
    ApplyBatchResponse,
    EdgeList,
    GraphEdgeRecord,
    GraphNodeRecord,
    GraphSearchResponse,
    GraphSeedWeighted,
    GraphTraverseResponse,
    NodeErased,
    NodeList,
)
from ._requests import RecallRequest, body
from ._transport_async import AsyncTransport, HttpxAsyncTransport

T = TypeVar("T")

_DEFAULT_GRAPH = "default"
_DEFAULT_CORRECTION_REASON = "corrected by newer memory"


def _set_if_present(dst: dict[str, JsonValue], entries: Mapping[str, JsonValue | None]) -> None:
    for key, value in entries.items():
        if value is not None:
            dst[key] = value


def _build_remember_ops(
    content: str,
    memory_type: str,
    *,
    about: str | None,
    workspace: str | None,
    subject: str | None,
    tags: Sequence[str] | None,
    attrs: Mapping[str, JsonValue] | None,
    confidence: float | None,
    valid_at: str | None,
    observed_at: str | None,
    session_key: str | None,
    document_ref: str | None,
    chunk_hash: str | None,
    origin: str | None,
    status: str | None,
    scope: str | None,
    sources: Sequence[Mapping[str, JsonValue]] | None,
    links: Sequence[Mapping[str, JsonValue]] | None,
    relations: Sequence[Mapping[str, str]] | None,
    derived_from: Sequence[str] | None,
    supersedes: Sequence[str] | None,
    if_absent: bool,
    supersede_by_key: bool,
) -> list[dict[str, JsonValue]]:
    if if_absent and supersede_by_key:
        raise InvalidRequestError(
            "supersede_by_key cannot be combined with if_absent",
            request_sent=False,
        )
    rels = list(relations) if relations is not None else []
    op: dict[str, JsonValue] = {"op": "write", "content": content, "category": memory_type}
    if rels:
        op["ref_id"] = "m1"
    _set_if_present(
        op,
        {
            "entity_ref": about,
            "workspace": workspace,
            "subject": subject,
            "tags": None if tags is None else list(tags),
            "structured_attributes": None if attrs is None else dict(attrs),
            "confidence": confidence,
            "valid_at": valid_at,
            "observed_at": observed_at,
            "session_key": session_key,
            "document_ref": document_ref,
            "chunk_hash": chunk_hash,
            "origin": origin,
            "status": status,
            "scope": scope,
            "sources": None if sources is None else [dict(item) for item in sources],
            "links": None if links is None else [dict(item) for item in links],
            "derived_from": None if derived_from is None else list(derived_from),
            "supersedes": None if supersedes is None else list(supersedes),
            "condition": (
                "supersede_by_key"
                if supersede_by_key
                else "if_absent_by_hash"
                if if_absent
                else None
            ),
        },
    )
    operations: list[dict[str, JsonValue]] = [op]
    for rel in rels:
        operations.append(
            {"op": "add_edge", "type": rel["type"], "from": "m1", "to": rel["target"]}
        )
    return operations


def _build_update_ops(
    node_id: str,
    *,
    attrs: Mapping[str, JsonValue] | None,
    links: Sequence[Mapping[str, JsonValue]] | None,
    status: str | None,
    origin: str | None,
    corroborate_session: str | None,
    confirm: bool,
    node_type: str | None,
    properties: Mapping[str, JsonValue] | None,
    valid_at: str | None,
    invalid_at: str | None,
) -> list[dict[str, JsonValue]]:
    has_entity = any(x is not None for x in (node_type, properties, valid_at, invalid_at))
    has_lifecycle = confirm or any(x is not None for x in (status, origin, corroborate_session))
    has_memory = attrs is not None or links is not None or has_lifecycle
    if has_entity and has_memory:
        raise InvalidRequestError(
            "cannot combine entity replacement (type/properties) with memory updates",
            request_sent=False,
        )
    if has_entity:
        if node_type is None:
            raise InvalidRequestError(
                "type is required when replacing entity properties",
                request_sent=False,
            )
        entity_op: dict[str, JsonValue] = {"op": "set_node", "id": node_id, "type": node_type}
        _set_if_present(
            entity_op,
            {
                "properties": None if properties is None else dict(properties),
                "valid_at": valid_at,
                "invalid_at": invalid_at,
            },
        )
        return [entity_op]
    operations: list[dict[str, JsonValue]] = []
    if attrs is not None:
        operations.append({"op": "update_attributes", "target_id": node_id, "patch": dict(attrs)})
    if links is not None:
        operations.append(
            {"op": "add_links", "target_id": node_id, "links": [dict(item) for item in links]}
        )
    if has_lifecycle:
        lc: dict[str, JsonValue] = {"op": "update_lifecycle", "target_id": node_id}
        _set_if_present(
            lc,
            {
                "status": status,
                "origin": origin,
                "corroborate_session": corroborate_session,
                "confirm": True if confirm else None,
            },
        )
        operations.append(lc)
    if not operations:
        raise InvalidRequestError(
            "update requires at least one of attrs, links, status, origin, confirm, "
            "corroborate_session, or properties",
            request_sent=False,
        )
    return operations


class AsyncClient:
    def __init__(
        self,
        base_url: str,
        *,
        bearer: str | None = None,
        on_behalf_of: str | None = None,
        graph: str | None = None,
        timeout: float = DEFAULT_TIMEOUT,
        httpx_transport: httpx.AsyncBaseTransport | None = None,
    ) -> None:
        self._cfg = settings(base_url, bearer, timeout, on_behalf_of=on_behalf_of, graph=graph)
        self._transport: AsyncTransport = HttpxAsyncTransport(httpx_transport)
        self.graphs = AsyncGraphs(self)

    def _resolve_graph(self, graph: str | None) -> str:
        if graph is not None:
            return graph
        return self._cfg.graph or _DEFAULT_GRAPH

    def with_graph(self, graph: str) -> AsyncClient:
        if not graph.strip():
            raise ConfigError("graph must not be empty")
        clone = object.__new__(AsyncClient)
        clone._cfg = Settings(
            self._cfg.base_url,
            self._cfg.bearer,
            self._cfg.on_behalf_of,
            self._cfg.timeout,
            graph,
        )
        clone._transport = self._transport
        clone.graphs = AsyncGraphs(clone)
        return clone

    async def health(
        self,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> Health:
        call = build_call(
            "GET", "/v1/health", Health.model_validate_json, on_behalf_of=on_behalf_of
        )
        return await self.call(call, timeout=timeout)

    async def recall(
        self,
        prompt: str,
        *,
        graph: str | None = None,
        session_key: str | None = None,
        as_of: str | None = None,
        limit: int | None = None,
        budget_tokens: int | None = None,
        max_hops: int | None = None,
        beam_width: int | None = None,
        max_nodes: int | None = None,
        min_score: float | None = None,
        hop_decay: float | None = None,
        mmr_lambda: float | None = None,
        min_relevance: float | None = None,
        trace: bool | None = None,
        include_derived: bool | None = None,
        include_archived: bool | None = None,
        include_candidates: bool | None = None,
        include_source: bool | None = None,
        include_context: bool | None = None,
        include_playbooks: bool | None = None,
        with_memories: bool | None = None,
        workspace: str | None = None,
        strict_workspace: bool | None = None,
        principal: str | None = None,
        agent: str | None = None,
        channels: Sequence[str] | None = None,
        context_tags: Mapping[str, str] | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> RecallResult:
        target = graph if graph is not None else self._cfg.graph
        if target is not None:
            return await self.graphs.recall(
                target,
                prompt,
                session_key=session_key,
                as_of=as_of,
                limit=limit,
                budget_tokens=budget_tokens,
                max_hops=max_hops,
                beam_width=beam_width,
                max_nodes=max_nodes,
                min_score=min_score,
                hop_decay=hop_decay,
                mmr_lambda=mmr_lambda,
                min_relevance=min_relevance,
                trace=trace,
                include_derived=include_derived,
                include_archived=include_archived,
                include_candidates=include_candidates,
                include_source=include_source,
                include_context=include_context,
                include_playbooks=include_playbooks,
                with_memories=with_memories,
                workspace=workspace,
                strict_workspace=strict_workspace,
                principal=principal,
                agent=agent,
                channels=channels,
                context_tags=context_tags,
                timeout=timeout,
                on_behalf_of=on_behalf_of,
            )
        payload = body(
            RecallRequest,
            prompt=prompt,
            session_key=session_key,
            as_of=as_of,
            limit=limit,
            budget_tokens=budget_tokens,
            max_hops=max_hops,
            beam_width=beam_width,
            max_nodes=max_nodes,
            min_score=min_score,
            hop_decay=hop_decay,
            mmr_lambda=mmr_lambda,
            min_relevance=min_relevance,
            trace=trace,
            include_derived=include_derived,
            include_archived=include_archived,
            include_candidates=include_candidates,
            include_source=include_source,
            include_context=include_context,
            include_playbooks=include_playbooks,
            with_memories=with_memories,
            workspace=workspace,
            strict_workspace=strict_workspace,
            principal=principal,
            agent=agent,
            channels=None if channels is None else list(channels),
            context_tags=None if context_tags is None else dict(context_tags),
        )
        call = build_call(
            "POST",
            "/v1/recalls",
            RecallResult.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self.call(call, timeout=timeout)

    async def remember(
        self,
        content: str,
        *,
        type: str = "fact",
        graph: str | None = None,
        about: str | None = None,
        workspace: str | None = None,
        subject: str | None = None,
        tags: Sequence[str] | None = None,
        attrs: Mapping[str, JsonValue] | None = None,
        confidence: float | None = None,
        valid_at: str | None = None,
        observed_at: str | None = None,
        session_key: str | None = None,
        document_ref: str | None = None,
        chunk_hash: str | None = None,
        origin: Literal["explicit", "inferred"] | None = None,
        status: Literal["active", "candidate", "dormant"] | None = None,
        scope: Literal["user", "workspace", "org"] | None = None,
        sources: Sequence[Mapping[str, JsonValue]] | None = None,
        links: Sequence[Mapping[str, JsonValue]] | None = None,
        relations: Sequence[Mapping[str, str]] | None = None,
        derived_from: Sequence[str] | None = None,
        supersedes: Sequence[str] | None = None,
        if_absent: bool = False,
        supersede_by_key: bool = False,
        idempotency_key: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        operations = _build_remember_ops(
            content,
            type,
            about=about,
            workspace=workspace,
            subject=subject,
            tags=tags,
            attrs=attrs,
            confidence=confidence,
            valid_at=valid_at,
            observed_at=observed_at,
            session_key=session_key,
            document_ref=document_ref,
            chunk_hash=chunk_hash,
            origin=origin,
            status=status,
            scope=scope,
            sources=sources,
            links=links,
            relations=relations,
            derived_from=derived_from,
            supersedes=supersedes,
            if_absent=if_absent,
            supersede_by_key=supersede_by_key,
        )
        return await self.graphs.apply(
            self._resolve_graph(graph),
            operations,
            idempotency_key=idempotency_key,
            session_key=session_key,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def search(
        self,
        query: str,
        *,
        graph: str | None = None,
        as_of: str | None = None,
        revision: int | None = None,
        limit: int | None = None,
        offset: int | None = None,
        timeout_ms: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphSearchResponse:
        return await self.graphs.search_lexical(
            self._resolve_graph(graph),
            query,
            as_of=as_of,
            revision=revision,
            limit=limit,
            offset=offset,
            timeout_ms=timeout_ms,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def get(
        self,
        node_id: str,
        *,
        graph: str | None = None,
        revision: int | None = None,
        as_of: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphNodeRecord:
        return await self.graphs.get_node(
            self._resolve_graph(graph),
            node_id,
            revision=revision,
            as_of=as_of,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def get_edge(
        self,
        edge_id: str,
        *,
        graph: str | None = None,
        revision: int | None = None,
        as_of: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphEdgeRecord:
        return await self.graphs.get_edge(
            self._resolve_graph(graph),
            edge_id,
            revision=revision,
            as_of=as_of,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def list(
        self,
        *,
        type: str | None = None,
        about: str | None = None,
        workspace: str | None = None,
        where: Mapping[str, JsonValue] | None = None,
        order_by: str | None = None,
        order: Literal["asc", "desc"] | None = None,
        as_of: str | None = None,
        revision: int | None = None,
        limit: int | None = None,
        offset: int | None = None,
        timeout_ms: int | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> NodeList:
        merged_where: dict[str, JsonValue] = {} if where is None else dict(where)
        if about is not None:
            merged_where["entityRef"] = about
        if workspace is not None:
            merged_where["workspace"] = workspace
        return await self.graphs.query(
            self._resolve_graph(graph),
            node_type=type,
            where=merged_where or None,
            order_by=order_by,
            order=order,
            as_of=as_of,
            revision=revision,
            limit=limit,
            offset=offset,
            timeout_ms=timeout_ms,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def list_edges(
        self,
        *,
        type: str | None = None,
        from_node: str | None = None,
        to_node: str | None = None,
        revision: int | None = None,
        as_of: str | None = None,
        limit: int | None = None,
        offset: int | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> EdgeList:
        return await self.graphs.list_edges(
            self._resolve_graph(graph),
            edge_type=type,
            from_node=from_node,
            to_node=to_node,
            revision=revision,
            as_of=as_of,
            limit=limit,
            offset=offset,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def update(
        self,
        node_id: str,
        *,
        attrs: Mapping[str, JsonValue] | None = None,
        links: Sequence[Mapping[str, JsonValue]] | None = None,
        status: Literal["active", "candidate", "dormant"] | None = None,
        origin: Literal["explicit", "inferred"] | None = None,
        corroborate_session: str | None = None,
        confirm: bool = False,
        type: str | None = None,
        properties: Mapping[str, JsonValue] | None = None,
        valid_at: str | None = None,
        invalid_at: str | None = None,
        idempotency_key: str | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        operations = _build_update_ops(
            node_id,
            attrs=attrs,
            links=links,
            status=status,
            origin=origin,
            corroborate_session=corroborate_session,
            confirm=confirm,
            node_type=type,
            properties=properties,
            valid_at=valid_at,
            invalid_at=invalid_at,
        )
        return await self.graphs.apply(
            self._resolve_graph(graph),
            operations,
            idempotency_key=idempotency_key,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def correct(
        self,
        node_id: str,
        content: str,
        *,
        type: str = "correction",
        about: str | None = None,
        workspace: str | None = None,
        scope: Literal["user", "workspace", "org"] | None = None,
        tags: Sequence[str] | None = None,
        attrs: Mapping[str, JsonValue] | None = None,
        reason: str | None = None,
        keep_old: bool = False,
        session_key: str | None = None,
        idempotency_key: str | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        write_op: dict[str, JsonValue] = {
            "op": "write",
            "ref_id": "c1",
            "content": content,
            "category": type,
            "origin": "explicit",
            "status": "active",
        }
        if about is not None:
            write_op["entity_ref"] = about
        if workspace is not None:
            write_op["workspace"] = workspace
        if scope is not None:
            write_op["scope"] = scope
        if session_key is not None:
            write_op["session_key"] = session_key
        if attrs is not None:
            write_op["structured_attributes"] = dict(attrs)
        if tags is not None:
            write_op["tags"] = list(tags)
        if not keep_old:
            write_op["supersedes"] = [node_id]
            write_op["supersession_cause"] = "correction"
            write_op["retraction_reason"] = reason or _DEFAULT_CORRECTION_REASON
        operations: list[dict[str, JsonValue]] = [
            write_op,
            {"op": "add_edge", "type": "corrects", "from": "c1", "to": node_id},
        ]
        return await self.graphs.apply(
            self._resolve_graph(graph),
            operations,
            idempotency_key=idempotency_key,
            session_key=session_key,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def retract(
        self,
        node_id: str,
        *,
        cause: Literal["direct", "correction", "dependency"] | None = None,
        reason: str | None = None,
        idempotency_key: str | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        op: dict[str, JsonValue] = {"op": "retract", "target_id": node_id}
        if cause is not None:
            op["cause"] = cause
        if reason is not None:
            op["reason"] = reason
        return await self.graphs.apply(
            self._resolve_graph(graph),
            [op],
            idempotency_key=idempotency_key,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def forget(
        self,
        node_id: str,
        *,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> NodeErased:
        return await self.graphs.erase_node(
            self._resolve_graph(graph),
            node_id,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def link(
        self,
        from_id: str,
        edge_type: str,
        to_id: str,
        *,
        properties: Mapping[str, JsonValue] | None = None,
        valid_at: str | None = None,
        invalid_at: str | None = None,
        idempotency_key: str | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        op: dict[str, JsonValue] = {
            "op": "add_edge",
            "type": edge_type,
            "from": from_id,
            "to": to_id,
        }
        if properties is not None:
            op["properties"] = dict(properties)
        if valid_at is not None:
            op["valid_at"] = valid_at
        if invalid_at is not None:
            op["invalid_at"] = invalid_at
        return await self.graphs.apply(
            self._resolve_graph(graph),
            [op],
            idempotency_key=idempotency_key,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def neighbors(
        self,
        seeds: str | Sequence[str | GraphSeedWeighted | Mapping[str, JsonValue]],
        *,
        edge_types: Sequence[str] | None = None,
        edge_weights: Mapping[str, float] | None = None,
        direction: Literal["outgoing", "incoming", "both"] | None = None,
        max_hops: int | None = None,
        beam_width: int | None = None,
        min_score: float | None = None,
        hop_decay: float | None = None,
        max_nodes: int | None = None,
        max_edges: int | None = None,
        revision: int | None = None,
        as_of: str | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphTraverseResponse:
        seed_list: Sequence[str | GraphSeedWeighted | Mapping[str, JsonValue]] = (
            [seeds] if isinstance(seeds, str) else seeds
        )
        return await self.graphs.traverse(
            self._resolve_graph(graph),
            seed_list,
            edge_types=edge_types,
            edge_weights=edge_weights,
            direction=direction,
            max_hops=max_hops,
            beam_width=beam_width,
            min_score=min_score,
            hop_decay=hop_decay,
            max_nodes=max_nodes,
            max_edges=max_edges,
            revision=revision,
            as_of=as_of,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def create_entity(
        self,
        entity_type: str,
        name: str,
        *,
        attrs: Mapping[str, JsonValue] | None = None,
        valid_at: str | None = None,
        invalid_at: str | None = None,
        idempotency_key: str | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        props: dict[str, JsonValue] = {} if attrs is None else dict(attrs)
        props["name"] = name
        op: dict[str, JsonValue] = {
            "op": "add_node",
            "ref_id": "e1",
            "type": entity_type,
            "properties": props,
        }
        if valid_at is not None:
            op["valid_at"] = valid_at
        if invalid_at is not None:
            op["invalid_at"] = invalid_at
        return await self.graphs.apply(
            self._resolve_graph(graph),
            [op],
            idempotency_key=idempotency_key,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def close_entity(
        self,
        entity_id: str,
        *,
        idempotency_key: str | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        return await self.graphs.apply(
            self._resolve_graph(graph),
            [{"op": "close_node", "id": entity_id}],
            idempotency_key=idempotency_key,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def batch(
        self,
        operations: Sequence[Mapping[str, JsonValue]],
        *,
        idempotency_key: str | None = None,
        session_key: str | None = None,
        graph: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        return await self.graphs.apply(
            self._resolve_graph(graph),
            operations,
            idempotency_key=idempotency_key,
            session_key=session_key,
            timeout=timeout,
            on_behalf_of=on_behalf_of,
        )

    async def call(self, call: Call[T], *, timeout: float | None) -> T:
        if timeout is not None and not valid_timeout(timeout):
            raise InvalidRequestError(
                "timeout must be a finite positive number",
                request_sent=False,
                method=call.method,
                path=call.path,
            )
        request = make_request(self._cfg, call)
        limit = self._cfg.timeout if timeout is None else timeout
        response = await self._transport.send(request, limit)
        return decode(call, response)

    async def aclose(self) -> None:
        await self._transport.aclose()

    async def __aenter__(self) -> AsyncClient:
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: TracebackType | None,
    ) -> None:
        await self.aclose()

    def __repr__(self) -> str:
        return f"AsyncClient({self._cfg!r})"
