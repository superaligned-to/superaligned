from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Literal, Protocol, TypeVar
from urllib.parse import quote

from pydantic import JsonValue

from ._core import Call, build_call, query_of
from ._errors import InvalidRequestError
from ._models import RecallResult
from ._models_graphs import (
    ApplyBatchResponse,
    EdgeList,
    EmitEventResponse,
    GraphDeleted,
    GraphEdgeRecord,
    GraphGcResponse,
    GraphInfo,
    GraphList,
    GraphNodeRecord,
    GraphOntologyRef,
    GraphSearchResponse,
    GraphSeedWeighted,
    GraphStats,
    GraphTraverseResponse,
    ListEventsResponse,
    NodeErased,
    NodeList,
    OntologyDocument,
    OntologyImportOutcome,
)
from ._requests import RecallRequest, body
from ._requests_graphs import (
    ApplyBatchRequest,
    BindGraphOntologyRequest,
    CreateGraphRequest,
    EmitEventRequest,
    GraphGcRequest,
    GraphTraverseRequest,
    LexicalSearchRequest,
    NodeQueryRequest,
    OntologyImportBody,
)

T = TypeVar("T")

_CREATED = frozenset({201})


class _AsyncCaller(Protocol):
    async def call(self, call: Call[T], *, timeout: float | None) -> T: ...


def _graph_path(graph: str, suffix: str = "") -> str:
    if not graph.strip():
        raise InvalidRequestError("graph must not be empty", request_sent=False)
    return f"/v1/graphs/{quote(graph, safe='')}{suffix}"


