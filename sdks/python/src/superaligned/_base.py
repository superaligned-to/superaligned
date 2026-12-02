from __future__ import annotations

from pydantic import BaseModel, ConfigDict
from pydantic.alias_generators import to_camel


class WireModel(BaseModel):
    model_config = ConfigDict(
        alias_generator=to_camel,
        populate_by_name=True,
        extra="allow",
        frozen=True,
    )


class GraphModel(BaseModel):
    model_config = ConfigDict(
        populate_by_name=True,
        extra="allow",
        frozen=True,
    )
