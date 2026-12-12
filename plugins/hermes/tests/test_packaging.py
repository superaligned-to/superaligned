from __future__ import annotations

import tomllib
from importlib.metadata import entry_points
from pathlib import Path

import superaligned_hermes

PLUGIN_ROOT = Path(__file__).resolve().parents[1]


def test_hermes_discovers_installed_provider() -> None:
    eps = entry_points(group="hermes_agent.memory_providers", name=superaligned_hermes.PLUGIN_NAME)
    assert [ep.value for ep in eps] == ["superaligned_hermes"]
    assert next(iter(eps)).load() is superaligned_hermes


def test_versions_match_pyproject() -> None:
    pyproject = tomllib.loads((PLUGIN_ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    version = pyproject["project"]["version"]
    manifest = (PLUGIN_ROOT / "plugin.yaml").read_text(encoding="utf-8").splitlines()
    assert version == superaligned_hermes.PLUGIN_VERSION
    assert f'version: "{version}"' in manifest
