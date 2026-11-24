# pyright: basic
from __future__ import annotations

import asyncio
import os
import runpy
import socket
import subprocess
import time
from collections.abc import Iterator
from pathlib import Path

import httpx
import pytest
from tests.conftest import ROOT

import bfm

LIVE_BIN = os.environ.get("BFM_LIVE_BIN")
LIVE_DB = os.environ.get("BFM_LIVE_DATABASE_URL")

pytestmark = [
    pytest.mark.live,
    pytest.mark.skipif(
        not LIVE_BIN, reason="set BFM_LIVE_BIN to a bfm binary to run the live lane"
    ),
    pytest.mark.skipif(
        not LIVE_DB,
        reason="set BFM_LIVE_DATABASE_URL to a PostgreSQL database to run the live lane",
    ),
]


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@pytest.fixture(scope="module")
def server(tmp_path_factory: pytest.TempPathFactory) -> Iterator[str]:
    root = tmp_path_factory.mktemp("bfm-live")
    port, aclp = free_port(), free_port()
    sep = "&" if "?" in (LIVE_DB or "") else "?"
    config = root / "bfm.toml"
    config.write_text(
        f'data_dir = "{root / "data"}"\n'
        'storage_driver = "postgres"\n'
        f'database_url = "{LIVE_DB}{sep}schema=live_py_{os.getpid()}_{port}"\n'
        'embedding_driver = "none"\n'
        'listen_address = "127.0.0.1"\n'
        f"listen_port = {port}\n"
        f"aclp_listen_port = {aclp}\n"
    )
    config.chmod(0o600)
    home = root / "home"
    home.mkdir()
    log = (root / "serve.log").open("w")
    proc = subprocess.Popen(  # noqa: S603
        [str(LIVE_BIN), "serve", "--config", str(config)],
        env={"HOME": str(home), "PATH": os.environ.get("PATH", "")},
        stdout=log,
        stderr=log,
    )
    base = f"http://127.0.0.1:{port}"
    try:
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                pytest.fail((root / "serve.log").read_text())
            try:
                if httpx.get(f"{base}/v1/health", timeout=2).status_code == 200:
                    break
            except httpx.HTTPError:
                time.sleep(0.3)
        else:
            pytest.fail("the server did not start")
        yield base
    finally:
        proc.terminate()
        proc.wait(timeout=20)
        log.close()


def test_write_then_recall_round_trip(server):
    with bfm.Client(server) as client:
        assert client.health().ok is True
        written = client.memories.write("Use PostgreSQL for the project datastore.", "decision")
        assert written.id
        repeat = client.memories.write("Use PostgreSQL for the project datastore.", "decision")
        assert repeat.duplicate is True
        assert repeat.id == written.id
        recall = client.recalls.run("Which datastore do we use?", with_memories=True, trace=True)
        assert "PostgreSQL" in recall.context
        assert recall.memories is not None
        assert written.id in [m.id for m in recall.memories]
        assert recall.trace is not None

        found = client.memories.search("PostgreSQL")
        assert written.id in [m.id for m in found.items]
        assert client.memories.get(written.id).content.startswith("Use PostgreSQL")
        assert written.id in [m.id for m in client.memories.iter(page_size=1)]

        assert client.recalls.feedback([written.id], "used").accepted == [written.id]
        assert client.recalls.list(summary=True).items

        linked = client.memories.write(
            "PostgreSQL was chosen for its JSON support.",
            "fact",
            sources=[bfm.MemorySource(kind="doc", id="adr-7", quote="jsonb settled it")],
            links=[bfm.MemoryLink(kind="supports", target_id=written.id, weight=0.5)],
        )
        assert linked.id
        patched = client.memories.update(linked.id, {"owner": "platform"})
        assert patched.frontmatter.structured_attributes == {"owner": "platform"}
        assert patched.frontmatter.sources[0].quote == "jsonb settled it"
        assert patched.frontmatter.links[0].target_id == written.id
        assert client.memories.update(linked.id, {"owner": None}).frontmatter.attribute_edits
        back = [bfm.MemoryLink(kind="elaborates", target_id=linked.id)]
        cycle = client.memories.link(written.id, back)
        assert [link.target_id for link in cycle.frontmatter.links] == [linked.id]
        assert client.memories.link(written.id, back).frontmatter.links == cycle.frontmatter.links

        assert client.memories.forget(written.id).forgotten is True
        after = client.recalls.run("Which datastore do we use?", with_memories=True)
        assert written.id not in [m.id for m in after.memories or []]


def test_the_async_client_round_trips_too(server):
    async def main() -> None:
        async with bfm.AsyncClient(server) as client:
            written = await client.memories.write("Deploys run on Fridays.", "fact")
            recall = await client.recalls.run("When do deploys run?", with_memories=True)
            assert written.id in [m.id for m in recall.memories or []]

    asyncio.run(main())


def test_ingest_accepts_items_and_errors_carry_the_server_code(server):
    with bfm.Client(server) as client:
        result = client.ingest.send(
            [
                bfm.IngestItem(
                    source="ci",
                    kind="event",
                    external_id="b77",
                    payload={"text": "build 77 passed"},
                ),
                bfm.IngestItem(
                    source="ci", kind="event", external_id="b77", payload={"text": "again"}
                ),
            ]
        )
        assert result.accepted + result.duplicate == 2
        with pytest.raises(bfm.NotFoundError) as info:
            client.memories.get("mem-000000000000000000000000")
        assert info.value.status == 404
        with pytest.raises(bfm.InvalidRequestError):
            client.memories.list(limit=-5)


def test_the_documented_examples_run_against_a_real_server(server, monkeypatch):
    for name in ("recall.py", "recall_async.py"):
        for cls_name in ("Client", "AsyncClient"):
            original = getattr(bfm, cls_name)

            def rebased(base_url, *args, _original=original, **kwargs):
                return _original(server, *args, **kwargs)

            monkeypatch.setattr(bfm, cls_name, rebased)
        runpy.run_path(str(Path(ROOT / "examples" / name)), run_name="__main__")
        monkeypatch.undo()
