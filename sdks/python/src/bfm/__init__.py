"""Python client for the BFM (Blazingly Fast Memory) HTTP API.

Both clients take the server's address and expose the same resource groups.

>>> import bfm
>>> sorted(name for name in bfm.__all__ if name.endswith("Client"))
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
    TooLargeError,
    TransportError,
    UnauthenticatedError,
    UnavailableError,
)
from ._models import (
    Health,
    HealthAlerts,
    HealthProblem,
    Importance,
    IncludedMemory,
    IngestItem,
    IngestOutcome,
    IngestResult,
    MemoryAttributeEdit,
    MemoryFile,
    MemoryForgotten,
    MemoryFrontmatter,
    MemoryLink,
    MemoryListItem,
    MemorySearchItem,
    MemorySource,
    MemoryWritten,
    Page,
    RecalledMemory,
    RecallFeedbackResult,
    RecallLogItem,
    RecallResult,
    RecallSettings,
    RecallTrace,
    ScoredId,
    StoredMemoryLink,
    StoredMemorySource,
    TurnResult,
)

__version__ = "0.2.0"

__all__ = [
    "AsyncClient",
    "BfmError",
    "BfmTimeoutError",
    "Client",
    "ConfigError",
    "ConflictError",
    "CursorInvalidError",
    "DecodeError",
    "ForbiddenError",
    "Health",
    "HealthAlerts",
    "HealthProblem",
    "Importance",
    "IncludedMemory",
    "IngestItem",
    "IngestOutcome",
    "IngestResult",
    "InternalError",
    "InvalidRequestError",
    "MemoryAttributeEdit",
    "MemoryFile",
    "MemoryForgotten",
    "MemoryFrontmatter",
    "MemoryLink",
    "MemoryListItem",
    "MemorySearchItem",
    "MemorySource",
    "MemoryWritten",
    "NotFoundError",
    "Page",
    "RateLimitedError",
    "RecallFeedbackResult",
    "RecallLogItem",
    "RecallResult",
    "RecallSettings",
    "RecallTrace",
    "RecalledMemory",
    "ScoredId",
    "StoredMemoryLink",
    "StoredMemorySource",
    "TooLargeError",
    "TransportError",
    "TurnResult",
    "UnauthenticatedError",
    "UnavailableError",
    "__version__",
]
