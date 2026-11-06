import json
import os
import sys
import time

record, mode = sys.argv[1], sys.argv[2]
once = record + ".once"
if mode == "malformed-once":
    mode = "ok" if os.path.exists(once) else "malformed"
    open(once, "a").close()


def log(msg):
    with open(record, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")


def send(msg):
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    msg = json.loads(line)
    log(msg)
    method, rid, params = msg.get("method"), msg.get("id"), msg.get("params", {})
    if method == "initialize":
        offered = params["capabilities"]["profiles"]
        send({"jsonrpc": "2.0", "id": rid, "result": {
            "version": "0.1", "server": {"id": "memory", "name": "Memory"},
            "profiles": [] if mode == "noevents" else [p for p in offered if p == "events-v1"],
            "limits": {"max_frame_bytes": 1048576, "max_inflight_resolves": 4}}})
    elif method == "context/resolve":
        scope = params["scope"]
        if mode == "hang":
            continue
        if mode == "malformed":
            sys.stdout.write('{"jsonrpc":"2.0","id":"x","id":"y"}\n')
            sys.stdout.flush()
            continue
        if mode == "error":
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32603, "message": "boom"}})
            continue
        items = [{"id": "m1", "content": "Deploy with make ship.", "scope": scope}]
        if mode == "mixed":
            items += [{"id": "m2", "content": "a", "scope": scope}, {"id": "m2", "content": "b", "scope": scope},
                      {"id": "m3", "content": "c", "scope": {"kind": "project", "id": "other"}}]
        if mode == "empty":
            items = []
        send({"jsonrpc": "2.0", "id": rid, "result": {"items": items}})

if mode == "stubborn":
    time.sleep(60)
