import json
import os
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import test_host  # noqa: F401  installs the fake agent.memory_provider when Hermes is absent

import memory

BIN = os.environ.get("MEMORY_BIN", "")


class Stub(BaseHTTPRequestHandler):
    calls: list = []

    def log_message(self, *_):
        pass

    def do_GET(self):
        self.send_response(404)
        self.send_header("content-length", "0")
        self.end_headers()

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        params = body.get("params", {})
        name, args = params.get("name"), params.get("arguments", {})
        Stub.calls.append((name, args))
        if name == "recall_run":
            text = {"includedMemories": [{"id": "m1"}]}
        elif name == "memory_get_many":
            text = {"memories": [{"id": "m1", "content": "Deploy with make ship."}], "missing": []}
        else:
            text = {"ok": True}
        out = json.dumps({"jsonrpc": "2.0", "id": body.get("id"),
                          "result": {"content": [{"type": "text", "text": json.dumps(text)}]}}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)


@unittest.skipUnless(BIN, "set MEMORY_BIN to a built memory binary")
class BridgeTest(unittest.TestCase):
    def setUp(self):
        Stub.calls = []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Stub)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        settings = self.home / "harness.json"
        url = f"http://127.0.0.1:{self.server.server_address[1]}"
        settings.write_text(json.dumps({"version": 2, "url": url, "namespace": "team"}))
        (self.home / "memory.json").write_text(json.dumps({
            "installation_id": "hermes-e2e", "namespace": "team", "command": BIN, "args": ["aclp", "serve"],
            "env": {"MEMORY_HARNESS_CONFIG": str(settings)}, "timeout_ms": 6000}))
        self.p = memory.MemoryProvider()
        self.p.initialize("hermes-sess-1", hermes_home=str(self.home), platform="cli")
        self.addCleanup(self.p.shutdown)

    def observed(self):
        return [a for n, a in Stub.calls if n == "turn_observe"]

    def test_prefetch_returns_the_stub_memory_within_the_deadline(self):
        start = time.monotonic()
        text = self.p.prefetch("how do we deploy?", session_id="hermes-sess-1")
        self.assertLess(time.monotonic() - start, 6.0)
        self.assertIn("Deploy with make ship.", text)
        self.assertIn(("recall_run", {"prompt": "how do we deploy?", "namespace": "team", "limit": 8}),
                      [(n, a) for n, a in Stub.calls])

    def test_sync_turn_and_session_end_reach_turn_observe(self):
        if not self.p._host.events:
            self.skipTest("the bridge did not negotiate events-v1")
        self.p.prefetch("how do we deploy?", session_id="hermes-sess-1")
        self.p.sync_turn("how do we deploy?", "make ship", session_id="hermes-sess-1", messages=[])
        obs = test_host.until(self.observed)
        self.assertEqual(obs[0]["namespace"], "team")
        self.assertEqual(obs[0]["sessionKey"], "hermes-sess-1")
        self.p.on_session_end([])
        self.p.shutdown()
        self.assertTrue(any(o.get("flush") is True for o in self.observed()))


if __name__ == "__main__":
    unittest.main()
