"""Graph resource group, written once for the async client."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Literal, Protocol, TypeVar
from urllib.parse import quote

from pydantic import JsonValue

from ._core import Call, build_call, query_of
from ._models_graphs import (
    ApplyBatchResponse,
    EdgeList,
    GraphDeleted,
    GraphEdgeRecord,
    GraphInfo,
    GraphList,
    GraphNodeRecord,
    GraphOntologyRef,
    GraphSearchResponse,
    GraphSeedWeighted,
    GraphTraverseResponse,
    HybridWeights,
    NodeErased,
    NodeList,
    OntologyDocument,
    OntologyImportOutcome,
    PutVectorResponse,
    VectorSearchResponse,
    VectorSpace,
)
from ._requests import body
from ._requests_graphs import (
    ApplyBatchRequest,
    CreateGraphRequest,
    GraphTraverseRequest,
    HybridSearchRequest,
    LexicalSearchRequest,
    NodeQueryRequest,
    OntologyImportBody,
    PutVectorRequest,
    VectorSearchRequest,
)

T = TypeVar("T")

_CREATED = frozenset({201})


class _AsyncCaller(Protocol):
    async def call(self, call: Call[T], *, timeout: float | None) -> T: ...


def _graph_path(graph: str, suffix: str = "") -> str:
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
        """List graphs in the catalog."""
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
        ontology: Literal["default", "none", "metamodel"]
        | GraphOntologyRef
        | Mapping[str, JsonValue]
        | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphInfo:
        """Create a graph in the catalog."""
        payload = body(CreateGraphRequest, name=name, ontology=ontology)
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
        """Inspect a graph and its current revision."""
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
        """Drop a graph and its schema."""
        call = build_call(
            "DELETE",
            _graph_path(graph),
            GraphDeleted.model_validate_json,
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
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> NodeList:
        """List nodes in a graph, optionally as of a revision or instant."""
        call = build_call(
            "GET",
            _graph_path(graph, "/nodes"),
            NodeList.model_validate_json,
            query=query_of(type=node_type, revision=revision, as_of=as_of, limit=limit),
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
        """Read a single node, optionally as of a revision or instant."""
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
        """Erase a node across all versions, vectors, and derived rows."""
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
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> EdgeList:
        """List edges in a graph, optionally as of a revision or instant."""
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
        """Read a single edge, optionally as of a revision or instant."""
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
        """Execute an atomic batch of graph operations."""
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

    async def put_vector(
        self,
        graph: str,
        node_id: str,
        space: str | VectorSpace | Mapping[str, JsonValue],
        vector: Sequence[float],
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> PutVectorResponse:
        """Store a caller-supplied vector for a node in an embedding space."""
        resolved_space: VectorSpace | Mapping[str, JsonValue] = (
            VectorSpace(id=space) if isinstance(space, str) else space
        )
        payload = body(PutVectorRequest, space=resolved_space, vector=list(vector))
        call = build_call(
            "PUT",
            _graph_path(graph, f"/nodes/{quote(node_id, safe='')}/vectors"),
            PutVectorResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def search_vectors(
        self,
        graph: str,
        *,
        text: str | None = None,
        space: str | None = None,
        vector: Sequence[float] | None = None,
        as_of: str | None = None,
        revision: int | None = None,
        limit: int | None = None,
        timeout_ms: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> VectorSearchResponse:
        """Search nearest visible nodes by text or caller-supplied vector."""
        payload = body(
            VectorSearchRequest,
            text=text,
            space=space,
            vector=None if vector is None else list(vector),
            as_of=as_of,
            revision=revision,
            limit=limit,
            timeout_ms=timeout_ms,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/vectors/search"),
            VectorSearchResponse.model_validate_json,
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
        timeout_ms: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphSearchResponse:
        """BM25 search over visible nodes in a graph."""
        payload = body(
            LexicalSearchRequest,
            text=text,
            as_of=as_of,
            revision=revision,
            limit=limit,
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

    async def search_hybrid(
        self,
        graph: str,
        text: str,
        *,
        space: str | None = None,
        vector: Sequence[float] | None = None,
        weights: HybridWeights | Mapping[str, float] | None = None,
        as_of: str | None = None,
        revision: int | None = None,
        limit: int | None = None,
        timeout_ms: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphSearchResponse:
        """Hybrid BM25 and vector search merged by reciprocal-rank fusion."""
        payload = body(
            HybridSearchRequest,
            text=text,
            space=space,
            vector=None if vector is None else list(vector),
            weights=weights,
            as_of=as_of,
            revision=revision,
            limit=limit,
            timeout_ms=timeout_ms,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/search/hybrid"),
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
        timeout_ms: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> NodeList:
        """Structured query over visible nodes by type and property filters."""
        payload = body(
            NodeQueryRequest,
            type=node_type,
            where=None if where is None else dict(where),
            order_by=order_by,
            order=order,
            as_of=as_of,
            revision=revision,
            limit=limit,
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
        """Export a graph's ontology as JSON."""
        call = build_call(
            "GET",
            _graph_path(graph, "/ontology"),
            OntologyDocument.model_validate_json,
            query=query_of(revision=revision),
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
        """Import a JSON ontology document into an ontology graph."""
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
        """Best-first traversal from seed nodes."""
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
