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
from memory.host import Host, ProtocolError, decode

SERVER = str(HERE / "fake_server.py")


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
        self.record = str(self.home / "frames.jsonl")
        self.addCleanup(self.dir.cleanup)

    def track(self, h):
        self.addCleanup(h.close, 0.5)
        return h

    def cfg(self, mode="ok", timeout_ms=2000):
        return {"installation_id": "hermes-test", "namespace": "team", "command": sys.executable,
                "args": [SERVER, self.record, mode], "env": {}, "timeout_ms": timeout_ms}

    def host(self, mode="ok", timeout_ms=2000):
        return self.track(Host(self.cfg(mode, timeout_ms)))

    def write_cfg(self, mode="ok", timeout_ms=2000):
        (self.home / "memory.json").write_text(json.dumps(self.cfg(mode, timeout_ms)))

    def provider(self, mode="ok", timeout_ms=2000, session="sess-1", **kw):
        self.write_cfg(mode, timeout_ms)
        p = memory.MemoryProvider()
        p.initialize(session, hermes_home=str(self.home), platform="cli", **kw)
        self.addCleanup(p.shutdown)
        return p

    def frames(self):
        try:
            lines = Path(self.record).read_text().splitlines()
        except FileNotFoundError:
            return []
        return [json.loads(x) for x in lines]

    def of(self, method):
        return [f for f in self.frames() if f.get("method") == method]

    def events(self):
        return [f["params"]["event"] for f in self.of("events/notify")]


class DecodeTest(unittest.TestCase):
    def test_rejects_duplicate_keys_non_finite_numbers_and_bad_envelopes(self):
        for raw in (b'{"jsonrpc":"2.0","id":"a","id":"b","result":{}}',
                    b'{"jsonrpc":"2.0","id":"a","result":NaN}',
                    b'{"jsonrpc":"2.0","id":"a","result":1e999}',
                    b'{"jsonrpc":"2.0","id":1,"result":{}}',
                    b'{"jsonrpc":"2.0","id":"a","result":{},"extra":1}',
                    b'{"jsonrpc":"2.0","id":"a","error":{"code":1,"message":"x","data":{"reason":"r","more":1}}}',
                    b'\xff',
                    b'[]'):
            with self.assertRaises(ProtocolError, msg=raw):
                decode(raw)
        self.assertEqual(decode(b'{"jsonrpc":"2.0","id":"a","result":{"x":1.5}}')["result"], {"x": 1.5})


