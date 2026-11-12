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
    NotAvailableOnEditionError,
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
    MemoryFile,
    MemoryForgotten,
    MemoryFrontmatter,
    MemoryListItem,
    MemorySearchItem,
    MemoryWritten,
    Page,
    RecalledMemory,
    RecallFeedbackResult,
    RecallLogItem,
    RecallResult,
    RecallSettings,
    RecallTrace,
    ScoredId,
    TurnResult,
)

__version__ = "0.1.0"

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
    "MemoryFile",
    "MemoryForgotten",
    "MemoryFrontmatter",
    "MemoryListItem",
    "MemorySearchItem",
    "MemoryWritten",
    "NotAvailableOnEditionError",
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
    "TooLargeError",
    "TransportError",
    "TurnResult",
    "UnauthenticatedError",
    "UnavailableError",
    "__version__",
]
