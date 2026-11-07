import json
import os
import socket
import subprocess
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path

import test_host  # noqa: F401  installs the fake agent.memory_provider when Hermes is absent

import memory

BIN = os.environ.get("MEMORY_BIN", "")
MEMORY = "The amber renderer deploys behind the copper gateway."


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@unittest.skipUnless(BIN, "set MEMORY_BIN to a built memory binary")
class DaemonTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.port, aclp = free_port(), free_port()
        cfg = self.home / "config.json"
        cfg.write_text(json.dumps({
            "dataDir": str(self.home / "data"), "storageDriver": "filesystem", "embeddingDriver": "none",
            "listenAddress": "127.0.0.1", "listenPort": self.port, "aclpListenPort": aclp,
            "defaultNamespace": "alpha", "namespaces": [{"name": "alpha"}]}))
        cfg.chmod(0o600)
        env = {"PATH": os.environ.get("PATH", ""), "HOME": str(self.home)}
        proc = subprocess.Popen([BIN, "serve", "--config", str(cfg)], env=env,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(proc.wait, 10)
        self.addCleanup(proc.terminate)
        self.assertTrue(test_host.until(lambda: self.listening(aclp), 30), "memory serve did not start")
        (self.home / "memory.json").write_text(json.dumps(
            {"endpoint": f"http://127.0.0.1:{aclp}/aclp", "timeout_ms": 6000}))
        self.tool("memory_write", {"content": MEMORY, "category": "fact"})
        self.p = memory.MemoryProvider()
        self.p.initialize("hermes-sess-1", hermes_home=str(self.home), platform="cli")
        self.addCleanup(self.p.shutdown)

    @staticmethod
    def listening(port):
        try:
            socket.create_connection(("127.0.0.1", port), 0.2).close()
            return True
        except OSError:
            return False

    def tool(self, name, args):
        rpc = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}/mcp", data=json.dumps(rpc).encode(),
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=10) as res:
            return json.loads(json.loads(res.read())["result"]["content"][0]["text"])

    def observed(self):
        res = self.tool("ingest_journal", {"stage": "observed"})
        return [e.get("text") for e in res.get("entries", [])]

    def test_prefetch_recalls_and_the_turn_is_captured(self):
        text = self.p.prefetch("Where does the amber renderer deploy?", session_id="hermes-sess-1")
        self.assertIn(MEMORY, text)
        self.p.sync_turn("Where does the amber renderer deploy?", "behind the gateway", session_id="hermes-sess-1",
                         messages=[{"role": "assistant", "tool_calls": [{"id": "c1", "function": {
                             "name": "Write", "arguments": "{\"file_path\": \"src/gateway.rs\"}"}}]},
                                   {"role": "tool", "tool_call_id": "c1", "content": "ok"}])
        self.p.on_session_end([])
        self.p.shutdown()
        seen = test_host.until(lambda: (lambda t: "Where does the amber renderer deploy?" in t
                                        and any("tool: Write" in (x or "") for x in t) and t)(self.observed()))
        self.assertTrue(seen, self.observed())


if __name__ == "__main__":
    unittest.main()