class HostTest(Case):
    def test_negotiation_offers_events_v1_with_the_memory_grants(self):
        h = self.host()
        self.assertTrue(h.connect())
        self.assertTrue(h.events)
        init = self.of("initialize")[0]
        p = init["params"]
        self.assertEqual(p["versions"], ["0.1"])
        self.assertEqual(p["installation_id"], "hermes-test")
        self.assertEqual(p["capabilities"], {"boundaries": ["model.before_request"], "profiles": ["events-v1"],
                                             "residency": "append_only"})
        self.assertEqual(p["grants"], {"events": ["message.received", "tool.completed", "session.ended"],
                                       "input_fields": ["current_task", "message_text", "tool_name",
                                                        "tool_arguments"],
                                       "scopes": [{"kind": "project", "id": "team"}]})
        self.assertIsInstance(init["id"], str)

    def test_a_server_without_events_v1_gets_no_events(self):
        h = self.host("noevents")
        self.assertTrue(h.connect())
        self.assertFalse(h.event("s1", "message.received", {"message_text": "hi"}))
        self.assertEqual(self.of("events/notify"), [])

    def test_resolve_deadline_abandons_with_an_aborted_receipt(self):
        h = self.host("hang", timeout_ms=300)
        start = time.monotonic()
        self.assertEqual(h.resolve("s1", "how do we deploy?"), ("", 0))
        self.assertLess(time.monotonic() - start, 2.0)
        receipts = until(lambda: self.of("context/receipt"))
        self.assertEqual(receipts[0]["params"]["outcome"], "aborted")
        self.assertEqual(receipts[0]["params"]["items"], [])
        self.assertEqual(receipts[0]["params"]["resolve_request_id"], self.of("context/resolve")[0]["id"])

    def test_the_deadline_covers_spawn_and_initialize(self):
        h = self.host("ok", timeout_ms=1)
        self.assertEqual(h.resolve("s1", "q"), ("", 0))
        self.assertEqual(self.of("context/resolve"), [])

    def test_invalid_items_are_rejected_and_reported(self):
        h = self.host("mixed")
        text, n = h.resolve("s1", "q")
        self.assertEqual(n, 1)
        self.assertIn("Deploy with make ship.", text)
        h.settle("dispatched")
        items = until(lambda: self.of("context/receipt"))[0]["params"]["items"]
        self.assertEqual(items, [{"id": "m1", "status": "included"},
                                 {"response_index": 1, "status": "rejected", "reason": "invalid"},
                                 {"response_index": 2, "status": "rejected", "reason": "invalid"},
                                 {"id": "m3", "status": "rejected", "reason": "scope"}])

    def test_an_error_reply_settles_as_no_context_once_dispatched(self):
        h = self.host("error")
        self.assertEqual(h.resolve("s1", "q"), ("", 0))
        h.settle("dispatched")
        self.assertEqual(until(lambda: self.of("context/receipt"))[0]["params"]["outcome"], "no_context")

    def test_malformed_frame_closes_and_the_next_resolve_respawns(self):
        h = self.host("malformed-once")
        self.assertEqual(h.resolve("s1", "q"), ("", 0))
        first = h.conn
        self.assertTrue(first.closed)
        self.assertIn("malformed", first.reason)
        text, n = h.resolve("s1", "q")
        self.assertEqual(n, 1)
        self.assertIsNot(h.conn, first)
        ids = [f["params"]["connection_id"] for f in self.of("initialize")]
        self.assertEqual(len(set(ids)), 2)

    def test_event_ids_are_unique_and_sequences_increase_per_session(self):
        h = self.host()
        self.assertTrue(h.connect())
        for i in range(5):
            h.event("a", "message.received", {"message_text": str(i)})
            h.event("b", "message.received", {"message_text": str(i)})
        evs = until(lambda: len(self.events()) == 10 and self.events())
        self.assertEqual(len({e["event_id"] for e in evs}), 10)
        for sid in ("a", "b"):
            seqs = [e["sequence"] for e in evs if e["session_id"] == sid]
            self.assertEqual(seqs, sorted(seqs))
            self.assertEqual(len(set(seqs)), 5)

    def test_ungranted_fields_and_events_are_dropped(self):
        h = self.host()
        self.assertTrue(h.connect())
        self.assertFalse(h.event("a", "tool.started", {}, "t1"))
        h.event("a", "tool.completed", {"outcome": "success", "tool_result": "secret", "tool_name": "x"}, "t1")
        ev = until(lambda: self.events())[0]
        self.assertEqual(ev["data"], {"outcome": "success", "tool_name": "x"})

    def test_oversized_tool_arguments_are_dropped_with_a_byte_limit_truncation(self):
        h = self.track(Host(self.cfg(), limits={"max_frame_bytes": 4096, "max_inflight_resolves": 4}))
        self.assertTrue(h.connect())
        h.event("a", "tool.completed", {"outcome": "success", "tool_name": "x", "tool_arguments": "y" * 8000}, "t1")
        ev = until(lambda: self.events())[0]
        self.assertEqual(ev["data"], {"outcome": "success", "tool_name": "x"})
        self.assertEqual(ev["truncations"], [{"field": "tool_arguments", "reason": "byte_limit"}])

    def test_shutdown_is_bounded_when_the_server_ignores_eof(self):
        h = Host(self.cfg("stubborn"))
        self.assertTrue(h.connect())
        proc = h.conn._proc
        start = time.monotonic()
        h.close(0.5)
        self.assertLess(time.monotonic() - start, 3.0)
        self.assertIsNotNone(proc.poll())


