from __future__ import annotations

import json
import math
import os
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import urlparse

DEFAULT_URL = "http://127.0.0.1:8787"
DEFAULT_ACLP_URL = "http://127.0.0.1:8788/aclp"
DEFAULT_GRAPH = "default"
DEFAULT_RECALL_LIMIT = 8
DEFAULT_TIMEOUT_S = 5.0

MIN_RECALL_LIMIT = 1
MAX_RECALL_LIMIT = 50
MAX_TIMEOUT_S = 60.0

_TRUTHY = frozenset({"1", "true", "yes", "on"})
_FALSY = frozenset({"0", "false", "no", "off"})

_ENV_SIGNAL_KEYS = (
    "SUPERALIGNED_URL",
    "SUPERALIGNED_ACLP_URL",
    "SUPERALIGNED_GRAPH",
    "SUPERALIGNED_TOKEN",
    "SUPERALIGNED_ACLP_TOKEN",
    "SUPERALIGNED_WORKER_TOKEN",
    "BFM_URL",
    "BFM_ACLP_URL",
    "BFM_GRAPH",
    "BFM_TOKEN",
    "BFM_ACLP_TOKEN",
    "BFM_WORKER_AUTH_TOKEN",
)


@dataclass(frozen=True, slots=True)
class SuperalignedHermesConfig:
    url: str = DEFAULT_URL
    aclp_url: str = DEFAULT_ACLP_URL
    graph: str = DEFAULT_GRAPH
    token: str | None = None
    aclp_token: str | None = None
    recall_limit: int = DEFAULT_RECALL_LIMIT
    timeout_s: float = DEFAULT_TIMEOUT_S
    enabled: bool = True
    configured_explicitly: bool = False


def _non_empty_str(value: object) -> str | None:
    if not isinstance(value, str):
        return None
    stripped = value.strip()
    return stripped or None


def _validate_http_url(value: str, label: str) -> str:
    parsed = urlparse(value)
    if parsed.scheme not in ("http", "https") or not parsed.netloc:
        raise ValueError(f"{label} must be an http or https URL")
    return value.rstrip("/")


def _parse_int(
    raw: object,
    env_val: str | None,
    default: int,
    *,
    minimum: int,
    maximum: int,
    label: str,
) -> int:
    value: int
    if raw is not None:
        if isinstance(raw, bool) or not isinstance(raw, int):
            raise ValueError(f"{label} must be an integer between {minimum} and {maximum}")
        value = raw
    elif env_val is not None:
        try:
            value = int(env_val)
        except ValueError as err:
            raise ValueError(
                f"{label} must be an integer between {minimum} and {maximum}"
            ) from err
    else:
        return default
    if value < minimum or value > maximum:
        raise ValueError(f"{label} must be an integer between {minimum} and {maximum}")
    return value


def _parse_timeout(raw: object, env_val: str | None, default: float) -> float:
    value: float
    if raw is not None:
        if isinstance(raw, bool) or not isinstance(raw, int | float):
            raise ValueError(f"timeout_s must be a positive number up to {MAX_TIMEOUT_S}")
        value = float(raw)
    elif env_val is not None:
        try:
            value = float(env_val)
        except ValueError as err:
            raise ValueError(
                f"timeout_s must be a positive number up to {MAX_TIMEOUT_S}"
            ) from err
    else:
        return default
    if not math.isfinite(value) or value <= 0 or value > MAX_TIMEOUT_S:
        raise ValueError(f"timeout_s must be a positive number up to {MAX_TIMEOUT_S}")
    return value


def _parse_enabled(raw: object, env_disabled: str | None) -> bool:
    if isinstance(raw, bool):
        return raw
    if env_disabled is not None:
        lowered = env_disabled.lower()
        if lowered in _TRUTHY:
            return False
        if lowered in _FALSY:
            return True
    return True


def resolve_config(
    raw: Mapping[str, object] | None = None,
    *,
    env: Mapping[str, str] | None = None,
) -> SuperalignedHermesConfig:
    source_env = os.environ if env is None else env
    mapping = {} if raw is None else dict(raw)

    raw_url = _non_empty_str(mapping.get("url"))
    raw_aclp = _non_empty_str(mapping.get("aclp_url"))
    raw_graph = _non_empty_str(mapping.get("graph"))
    raw_token = _non_empty_str(mapping.get("token"))
    raw_aclp_token = _non_empty_str(mapping.get("aclp_token"))

    env_url = _non_empty_str(source_env.get("SUPERALIGNED_URL")) or _non_empty_str(
        source_env.get("BFM_URL")
    )
    env_aclp = _non_empty_str(source_env.get("SUPERALIGNED_ACLP_URL")) or _non_empty_str(
        source_env.get("BFM_ACLP_URL")
    )
    env_graph = _non_empty_str(source_env.get("SUPERALIGNED_GRAPH")) or _non_empty_str(
        source_env.get("BFM_GRAPH")
    )
    env_token = _non_empty_str(source_env.get("SUPERALIGNED_TOKEN")) or _non_empty_str(
        source_env.get("BFM_TOKEN")
    )
    env_aclp_token = (
        _non_empty_str(source_env.get("SUPERALIGNED_ACLP_TOKEN"))
        or _non_empty_str(source_env.get("SUPERALIGNED_WORKER_TOKEN"))
        or _non_empty_str(source_env.get("BFM_ACLP_TOKEN"))
        or _non_empty_str(source_env.get("BFM_WORKER_AUTH_TOKEN"))
    )

    url = _validate_http_url(raw_url or env_url or DEFAULT_URL, "url")
    aclp_url = _validate_http_url(raw_aclp or env_aclp or DEFAULT_ACLP_URL, "aclp_url")
    graph = raw_graph or env_graph or DEFAULT_GRAPH
    token = raw_token or env_token
    aclp_token = raw_aclp_token or env_aclp_token

    recall_limit = _parse_int(
        mapping.get("recall_limit"),
        _non_empty_str(source_env.get("SUPERALIGNED_RECALL_LIMIT")),
        DEFAULT_RECALL_LIMIT,
        minimum=MIN_RECALL_LIMIT,
        maximum=MAX_RECALL_LIMIT,
        label="recall_limit",
    )
    timeout_s = _parse_timeout(
        mapping.get("timeout_s"),
        _non_empty_str(source_env.get("SUPERALIGNED_TIMEOUT_S")),
        DEFAULT_TIMEOUT_S,
    )
    enabled = _parse_enabled(
        mapping.get("enabled"),
        _non_empty_str(source_env.get("SUPERALIGNED_DISABLED")),
    )

    has_raw_signal = any(
        value is not None for value in (raw_url, raw_aclp, raw_graph, raw_token, raw_aclp_token)
    )
    has_env_signal = any(_non_empty_str(source_env.get(key)) is not None for key in _ENV_SIGNAL_KEYS)

    return SuperalignedHermesConfig(
        url=url,
        aclp_url=aclp_url,
        graph=graph,
        token=token,
        aclp_token=aclp_token,
        recall_limit=recall_limit,
        timeout_s=timeout_s,
        enabled=enabled,
        configured_explicitly=has_raw_signal or has_env_signal,
    )


