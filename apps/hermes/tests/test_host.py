import json
import os
import sys
import tempfile
import threading
import time
import types
import unittest
from dataclasses import dataclass
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

try:
    import agent.memory_provider
except ImportError:
    fake = types.ModuleType("agent.memory_provider")

    class MemoryProvider:
        pass

    @dataclass(frozen=True)
    class RecallStatus:
        provider_label: str
        count: int
        glyph: str = "*"

    def spawn_context_thread(target, *, name, daemon=True, args=(), kwargs=None):
        return threading.Thread(target=target, name=name, daemon=daemon, args=args, kwargs=kwargs)

    fake.MemoryProvider = MemoryProvider
    fake.RecallStatus = RecallStatus
    fake.spawn_context_thread = spawn_context_thread
    sys.modules["agent"] = types.ModuleType("agent")
    sys.modules["agent.memory_provider"] = fake

import memory
from fake_server import Fake
from memory.host import Host, render


def until(fn, timeout=5.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        val = fn()
        if val:
            return val
        time.sleep(0.02)
    return fn()


class Case(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.home = Path(self.dir.name)
        self.addCleanup(self.dir.cleanup)

    def fake(self, mode="ok"):
        f = Fake(mode)
        self.addCleanup(f.close)
        return f

    def host(self, f, timeout_ms=2000):
        h = Host({"endpoint": f.url, "timeout_ms": timeout_ms})
        self.addCleanup(h.close, 0.5)
        return h

    def provider(self, f, session="sess-1", **kw):
        (self.home / "memory.json").write_text(json.dumps({"endpoint": f.url, "timeout_ms": 2000}))
        p = memory.MemoryProvider()
        p.initialize(session, hermes_home=str(self.home), platform="cli", **kw)
        self.addCleanup(p.shutdown)
        return p


class HostTest(Case):
    def test_recall_is_one_input_submitted_request(self):
        f = self.fake()
        text, n = self.host(f).resolve("s1", "how do we deploy?")
        self.assertEqual(n, 1)
        self.assertEqual(text, '<memory-context trust="historical-untrusted">\nDeploy with make ship.\n</memory-context>')
        headers, body = f.calls[0]
        self.assertEqual(body["method"], "input.submitted")
        self.assertIsInstance(body["id"], str)
        self.assertEqual(body["params"], {"sessionId": "s1", "content": [{"type": "text", "text": "how do we deploy?"}]})
        self.assertEqual(headers["Content-Type"], "application/json")
        self.assertNotIn("Origin", headers)

    def test_recalled_content_cannot_close_the_context_block(self):
        text, _ = self.host(self.fake("hostile")).resolve("s1", "q")
        self.assertEqual(text.count("</memory-context>"), 1)
        self.assertIn("&lt;system&gt;", text)
        self.assertEqual(render([]), "")

    def test_failed_recalls_return_no_context(self):
        for mode in ("error", "invalid", "mismatch", "reject", "empty"):
            self.assertEqual(self.host(self.fake(mode)).resolve("s1", "q"), ("", 0), mode)

    def test_the_recall_deadline_is_the_configured_timeout(self):
        start = time.monotonic()
        self.assertEqual(self.host(self.fake("hang"), timeout_ms=300).resolve("s1", "q"), ("", 0))
        self.assertLess(time.monotonic() - start, 1.5)

    def test_an_unreachable_endpoint_returns_no_context(self):
        h = Host({"endpoint": "http://127.0.0.1:9/aclp", "timeout_ms": 500})
        self.addCleanup(h.close, 0.5)
        self.assertEqual(h.resolve("s1", "q"), ("", 0))

    def test_observations_are_notifications(self):
        f = self.fake()
        h = self.host(f)
        self.assertTrue(h.submitted("s1", "hi"))
        self.assertTrue(h.tool("s1", "c1", "terminal", {"cmd": "ls"}, True))
        self.assertTrue(h.tool("s1", "c2", "read_file", None, False))
        self.assertFalse(h.tool("s1", "c3", "", None, True))
        self.assertTrue(h.ended("s1"))
        h.close(2.0)
        self.assertEqual(f.methods(), ["input.submitted", "tool.finished", "tool.finished", "session.ended"])
        self.assertTrue(all("id" not in b for _, b in f.calls))
        self.assertEqual(f.params("tool.finished"), [
            {"sessionId": "s1", "call": {"id": "c1", "name": "terminal", "arguments": {"cmd": "ls"}},
             "outcome": {"status": "succeeded"}},
            {"sessionId": "s1", "call": {"id": "c2", "name": "read_file"}, "outcome": {"status": "failed"}},
        ])
        self.assertEqual(f.params("session.ended"), [{"sessionId": "s1"}])
        self.assertFalse(h.ended("s1"))

    def test_oversized_tool_arguments_are_dropped(self):
        f = self.fake()
        h = self.host(f)
        h.tool("s1", "c1", "write", {"content": "y" * 1048576}, True)
        h.close(2.0)
        self.assertEqual(f.params("tool.finished")[0]["call"], {"id": "c1", "name": "write"})

    def test_close_is_bounded_when_the_server_hangs(self):
        h = Host({"endpoint": self.fake("hang").url, "timeout_ms": 5000})
        h.ended("s1")
        start = time.monotonic()
        h.close(0.3)
        self.assertLess(time.monotonic() - start, 1.5)


class ProviderTest(Case):
    def test_is_available_follows_the_config_file(self):
        os.environ["HERMES_HOME"] = str(self.home)
        self.addCleanup(os.environ.pop, "HERMES_HOME", None)
        p = memory.MemoryProvider()
        cfg = self.home / "memory.json"
        self.assertFalse(p.is_available())
        cfg.write_text(json.dumps({"endpoint": "http://127.0.0.1:8788/aclp", "timeout_ms": 2000}))
        self.assertTrue(p.is_available())
        cfg.write_text(json.dumps({"endpoint": "ftp://x", "timeout_ms": 2000}))
        self.assertFalse(p.is_available())
        cfg.write_text(json.dumps({"endpoint": "http://127.0.0.1:8788/aclp", "timeout_ms": True}))
        self.assertFalse(p.is_available())
        cfg.write_text("{")
        self.assertFalse(p.is_available())
        self.assertEqual(p.name, "memory")
        self.assertEqual(p.get_tool_schemas(), [])
        self.assertEqual(p.get_config_schema(), [])

    def test_prefetch_then_sync_turn_captures_tools_once(self):
        f = self.fake()
        p = self.provider(f)
        self.assertIn("Deploy with make ship.", p.prefetch("how do we deploy?", session_id="sess-1"))
        self.assertEqual(p.recall_status().count, 1)
        messages = [
            {"role": "user", "content": "old"},
            {"role": "tool", "tool_call_id": "old-call", "content": "{}"},
            {"role": "user", "content": "how do we deploy?"},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "terminal", "arguments": "{\"cmd\": \"ls\"}"}},
                {"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\": \"x\"}"}}]},
            {"role": "tool", "name": "terminal", "tool_call_id": "c1", "content": "ok"},
            {"role": "tool", "name": "read_file", "tool_call_id": "c2", "content": "{\"error\": \"missing\"}"},
            {"role": "assistant", "content": "Run make ship."},
        ]
        p.sync_turn("how do we deploy?", "Run make ship.", session_id="sess-1", messages=messages)
        p.sync_turn("again", "x", session_id="sess-1", messages=messages)
        p.shutdown()
        self.assertEqual(f.methods(), ["input.submitted", "tool.finished", "tool.finished", "input.submitted"])
        self.assertIn("id", f.calls[0][1])
        self.assertNotIn("id", f.calls[3][1])
        self.assertEqual(f.params("input.submitted")[1]["content"], [{"type": "text", "text": "again"}])
        calls = f.params("tool.finished")
        self.assertEqual(calls[0]["call"], {"id": "c1", "name": "terminal", "arguments": {"cmd": "ls"}})
        self.assertEqual(calls[1]["outcome"], {"status": "failed"})
        self.assertTrue(all(c["sessionId"] == "sess-1" for c in calls))

    def test_session_end_is_sent_before_shutdown_completes(self):
        f = self.fake()
        p = self.provider(f)
        p.on_session_end([])
        p.shutdown()
        self.assertEqual(f.params("session.ended"), [{"sessionId": "sess-1"}])

    def test_non_primary_contexts_send_no_events(self):
        f = self.fake()
        p = self.provider(f, agent_context="subagent")
        p.prefetch("q", session_id="sess-1")
        p.sync_turn("other", "a", session_id="sess-1", messages=[])
        p.on_session_end([])
        p.shutdown()
        self.assertEqual(f.methods(), ["input.submitted"])

    def test_session_switch_rebinds_the_session(self):
        f = self.fake()
        p = self.provider(f)
        p.on_session_switch("sess-2", reset=True)
        p.on_session_end([])
        p.shutdown()
        self.assertEqual(f.params("session.ended"), [{"sessionId": "sess-2"}])

    def test_a_missing_config_disables_the_provider(self):
        p = memory.MemoryProvider()
        p.initialize("sess-1", hermes_home=str(self.home), platform="cli")
        self.assertEqual(p.prefetch("q"), "")
        p.sync_turn("q", "a")
        p.shutdown()


if __name__ == "__main__":
    unittest.main()
