"""Check an installed wheel from a clean environment: every public name imports and types ship."""

from __future__ import annotations

import importlib.resources

import superaligned


def main() -> None:
    missing = [name for name in superaligned.__all__ if not hasattr(superaligned, name)]
    if missing:
        raise SystemExit(f"names in __all__ that do not import: {missing}")
    if not importlib.resources.files("superaligned").joinpath("py.typed").is_file():
        raise SystemExit("py.typed is missing from the wheel")
    print(f"ok: {len(superaligned.__all__)} public names import and py.typed ships")


if __name__ == "__main__":
    main()
