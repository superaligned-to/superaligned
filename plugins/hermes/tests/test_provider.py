from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import threading
import types
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
TOKEN = "test-token"


def stub(name: str, **attrs: Any) -> None:
    mod = types.ModuleType(name)
    vars(mod).update(attrs)
    sys.modules[name] = mod


def load_plugin() -> types.ModuleType:
    stub("agent")
    stub(
        "agent.memory_provider",
        MemoryProvider=object,
        RecallStatus=types.SimpleNamespace,
        is_trivial_prompt=lambda text: not text.strip(),
        spawn_context_thread=lambda fn, name: threading.Thread(target=fn, name=name),
    )
    stub("agent.secret_scope", get_secret=lambda key: TOKEN)
    spec = importlib.util.spec_from_file_location(
        "superaligned_hermes", ROOT / "__init__.py", submodule_search_locations=[str(ROOT)]
    )
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


plugin = load_plugin()


class Engine:
    def __init__(self) -> None:
        self.answers: list[tuple[int, dict[str, Any]]] = []
        self.seen: list[tuple[str, str, Any]] = []
        self.tokens: list[str | None] = []
        engine = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self) -> None:
                raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                engine.seen.append((self.command, self.path, json.loads(raw or b"null")))
                engine.tokens.append(self.headers.get("Authorization"))
                status, answer = engine.answers.pop(0) if engine.answers else (500, {})
                body = json.dumps(answer).encode()
                self.send_response(status)
                if status == 302:
                    self.send_header("Location", f"{engine.url}/elsewhere")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            do_GET = do_POST

            def log_message(self, *args: Any) -> None:
                return None

        self._server = HTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self._server.server_port}"
        self._thread = threading.Thread(target=self._server.serve_forever, args=(0.01,))
        self._thread.start()

    def stop(self) -> None:
        self._server.shutdown()
        self._thread.join()
        self._server.server_close()

    def answer(self, *results: dict[str, Any]) -> None:
        self.answers.append((200, {"results": list(results)}))


def apply(*operations: dict[str, Any]) -> tuple[str, str, dict[str, Any]]:
    body = {"operations": list(operations), "agent": "hermes", "session_key": "ses-1"}
    return ("POST", "/v1/graphs/work/apply", body)


def correction(old: str, content: str) -> tuple[str, str, dict[str, Any]]:
    return apply(
        {
            "op": "write",
            "content": content,
            "origin": "explicit",
            "ref_id": "c1",
            "category": "correction",
            "status": "active",
            "supersedes": [old],
            "supersession_cause": "correction",
            "retraction_reason": "corrected by newer memory",
        },
        {"op": "add_edge", "type": "corrects", "from": "c1", "to": old},
    )


def retraction(old: str) -> tuple[str, str, dict[str, Any]]:
    return apply({"op": "retract", "target_id": old, "cause": "correction"})


