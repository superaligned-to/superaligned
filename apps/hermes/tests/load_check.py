import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

SRC = Path(__file__).resolve().parent.parent / "memory"


def main() -> int:
    home = Path(tempfile.mkdtemp(prefix="hermes-home-"))
    os.environ["HERMES_HOME"] = str(home)
    shutil.copytree(SRC, home / "plugins" / "memory", ignore=shutil.ignore_patterns("__pycache__"))

    from agent.memory_provider import MemoryProvider
    from plugins.memory import find_provider_dir, load_memory_provider

    assert find_provider_dir("memory") == home / "plugins" / "memory", find_provider_dir("memory")
    provider = load_memory_provider("memory")
    assert isinstance(provider, MemoryProvider), provider
    assert provider.name == "memory"
    assert provider.is_available() is False
    cfg = {"installation_id": "hermes-ci", "namespace": "team", "command": sys.executable,
           "args": ["-c", ""], "env": {}, "timeout_ms": 6000}
    (home / "memory.json").write_text(json.dumps(cfg))
    assert provider.is_available() is True
    (home / "memory.json").unlink()
    assert provider.is_available() is False
    second = load_memory_provider("memory")
    assert second is not provider
    print("memory provider loads and is_available follows memory.json")
    return 0


if __name__ == "__main__":
    sys.exit(main())
