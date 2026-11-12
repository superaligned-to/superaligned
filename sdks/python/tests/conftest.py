# pyright: basic
from __future__ import annotations

import json
from collections.abc import Callable
from pathlib import Path
from typing import Literal

import pytest

ROOT = Path(__file__).resolve().parent.parent

Kind = Literal["sync", "async"]


@pytest.fixture(scope="session")
def openapi() -> dict[str, object]:
    return json.loads((ROOT / "contracts" / "openapi.json").read_text())


@pytest.fixture(params=["sync", "async"])
def kind(request: pytest.FixtureRequest) -> Kind:
    return request.param


Handler = Callable[..., object]
