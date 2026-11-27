"""Graph resource group, written once for the async client."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Literal, Protocol, TypeVar, overload
from urllib.parse import quote

from pydantic import JsonValue

from ._core import Call, build_call, query_of
from ._models_graphs import (
    AliasEntryInput,
    AliasLogResponse,
    CommitAliasesResponse,
    EdgeList,
    ExtractionSnapshotResponse,
    GraphDeleted,
    GraphEdgeRecord,
    GraphInfo,
    GraphList,
    GraphNodeRecord,
    GraphOntologyRef,
    GraphPageRankResponse,
    GraphPathResponse,
    GraphSearchResponse,
    GraphSeedWeighted,
    GraphTraverseResponse,
    HybridWeights,
    MutateBatchResponse,
    NodeErased,
    NodeList,
    OntologyDocument,
    OntologyImportOutcome,
    ProjectionDefinitionInput,
    ProjectionDeleted,
    ProjectionList,
    ProjectionRecord,
    ProjectionVersions,
    ProvenanceSearchResponse,
    PutVectorResponse,
    RecordSourceTurnResponse,
    RecurrenceBumpResponse,
    ResolvedProjection,
    SourceTurn,
    SourceTurnListResponse,
    VectorSearchResponse,
    VectorSpace,
)
from ._requests import body
from ._requests_graphs import (
    BumpRecurrenceRequest,
    CommitAliasesRequest,
    CreateGraphRequest,
    GraphPageRankRequest,
    GraphPathRequest,
    GraphTraverseRequest,
    HybridSearchRequest,
    LexicalSearchRequest,
    MutateBatchRequest,
    NodeQueryRequest,
    OntologyImportBody,
    ProvenanceSearchRequest,
    PutProjectionRequest,
    PutVectorRequest,
    RecordSourceTurnRequest,
    VectorSearchRequest,
)

T = TypeVar("T")

_CREATED = frozenset({201})
_PUT_OK = frozenset({200, 201})


class _AsyncCaller(Protocol):
    async def call(self, call: Call[T], *, timeout: float | None) -> T: ...


def _graph_path(graph: str, suffix: str = "") -> str:
    return f"/v1/graphs/{quote(graph, safe='')}{suffix}"


def _decode_utf8(raw: bytes) -> str:
    return raw.decode("utf-8")


class AsyncGraphs:
    """Manage graphs, nodes, edges, mutations, search, ontologies, projections, and algorithms."""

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

    async def mutate(
        self,
        graph: str,
        operations: Sequence[Mapping[str, JsonValue]],
        *,
        idempotency_key: str | None = None,
        session_key: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> MutateBatchResponse:
        """Execute an atomic batch of graph mutations."""
        payload = body(
            MutateBatchRequest,
            idempotency_key=idempotency_key,
            session_key=session_key,
            operations=[dict(op) for op in operations],
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/mutate"),
            MutateBatchResponse.model_validate_json,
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

    @overload
    async def export_ontology(
        self,
        graph: str,
        *,
        format: Literal["json"] | None = None,
        revision: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> OntologyDocument: ...

    @overload
    async def export_ontology(
        self,
        graph: str,
        *,
        format: Literal["toml"],
        revision: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> str: ...

    async def export_ontology(
        self,
        graph: str,
        *,
        format: Literal["json", "toml"] | None = None,
        revision: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> OntologyDocument | str:
        """Export a graph's ontology as JSON or profile TOML."""
        if format == "toml":
            call = build_call(
                "GET",
                _graph_path(graph, "/ontology"),
                _decode_utf8,
                query=query_of(format="toml", revision=revision),
                on_behalf_of=on_behalf_of,
                accept="application/toml, application/json",
            )
            return await self._c.call(call, timeout=timeout)
        call = build_call(
            "GET",
            _graph_path(graph, "/ontology"),
            OntologyDocument.model_validate_json,
            query=query_of(format=format, revision=revision),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def import_ontology(
        self,
        graph: str,
        document: OntologyDocument | Mapping[str, JsonValue] | str,
        *,
        format: Literal["json", "toml"] | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> OntologyImportOutcome:
        """Import an ontology document (JSON or profile TOML) into an ontology graph."""
        if isinstance(document, str):
            raw: dict[str, JsonValue] = {"format": format or "toml", "payload": document}
        elif isinstance(document, OntologyDocument):
            raw = document.model_dump(by_alias=True, exclude_none=True)
        else:
            raw = dict(document)
        payload = body(OntologyImportBody, **raw)
        call = build_call(
            "POST",
            _graph_path(graph, "/ontology/import"),
            OntologyImportOutcome.model_validate_json,
            query=query_of(format=format),
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def list_projections(
        self,
        graph: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ProjectionList:
        """List live projection definitions of a graph."""
        call = build_call(
            "GET",
            _graph_path(graph, "/projections"),
            ProjectionList.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def put_projection(
        self,
        graph: str,
        projection_id: str,
        definition: ProjectionDefinitionInput | Mapping[str, JsonValue],
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ProjectionRecord:
        """Create or store a new version of a named projection definition."""
        payload = body(PutProjectionRequest, definition=definition)
        call = build_call(
            "PUT",
            _graph_path(graph, f"/projections/{quote(projection_id, safe='')}"),
            ProjectionRecord.model_validate_json,
            body=payload,
            ok=_PUT_OK,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def get_projection(
        self,
        graph: str,
        projection_id: str,
        *,
        version: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ProjectionRecord:
        """Read the live version or a numbered version of a projection definition."""
        call = build_call(
            "GET",
            _graph_path(graph, f"/projections/{quote(projection_id, safe='')}"),
            ProjectionRecord.model_validate_json,
            query=query_of(version=version),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def delete_projection(
        self,
        graph: str,
        projection_id: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ProjectionDeleted:
        """Retire a projection definition while keeping its numbered versions readable."""
        call = build_call(
            "DELETE",
            _graph_path(graph, f"/projections/{quote(projection_id, safe='')}"),
            ProjectionDeleted.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def projection_versions(
        self,
        graph: str,
        projection_id: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ProjectionVersions:
        """List all stored versions of a projection definition, oldest first."""
        call = build_call(
            "GET",
            _graph_path(graph, f"/projections/{quote(projection_id, safe='')}/versions"),
            ProjectionVersions.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def resolve_projection(
        self,
        graph: str,
        projection_id: str,
        *,
        version: int | None = None,
        revision: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ResolvedProjection:
        """Resolve a projection at a graph revision into a deterministic weighted subgraph."""
        call = build_call(
            "GET",
            _graph_path(graph, f"/projections/{quote(projection_id, safe='')}/resolve"),
            ResolvedProjection.model_validate_json,
            query=query_of(version=version, revision=revision),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def list_aliases(
        self,
        graph: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> AliasLogResponse:
        """Read the entity alias decision log for a graph."""
        call = build_call(
            "GET",
            _graph_path(graph, "/aliases"),
            AliasLogResponse.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def commit_aliases(
        self,
        graph: str,
        entries: Sequence[AliasEntryInput | Mapping[str, JsonValue]],
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> CommitAliasesResponse:
        """Append entity alias decisions to a graph's alias log."""
        payload = body(CommitAliasesRequest, entries=list(entries))
        call = build_call(
            "POST",
            _graph_path(graph, "/aliases"),
            CommitAliasesResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def record_source_turn(
        self,
        graph: str,
        session_key: str,
        role: str,
        text: str,
        *,
        id: str | None = None,
        observation_id: str | None = None,
        at: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> RecordSourceTurnResponse:
        """Record a conversation source turn in a graph."""
        payload = body(
            RecordSourceTurnRequest,
            id=id,
            observation_id=observation_id,
            session_key=session_key,
            role=role,
            text=text,
            at=at,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/source-turns"),
            RecordSourceTurnResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def list_source_turns(
        self,
        graph: str,
        *,
        ids: Sequence[str] | str | None = None,
        session_key: str | None = None,
        limit: int | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> SourceTurnListResponse:
        """Look up source turns in a graph by id or session."""
        ids_param = None if ids is None else (ids if isinstance(ids, str) else ",".join(ids))
        call = build_call(
            "GET",
            _graph_path(graph, "/source-turns"),
            SourceTurnListResponse.model_validate_json,
            query=query_of(ids=ids_param, session_key=session_key, limit=limit),
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def get_source_turn(
        self,
        graph: str,
        turn_id: str,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> SourceTurn:
        """Read a single source turn from a graph."""
        call = build_call(
            "GET",
            _graph_path(graph, f"/source-turns/{quote(turn_id, safe='')}"),
            SourceTurn.model_validate_json,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def bump_recurrence(
        self,
        graph: str,
        node_id: str,
        *,
        at: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> RecurrenceBumpResponse:
        """Increment the recurrence counter of a current memory node."""
        payload = body(BumpRecurrenceRequest, at=at)
        call = build_call(
            "POST",
            _graph_path(graph, f"/nodes/{quote(node_id, safe='')}/recurrence"),
            RecurrenceBumpResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def correction_candidates(
        self,
        graph: str,
        query: str,
        *,
        sessions: Sequence[str] | None = None,
        exclude_ids: Sequence[str] | None = None,
        limit: int | None = None,
        as_of: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ProvenanceSearchResponse:
        """Scored lexical and vector candidate search filtered by provenance session."""
        payload = body(
            ProvenanceSearchRequest,
            query=query,
            sessions=None if sessions is None else list(sessions),
            exclude_ids=None if exclude_ids is None else list(exclude_ids),
            limit=limit,
            as_of=as_of,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/corrections/candidates"),
            ProvenanceSearchResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def extraction_snapshot(
        self,
        graph: str,
        *,
        include_superseded: bool | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> ExtractionSnapshotResponse:
        """Read the stored memory corpus, canonical entities, and alias log."""
        call = build_call(
            "GET",
            _graph_path(graph, "/extraction/snapshot"),
            ExtractionSnapshotResponse.model_validate_json,
            query=query_of(include_superseded=include_superseded),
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

    async def paths(
        self,
        graph: str,
        from_node: str,
        to: str,
        *,
        edge_types: Sequence[str] | None = None,
        edge_weights: Mapping[str, float] | None = None,
        direction: Literal["outgoing", "incoming", "both"] | None = None,
        max_hops: int | None = None,
        max_nodes: int | None = None,
        max_edges: int | None = None,
        revision: int | None = None,
        as_of: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphPathResponse:
        """Find the shortest path between two nodes."""
        payload = body(
            GraphPathRequest,
            **{"from": from_node},
            to=to,
            edge_types=None if edge_types is None else list(edge_types),
            edge_weights=None if edge_weights is None else dict(edge_weights),
            direction=direction,
            max_hops=max_hops,
            max_nodes=max_nodes,
            max_edges=max_edges,
            revision=revision,
            as_of=as_of,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/paths"),
            GraphPathResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)

    async def pagerank(
        self,
        graph: str,
        seeds: Sequence[str | GraphSeedWeighted | Mapping[str, JsonValue]],
        *,
        edge_types: Sequence[str] | None = None,
        edge_weights: Mapping[str, float] | None = None,
        direction: Literal["outgoing", "incoming", "both"] | None = None,
        damping: float | None = None,
        tolerance: float | None = None,
        max_iters: int | None = None,
        max_nodes: int | None = None,
        max_edges: int | None = None,
        limit: int | None = None,
        revision: int | None = None,
        as_of: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> GraphPageRankResponse:
        """Compute Personalized PageRank scores from seed nodes."""
        payload = body(
            GraphPageRankRequest,
            seeds=list(seeds),
            edge_types=None if edge_types is None else list(edge_types),
            edge_weights=None if edge_weights is None else dict(edge_weights),
            direction=direction,
            damping=damping,
            tolerance=tolerance,
            max_iters=max_iters,
            max_nodes=max_nodes,
            max_edges=max_edges,
            limit=limit,
            revision=revision,
            as_of=as_of,
        )
        call = build_call(
            "POST",
            _graph_path(graph, "/pagerank"),
            GraphPageRankResponse.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)
