"""Check an installed wheel from a clean environment: every public name imports and types ship."""

from __future__ import annotations

import importlib.resources

import bfm


def main() -> None:
    missing = [name for name in bfm.__all__ if not hasattr(bfm, name)]
    if missing:
        raise SystemExit(f"names in __all__ that do not import: {missing}")
    if not importlib.resources.files("bfm").joinpath("py.typed").is_file():
        raise SystemExit("py.typed is missing from the wheel")
    print(f"ok: {len(bfm.__all__)} public names import and py.typed ships")


if __name__ == "__main__":
    main()