class ProviderTest(unittest.TestCase):
    def setUp(self) -> None:
        self.engine = Engine()
        self.addCleanup(self.engine.stop)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.repo = self.home / "shop"
        (self.repo / ".git").mkdir(parents=True)
        (self.repo / "src").mkdir()

    def call(self, tool: str, args: dict[str, Any], **session: Any) -> dict[str, Any]:
        provider = plugin.SuperalignedMemoryProvider()
        provider.save_config({"url": self.engine.url, "graph": "work"}, str(self.home))
        provider.initialize("ses-1", hermes_home=str(self.home), **session)
        return json.loads(provider.handle_tool_call(tool, args))

    def correct(self, **session: Any) -> dict[str, Any]:
        args = {"id": "mem-old", "content": "The API listens on 8787."}
        return self.call("superaligned_correct", args, **session)

    def test_remember_saves_one_memory(self) -> None:
        self.engine.answer({"kind": "written", "id": "mem-new", "superseded_ids": []})
        args = {"content": " Deploys run on Friday. ", "type": "decision"}
        got = self.call("superaligned_remember", args, cwd=str(self.repo))
        self.assertEqual(got, {"result": "written", "id": "mem-new"})
        write = {
            "op": "write",
            "content": "Deploys run on Friday.",
            "origin": "explicit",
            "category": "decision",
            "condition": "if_absent_by_hash",
        }
        self.assertEqual(self.engine.seen, [apply(write)])
        self.assertEqual(self.engine.tokens, [f"Bearer {TOKEN}"])

    def test_a_project_memory_names_the_repository(self) -> None:
        self.engine.answer({"kind": "written", "id": "mem-new", "superseded_ids": []})
        args = {"content": "Tests need Node 26.", "this_project_only": True}
        self.call("superaligned_remember", args, cwd=str(self.repo / "src"))
        self.assertEqual(self.engine.seen[0][2]["operations"][0]["workspace"], "shop")

    def test_a_project_memory_outside_a_repository_is_not_sent(self) -> None:
        args = {"content": "Tests need Node 26.", "this_project_only": True}
        got = self.call("superaligned_remember", args, cwd=str(self.home))
        self.assertEqual(got, {"error": "this conversation is not in a repository"})
        self.assertEqual(self.engine.seen, [])

    def test_remember_names_the_memory_that_already_says_it(self) -> None:
        self.engine.answer({"kind": "deduplicated", "kept_id": "mem-kept"})
        got = self.call("superaligned_remember", {"content": "Deploys run on Friday."})
        self.assertEqual(got, {"result": "deduplicated", "id": "mem-kept"})

    def test_correct_replaces_the_old_memory(self) -> None:
        self.engine.answer({"kind": "written", "id": "mem-new", "superseded_ids": ["mem-old"]})
        self.assertEqual(self.correct(), {"result": "written", "id": "mem-new"})
        self.assertEqual(self.engine.seen, [correction("mem-old", "The API listens on 8787.")])

    def test_correct_to_the_text_of_another_memory_retracts_the_old_one(self) -> None:
        self.engine.answer({"kind": "deduplicated", "kept_id": "mem-kept"})
        self.engine.answer({"kind": "retracted", "id": "mem-old", "replay": False})
        self.assertEqual(self.correct(), {"result": "deduplicated", "id": "mem-kept"})
        self.assertEqual(
            self.engine.seen,
            [correction("mem-old", "The API listens on 8787."), retraction("mem-old")],
        )

    def test_correct_to_its_own_text_keeps_the_memory(self) -> None:
        self.engine.answer({"kind": "deduplicated", "kept_id": "mem-old"})
        self.engine.answer({"kind": "retracted", "id": "mem-old", "replay": False})
        got = self.correct()
        self.assertEqual(self.engine.seen, [correction("mem-old", "The API listens on 8787.")])
        self.assertEqual(got, {"result": "deduplicated", "id": "mem-old"})

    def test_correct_accepts_that_the_old_memory_is_already_replaced(self) -> None:
        self.engine.answer({"kind": "deduplicated", "kept_id": "mem-kept"})
        self.engine.answers.append((409, {"error": "already replaced"}))
        self.assertEqual(self.correct(), {"result": "deduplicated", "id": "mem-kept"})

    def test_correct_reports_when_the_old_memory_stays(self) -> None:
        self.engine.answer({"kind": "deduplicated", "kept_id": "mem-kept"})
        self.engine.answers.append((503, {}))
        self.assertEqual(self.correct(), {"error": "Superaligned answered with HTTP 503"})

    def test_background_runs_save_nothing(self) -> None:
        want = {"error": "memories are not saved from background runs"}
        self.assertEqual(self.correct(agent_context="cron"), want)
        got = self.call("superaligned_remember", {"content": "x"}, agent_context="cron")
        self.assertEqual(got, want)
        self.assertEqual(self.engine.seen, [])

    def test_a_redirect_is_refused(self) -> None:
        self.engine.answers.append((302, {}))
        self.assertEqual(self.correct(), {"error": "Superaligned answered with HTTP 302"})
        self.assertEqual(len(self.engine.seen), 1)

    def test_a_refused_token_is_reported(self) -> None:
        self.engine.answers.append((401, {}))
        self.assertEqual(self.correct(), {"error": "Superaligned refused the token"})

    def test_a_token_in_the_url_is_refused(self) -> None:
        with self.assertRaisesRegex(ValueError, "SUPERALIGNED_TOKEN"):
            plugin.valid_url("https://user:secret@platform.superaligned.to")


if __name__ == "__main__":
    unittest.main()
