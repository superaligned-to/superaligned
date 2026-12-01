"""Python client for the Superaligned HTTP API.

Both clients take the server's address and expose the same resource groups.

>>> import superaligned
>>> sorted(name for name in superaligned.__all__ if name.endswith("Client"))
['AsyncClient', 'Client']
"""

from __future__ import annotations

from ._client_async import AsyncClient
from ._client_sync import Client
from ._errors import (
    BfmError,
    BfmTimeoutError,
    ConfigError,
    ConflictError,
    CursorInvalidError,
    DecodeError,
    ForbiddenError,
    InternalError,
    InvalidRequestError,
    NotFoundError,
    RateLimitedError,
    SuperalignedError,
    SuperalignedTimeoutError,
    TooLargeError,
    TransportError,
    UnauthenticatedError,
    UnavailableError,
)
from ._models import (
    Health,
    IncludedMemory,
    RecalledMemory,
    RecallResult,
    RecallSettings,
    RecallTrace,
    ScoredId,
)
from ._models_graphs import (
    ApplyBatchResponse,
    EdgeList,
    GraphDeleted,
    GraphEdgeRecord,
    GraphInfo,
    GraphList,
    GraphNodeRecord,
    GraphOntologyBinding,
    GraphOntologyRef,
    GraphSearchHit,
    GraphSearchResponse,
    GraphSeedWeighted,
    GraphTraversalHit,
    GraphTraversalTelemetry,
    GraphTraverseResponse,
    NodeErased,
    NodeList,
    OntologyDocument,
    OntologyImportOutcome,
)

__version__ = "0.2.0"

__all__ = [
    "ApplyBatchResponse",
    "AsyncClient",
    "BfmError",
    "BfmTimeoutError",
    "Client",
    "ConfigError",
    "ConflictError",
    "CursorInvalidError",
    "DecodeError",
    "EdgeList",
    "ForbiddenError",
    "GraphDeleted",
    "GraphEdgeRecord",
    "GraphInfo",
    "GraphList",
    "GraphNodeRecord",
    "GraphOntologyBinding",
    "GraphOntologyRef",
    "GraphSearchHit",
    "GraphSearchResponse",
    "GraphSeedWeighted",
    "GraphTraversalHit",
    "GraphTraversalTelemetry",
    "GraphTraverseResponse",
    "Health",
    "IncludedMemory",
    "InternalError",
    "InvalidRequestError",
    "NodeErased",
    "NodeList",
    "NotFoundError",
    "OntologyDocument",
    "OntologyImportOutcome",
    "RateLimitedError",
    "RecallResult",
    "RecallSettings",
    "RecallTrace",
    "RecalledMemory",
    "ScoredId",
    "SuperalignedError",
    "SuperalignedTimeoutError",
    "TooLargeError",
    "TransportError",
    "UnauthenticatedError",
    "UnavailableError",
    "__version__",
]