def _home_dir(env: Mapping[str, str]) -> Path:
    explicit = _non_empty_str(env.get("SUPERALIGNED_HOME"))
    if explicit is not None:
        return Path(explicit).expanduser()
    env_home = _non_empty_str(env.get("HOME"))
    if env_home is not None:
        return Path(env_home)
    return Path.home()


def _aclp_config_dir(env: Mapping[str, str]) -> Path:
    direct = _non_empty_str(env.get("ACLP_CONFIG_DIR"))
    if direct is not None:
        return Path(direct).expanduser()
    xdg = _non_empty_str(env.get("XDG_CONFIG_HOME"))
    base = Path(xdg).expanduser() if xdg is not None else (_home_dir(env) / ".config")
    return base / "aclp"


def has_local_config(
    *,
    env: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> bool:
    source_env = os.environ if env is None else env
    work_dir = Path.cwd() if cwd is None else cwd

    if (work_dir / "config.toml").is_file() or (work_dir / "bfm.toml").is_file():
        return True

    home = _home_dir(source_env)
    sa_dir = home / ".superaligned"
    if (
        (sa_dir / "config.toml").is_file()
        or (sa_dir / "bfm.toml").is_file()
        or (sa_dir / "worker.toml").is_file()
        or (sa_dir / "cloud.json").is_file()
    ):
        return True

    servers_path = _aclp_config_dir(source_env) / "servers.json"
    if servers_path.is_file():
        try:
            doc = json.loads(servers_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return False
        if isinstance(doc, dict):
            servers = doc.get("servers")
            if isinstance(servers, list) and len(servers) > 0:
                return True
    return False


def config_schema() -> list[dict[str, object]]:
    return [
        {
            "key": "url",
            "label": "Superaligned API URL",
            "description": "Base URL for the Superaligned HTTP API.",
            "type": "string",
            "default": DEFAULT_URL,
            "env_var": "SUPERALIGNED_URL",
            "required": False,
            "secret": False,
        },
        {
            "key": "aclp_url",
            "label": "ACLP Endpoint URL",
            "description": "ACLP JSON-RPC endpoint for turn capture and pre-compression flushes.",
            "type": "string",
            "default": DEFAULT_ACLP_URL,
            "env_var": "SUPERALIGNED_ACLP_URL",
            "required": False,
            "secret": False,
        },
        {
            "key": "graph",
            "label": "Target Graph",
            "description": "Superaligned named graph to query and update.",
            "type": "string",
            "default": DEFAULT_GRAPH,
            "env_var": "SUPERALIGNED_GRAPH",
            "required": False,
            "secret": False,
        },
        {
            "key": "token",
            "label": "Bearer Token",
            "description": "Optional bearer token for authenticated Superaligned API (and ACLP fallback).",
            "type": "string",
            "default": None,
            "env_var": "SUPERALIGNED_TOKEN",
            "required": False,
            "secret": True,
        },
        {
            "key": "aclp_token",
            "label": "ACLP Bearer Token",
            "description": "Optional bearer token for authenticated ACLP worker endpoints (falls back to token).",
            "type": "string",
            "default": None,
            "env_var": "SUPERALIGNED_ACLP_TOKEN",
            "required": False,
            "secret": True,
        },
        {
            "key": "recall_limit",
            "label": "Recall Limit",
            "description": "Maximum number of memories injected per turn.",
            "type": "integer",
            "default": DEFAULT_RECALL_LIMIT,
            "env_var": "SUPERALIGNED_RECALL_LIMIT",
            "required": False,
            "secret": False,
        },
        {
            "key": "timeout_s",
            "label": "Request Timeout (seconds)",
            "description": "Per-request timeout for Superaligned HTTP and ACLP calls.",
            "type": "number",
            "default": DEFAULT_TIMEOUT_S,
            "env_var": "SUPERALIGNED_TIMEOUT_S",
            "required": False,
            "secret": False,
        },
    ]
