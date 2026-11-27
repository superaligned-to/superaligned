"""The base of every wire model."""

from __future__ import annotations

from pydantic import BaseModel, ConfigDict
from pydantic.alias_generators import to_camel


class WireModel(BaseModel):
    """camelCase on the wire, snake_case in Python, extra fields kept."""

    model_config = ConfigDict(
        alias_generator=to_camel,
        populate_by_name=True,
        extra="allow",
        frozen=True,
    )


class GraphModel(BaseModel):
    """snake_case on the wire (explicit aliases where camelCase), extra fields kept."""

    model_config = ConfigDict(
        populate_by_name=True,
        extra="allow",
        frozen=True,
    )