class ProviderTest(Case):
    def test_is_available_follows_the_config_file(self):
        os.environ["HERMES_HOME"] = str(self.home)
        self.addCleanup(os.environ.pop, "HERMES_HOME", None)
        p = memory.MemoryProvider()
        self.assertFalse(p.is_available())
        self.write_cfg()
        self.assertTrue(p.is_available())
        (self.home / "memory.json").write_text(json.dumps({**self.cfg(), "command": str(self.home / "nope")}))
        self.assertFalse(p.is_available())
        (self.home / "memory.json").write_text("{")
        self.assertFalse(p.is_available())
        self.assertEqual(p.name, "memory")
        self.assertEqual(p.get_tool_schemas(), [])
        self.assertEqual(p.get_config_schema(), [])

    def test_prefetch_then_sync_turn_dispatches_and_captures_the_turn(self):
        p = self.provider()
        text = p.prefetch("how do we deploy?", session_id="sess-1")
        self.assertIn("Deploy with make ship.", text)
        self.assertEqual(p.recall_status().count, 1)
        resolve = self.of("context/resolve")[0]["params"]
        self.assertEqual(resolve["input"], {"current_task": "how do we deploy?"})
        self.assertEqual(resolve["session_id"], "sess-1")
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
        receipt = until(lambda: self.of("context/receipt"))[0]["params"]
        self.assertEqual(receipt["outcome"], "dispatched")
        self.assertEqual(receipt["items"], [{"id": "m1", "status": "included"}])
        self.assertEqual(receipt["model_request_id"], resolve["model_request_id"])
        evs = until(lambda: len(self.events()) == 3 and self.events())
        self.assertEqual([e["type"] for e in evs], ["message.received", "tool.completed", "tool.completed"])
        self.assertEqual(evs[0]["data"], {"message_text": "how do we deploy?"})
        self.assertEqual(evs[1]["tool_call_id"], "c1")
        self.assertEqual(evs[1]["data"], {"outcome": "success", "tool_name": "terminal",
                                          "tool_arguments": {"cmd": "ls"}})
        self.assertEqual(evs[2]["data"]["outcome"], "failure")
        self.assertTrue(all(e["session_id"] == "sess-1" for e in evs))
        p.sync_turn("again", "x", session_id="sess-1", messages=messages)
        self.assertEqual(len(until(lambda: len(self.events()) == 4 and self.events())), 4)

    def test_a_second_prefetch_settles_the_first_as_unknown(self):
        p = self.provider()
        p.prefetch("one", session_id="sess-1")
        p.prefetch("two", session_id="sess-1")
        receipt = until(lambda: self.of("context/receipt"))[0]["params"]
        self.assertEqual(receipt["outcome"], "unknown")
        self.assertEqual(receipt["items"], [{"id": "m1", "status": "unknown"}])

    def test_shutdown_settles_a_pending_receipt_as_unknown_and_ends_the_bridge(self):
        p = self.provider()
        p.prefetch("one", session_id="sess-1")
        proc = p._host.conn._proc
        p.on_session_end([])
        p.shutdown()
        self.assertIsNotNone(proc.poll())
        self.assertEqual(self.of("context/receipt")[0]["params"]["outcome"], "unknown")
        self.assertEqual(self.events()[-1]["type"], "session.ended")
        self.assertEqual(self.events()[-1]["session_id"], "sess-1")

    def test_non_primary_contexts_send_no_events(self):
        p = self.provider(agent_context="subagent")
        p.prefetch("q", session_id="sess-1")
        p.sync_turn("q", "a", session_id="sess-1", messages=[])
        p.on_session_end([])
        until(lambda: self.of("context/receipt"))
        self.assertEqual(self.events(), [])

    def test_session_switch_rebinds_the_session(self):
        p = self.provider()
        p.on_session_switch("sess-2", reset=True)
        p.on_session_end([])
        self.assertEqual(until(lambda: self.events())[0]["session_id"], "sess-2")


if __name__ == "__main__":
    unittest.main()
