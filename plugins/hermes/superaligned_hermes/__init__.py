from __future__ import annotations

from collections.abc import Mapping
from typing import Protocol, runtime_checkable

from .config import (
    DEFAULT_ACLP_URL,
    DEFAULT_GRAPH,
    DEFAULT_RECALL_LIMIT,
    DEFAULT_TIMEOUT_S,
    DEFAULT_URL,
    SuperalignedHermesConfig,
    config_schema,
    has_local_config,
    resolve_config,
)
from .provider import (
    PLUGIN_NAME,
    PLUGIN_VERSION,
    LocalMemoryProvider,
    SuperalignedMemoryProvider,
)

__all__ = [
    "DEFAULT_ACLP_URL",
    "DEFAULT_GRAPH",
    "DEFAULT_RECALL_LIMIT",
    "DEFAULT_TIMEOUT_S",
    "DEFAULT_URL",
    "PLUGIN_NAME",
    "PLUGIN_VERSION",
    "LocalMemoryProvider",
    "SuperalignedHermesConfig",
    "SuperalignedMemoryProvider",
    "config_schema",
    "has_local_config",
    "register",
    "resolve_config",
]


@runtime_checkable
class _PluginContext(Protocol):
    def register_memory_provider(self, provider: SuperalignedMemoryProvider) -> object: ...


def register(ctx: object) -> SuperalignedMemoryProvider:
    raw_cfg = getattr(ctx, "config", None)
    cfg = raw_cfg if isinstance(raw_cfg, Mapping) else None
    provider = SuperalignedMemoryProvider(cfg)
    if isinstance(ctx, _PluginContext):
        ctx.register_memory_provider(provider)
    return provider
