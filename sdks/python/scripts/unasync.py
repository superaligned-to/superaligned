from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

PKG = Path(__file__).resolve().parent.parent / "src" / "superaligned"

PAIRS = {
    "_resources_async.py": "_resources_sync.py",
    "_graphs_async.py": "_graphs_sync.py",
    "_client_async.py": "_client_sync.py",
}

RULES: tuple[tuple[re.Pattern[str], str], ...] = (
    (re.compile(r"\basync def\b"), "def"),
    (re.compile(r"\basync for\b"), "for"),
    (re.compile(r"\basync with\b"), "with"),
    (re.compile(r"\bawait "), ""),
    (re.compile(r"\baclose\b"), "close"),
    (re.compile(r"__aenter__"), "__enter__"),
    (re.compile(r"__aexit__"), "__exit__"),
    (re.compile(r"_(resources|graphs|client|transport)_async"), r"_\1_sync"),
    (re.compile(r"Async(?=[A-Z])"), ""),
)


def _ruff(source: str, *args: str) -> str:
    done = subprocess.run(
        [sys.executable, "-m", "ruff", *args, "--stdin-filename", "generated.py", "-"],
        input=source,
        capture_output=True,
        text=True,
        check=True,
        cwd=PKG.parent.parent,
    )
    return done.stdout


def convert(text: str) -> str:
    body = text
    for pattern, repl in RULES:
        body = pattern.sub(repl, body)
    fixed = _ruff(body, "check", "--select", "I", "--fix", "--quiet")
    return _ruff(fixed, "format")


def main() -> int:
    check = "--check" in sys.argv[1:]
    stale: list[str] = []
    for src, dst in PAIRS.items():
        text = convert((PKG / src).read_text())
        target = PKG / dst
        if check:
            if not target.exists() or target.read_text() != text:
                stale.append(dst)
        else:
            target.write_text(text)
    if stale:
        print("stale generated modules: " + ", ".join(stale), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
