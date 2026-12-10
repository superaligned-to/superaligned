from __future__ import annotations

import json
import re
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
PORTABLE_SKILL = REPO_ROOT / "skills" / "superaligned" / "SKILL.md"
NANOCLAW_SKILL = REPO_ROOT / "skills" / "nanoclaw" / "add-superaligned" / "SKILL.md"

_SLUG_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")


def _parse_frontmatter(text: str) -> tuple[dict[str, str], dict[str, str], str]:
    lines = text.splitlines()
    assert lines, "empty skill file"
    assert lines[0].strip() == "---", "missing opening YAML frontmatter delimiter"
    closing_idx: int | None = None
    for idx in range(1, len(lines)):
        if lines[idx].strip() == "---":
            closing_idx = idx
            break
    assert closing_idx is not None, "missing closing YAML frontmatter delimiter"

    top: dict[str, str] = {}
    metadata: dict[str, str] = {}
    in_metadata = False
    for line in lines[1:closing_idx]:
        if not line.strip():
            continue
        if in_metadata and line.startswith("  "):
            key, sep, val = line.strip().partition(":")
            assert sep == ":", f"invalid metadata line: {line}"
            metadata[key.strip()] = val.strip().strip('"')
            continue
        in_metadata = False
        key, sep, val = line.partition(":")
        assert sep == ":", f"invalid frontmatter line: {line}"
        key = key.strip()
        raw_val = val.strip()
        if key == "metadata" and raw_val == "":
            in_metadata = True
        elif key == "metadata" and raw_val.startswith("{"):
            parsed = json.loads(raw_val)
            assert isinstance(parsed, dict)
            for mk, mv in parsed.items():
                assert isinstance(mk, str)
                assert isinstance(mv, str)
                metadata[mk] = mv
        else:
            top[key] = raw_val.strip('"')

    body = "\n".join(lines[closing_idx + 1 :])
    return top, metadata, body


def _assert_clean_skill(path: Path, expected_name: str) -> str:
    assert path.is_file(), f"missing skill file: {path}"
    raw = path.read_text(encoding="utf-8")
    legacy_brand = "mnem" + "esh"
    assert legacy_brand not in raw.lower(), f"forbidden legacy brand reference in {path}"
    assert "\u2014" not in raw, f"forbidden em dash in {path}"
    assert "\u2013" not in raw, f"forbidden en dash in {path}"

    top, metadata, body = _parse_frontmatter(raw)
    assert top.get("name") == expected_name
    assert _SLUG_RE.fullmatch(top["name"]) is not None
    assert top.get("description")
    assert top.get("license") == "MIT"
    assert top.get("compatibility")
    assert metadata.get("author") == "Superaligned"
    assert metadata.get("version")
    assert metadata.get("repository")
    assert len(body.strip()) > 200
    return raw


def test_portable_agentskills_skill_md() -> None:
    raw = _assert_clean_skill(PORTABLE_SKILL, "superaligned")
    required_terms = [
        "ZeroClaw",
        "PicoClaw",
        "IronClaw",
        "Nanobot",
        "Moltis",
        "OpenHands",
        "Hermes",
        "OpenClaw",
        "http://127.0.0.1:8787/mcp",
        "graph use",
        "ontology",
        "recall",
        "remember",
        "search",
        "neighbors",
        "correct",
        "batch",
    ]
    for term in required_terms:
        assert term in raw, f"expected {term!r} in {PORTABLE_SKILL}"


def test_nanoclaw_add_superaligned_skill_md() -> None:
    raw = _assert_clean_skill(NANOCLAW_SKILL, "add-superaligned")
    required_terms = [
        "NanoClaw",
        "host.docker.internal",
        "SUPERALIGNED_URL",
        "SUPERALIGNED_ACLP_URL",
        "SUPERALIGNED_TOKEN",
        "mcpServers",
        "Claude Agent SDK",
        "UserPromptSubmit",
        "PreCompact",
        "context.compaction.requested",
        "SessionEnd",
        "Verification",
    ]
    for term in required_terms:
        assert term in raw, f"expected {term!r} in {NANOCLAW_SKILL}"
