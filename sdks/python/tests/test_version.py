from __future__ import annotations

import tomllib
from pathlib import Path

import superaligned
from superaligned._core import USER_AGENT


def test_version_matches_pyproject() -> None:
    pyproject = Path(__file__).resolve().parents[1] / "pyproject.toml"
    version = tomllib.loads(pyproject.read_text(encoding="utf-8"))["project"]["version"]
    assert superaligned.__version__ == version
    assert f"superaligned-py/{version}" == USER_AGENT