class AsyncGraphs:
    def __init__(self, caller: _AsyncCaller) -> None:
        self._c = caller

    async def list(
        self,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphList:
        call = build_call(
            "GET",
            "/v1/graphs",
            GraphList.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def create(
        self,
        name: str,
        *,
        ontology: str | GraphOntologyRef | Mapping[str, JsonValue] | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphInfo:
        payload = body(
            CreateGraphRequest,
            name=name,
            ontology=dict(ontology) if isinstance(ontology, Mapping) else ontology,
        )
        call = build_call(
            "POST",
            "/v1/graphs",
            GraphInfo.model_validate_json,
            body=payload,
            ok=_CREATED,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def get(
        self,
        graph: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphInfo:
        call = build_call(
            "GET",
            _graph_path(graph),
            GraphInfo.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def delete(
        self,
        graph: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphDeleted:
        call = build_call(
            "DELETE",
            _graph_path(graph),
            GraphDeleted.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def stats(
        self,
        graph: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphStats:
        call = build_call(
            "GET",
            _graph_path(graph, "/stats"),
            GraphStats.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def gc(
        self,
        graph: str,
        *,
        dry_run: bool | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphGcResponse:
        payload = body(GraphGcRequest, dry_run=dry_run)
        call = build_call(
            "POST",
            _graph_path(graph, "/gc"),
            GraphGcResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def list_nodes(
        self,
        graph: str,
        *,
        node_type: str | None = None,
        revision: int | None = None,
        as_of: str | None = None,
        limit: int | None = None,
        offset: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> NodeList:
        call = build_call(
            "GET",
            _graph_path(graph, "/nodes"),
            NodeList.model_validate_json,
            query=query_of(
                type=node_type, revision=revision, as_of=as_of, limit=limit, offset=offset
            ),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def get_node(
        self,
        graph: str,
        node_id: str,
        *,
        revision: int | None = None,
        as_of: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphNodeRecord:
        call = build_call(
            "GET",
            _graph_path(graph, f"/nodes/{quote(node_id, safe='')}"),
            GraphNodeRecord.model_validate_json,
            query=query_of(revision=revision, as_of=as_of),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def erase_node(
        self,
        graph: str,
        node_id: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> NodeErased:
        call = build_call(
            "DELETE",
            _graph_path(graph, f"/nodes/{quote(node_id, safe='')}"),
            NodeErased.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def list_edges(
        self,
        graph: str,
        *,
        edge_type: str | None = None,
        from_node: str | None = None,
        to_node: str | None = None,
        revision: int | None = None,
        as_of: str | None = None,
        limit: int | None = None,
        offset: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> EdgeList:
        call = build_call(
            "GET",
            _graph_path(graph, "/edges"),
            EdgeList.model_validate_json,
            query=query_of(
                type=edge_type,
                **{"from": from_node, "to": to_node},
                revision=revision,
                as_of=as_of,
                limit=limit,
                offset=offset,
            ),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def get_edge(
        self,
        graph: str,
        edge_id: str,
        *,
        revision: int | None = None,
        as_of: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphEdgeRecord:
        call = build_call(
            "GET",
            _graph_path(graph, f"/edges/{quote(edge_id, safe='')}"),
            GraphEdgeRecord.model_validate_json,
            query=query_of(revision=revision, as_of=as_of),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def apply(
        self,
        graph: str,
        operations: Sequence[Mapping[str, JsonValue]],
        *,
        idempotency_key: str | None = None,
        session_key: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ApplyBatchResponse:
        payload = body(
            ApplyBatchRequest,
            idempotency_key=idempotency_key,
            session_key=session_key,
            operations=[dict(op) for op in operations],
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/apply"),
            ApplyBatchResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def search_lexical(
        self,
        graph: str,
        text: str,
        *,
        as_of: str | None = None,
        revision: int | None = None,
        limit: int | None = None,
        offset: int | None = None,
        timeout_ms: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphSearchResponse:
        payload = body(
            LexicalSearchRequest,
            text=text,
            as_of=as_of,
            revision=revision,
            limit=limit,
            offset=offset,
            timeout_ms=timeout_ms,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/search/lexical"),
            GraphSearchResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def query(
        self,
        graph: str,
        *,
        node_type: str | None = None,
        where: Mapping[str, JsonValue] | None = None,
        order_by: str | None = None,
        order: Literal["asc", "desc"] | None = None,
        as_of: str | None = None,
        revision: int | None = None,
        limit: int | None = None,
        offset: int | None = None,
        timeout_ms: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> NodeList:
        payload = body(
            NodeQueryRequest,
            type=node_type,
            where=None if where is None else dict(where),
            order_by=order_by,
            order=order,
            as_of=as_of,
            revision=revision,
            limit=limit,
            offset=offset,
            timeout_ms=timeout_ms,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/query"),
            NodeList.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def export_ontology(
        self,
        graph: str,
        *,
        revision: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> OntologyDocument:
        call = build_call(
            "GET",
            _graph_path(graph, "/ontology"),
            OntologyDocument.model_validate_json,
            query=query_of(revision=revision),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def bind_ontology(
        self,
        graph: str,
        ontology: str | GraphOntologyRef | Mapping[str, JsonValue],
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphInfo:
        payload = body(
            BindGraphOntologyRequest,
            ontology=dict(ontology) if isinstance(ontology, Mapping) else ontology,
        )
        call = build_call(
            "PUT",
            _graph_path(graph, "/ontology"),
            GraphInfo.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def import_ontology(
        self,
        graph: str,
        document: OntologyDocument | Mapping[str, JsonValue],
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> OntologyImportOutcome:
        raw = (
            document.model_dump(by_alias=True, exclude_none=True)
            if isinstance(document, OntologyDocument)
            else dict(document)
        )
        payload = body(OntologyImportBody, **raw)
        call = build_call(
            "POST",
            _graph_path(graph, "/ontology/import"),
            OntologyImportOutcome.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def traverse(
        self,
        graph: str,
        seeds: Sequence[str | GraphSeedWeighted | Mapping[str, JsonValue]],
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
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphTraverseResponse:
        payload = body(
            GraphTraverseRequest,
            seeds=list(seeds),
            edge_types=None if edge_types is None else list(edge_types),
            edge_weights=None if edge_weights is None else dict(edge_weights),
            direction=direction,
            max_hops=max_hops,
            beam_width=beam_width,
            min_score=min_score,
            hop_decay=hop_decay,
            max_nodes=max_nodes,
            max_edges=max_edges,
            revision=revision,
            as_of=as_of,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/traverse"),
            GraphTraverseResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def recall(
        self,
        graph: str,
        prompt: str,
        *,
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
            _graph_path(graph, "/recalls"),
            RecallResult.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def emit_event(
        self,
        graph: str,
        kind: str,
        *,
        targets: Sequence[str] | None = None,
        target_id: str | None = None,
        item_id: str | None = None,
        agent: str | None = None,
        session_key: str | None = None,
        workspace: str | None = None,
        payload: Mapping[str, JsonValue] | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> EmitEventResponse:
        req = body(
            EmitEventRequest,
            kind=kind,
            targets=None if targets is None else list(targets),
            target_id=target_id,
            item_id=item_id,
            agent=agent,
            session_key=session_key,
            workspace=workspace,
            payload=None if payload is None else dict(payload),
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/events"),
            EmitEventResponse.model_validate_json,
            body=req,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def list_events(
        self,
        graph: str,
        *,
        after: int | None = None,
        kind: str | Sequence[str] | None = None,
        workspace: str | None = None,
        target: str | None = None,
        limit: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ListEventsResponse:
        kind_param = kind if isinstance(kind, str) or kind is None else ",".join(kind)
        call = build_call(
            "GET",
            _graph_path(graph, "/events"),
            ListEventsResponse.model_validate_json,
            query=query_of(
                after=after,
                kind=kind_param,
                workspace=workspace,
                target=target,
                limit=limit,
            ),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)
