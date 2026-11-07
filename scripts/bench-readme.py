#!/usr/bin/env python3
import atexit
import hashlib
import json
import os
import platform
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
BIN = os.path.join(TARGET, "release", "memory")
BENCH = os.path.join(TARGET, "release", "memory-bench")
NODE_ENTRY = os.path.join(ROOT, "apps", "server", "bin", "memory.mjs")
SIZES = [int(x) for x in os.environ.get("BENCH_SIZES", "1000,10000").split(",")]
ROUNDS = int(os.environ.get("BENCH_ROUNDS", "3"))
COUNT = int(os.environ.get("BENCH_COUNT", "500"))
WARMUP = int(os.environ.get("BENCH_WARMUP", "200"))
STARTS = int(os.environ.get("BENCH_STARTS", "10"))
REPEAT = int(os.environ.get("BENCH_REPEAT", "100"))
PORT = int(os.environ.get("BENCH_PORT", "18787"))
NAMESPACES = 5
SEED = os.environ.get("BENCH_SEED", "20261019")
OUT = os.environ.get("BENCH_OUT", os.path.join(ROOT, "docs", "perf", "readme-bench-raw.json"))

ENGINES = {
    "rust": [BIN, "serve"],
    "node": ["node", NODE_ENTRY, "serve"],
}


PROCS = []


def reap():
    for p in PROCS:
        if p.poll() is None:
            p.kill()


atexit.register(reap)


def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit(f"{cmd[:3]} failed: {r.stderr.strip()}")
    return r.stdout.strip()


def host():
    h = {
        "os": platform.platform(),
        "machine": platform.machine(),
        "commit": sh(["git", "-C", ROOT, "rev-parse", "HEAD"]),
        "dirty": bool(sh(["git", "-C", ROOT, "status", "--porcelain", "--untracked-files=no"])),
        "rustc": sh(["rustc", "--version"], cwd=ROOT),
        "node": sh(["node", "--version"]),
    }
    if sys.platform == "darwin":
        h["cpu"] = sh(["sysctl", "-n", "machdep.cpu.brand_string"])
        h["cores"] = int(sh(["sysctl", "-n", "hw.ncpu"]))
        h["ram_bytes"] = int(sh(["sysctl", "-n", "hw.memsize"]))
    else:
        h["cpu"] = platform.processor()
        h["cores"] = os.cpu_count()
        h["ram_bytes"] = os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES")
    h["rust_binary_bytes"] = os.path.getsize(BIN)
    return h


def write_cfg(path, data_dir, tokens, names=()):
    cfg = {
        "dataDir": data_dir,
        "tokenStorePath": tokens,
        "defaultNamespace": "default",
        "namespaces": [
            {"name": x} for x in names if x != "default"
        ],
        "listenAddress": "127.0.0.1",
        "listenPort": PORT,
        "embeddingDriver": "none",
        "graphEnabled": True,
        "llmBaseUrl": "http://127.0.0.1:9/v1",
        "logLevel": "error",
    }
    with open(path, "w") as f:
        json.dump(cfg, f)
    os.chmod(path, 0o600)


def healthy():
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{PORT}/healthz", timeout=1) as r:
            return r.status == 200
    except Exception:
        return False


def rss_kb(pid):
    return int(sh(["ps", "-o", "rss=", "-p", str(pid)]))


def start(engine, cfg):
    env = dict(os.environ, MEMORY_NO_PROMPT="1")
    env.pop("MEMORY_BIN", None)
    t0 = time.perf_counter()
    p = subprocess.Popen(
        ENGINES[engine] + ["--config", cfg],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        env=env,
        cwd=ROOT,
    )
    PROCS.append(p)
    while True:
        if p.poll() is not None:
            raise RuntimeError(f"{engine} exited with {p.returncode}")
        if healthy():
            return p, (time.perf_counter() - t0) * 1000
        if time.perf_counter() - t0 > 30:
            p.kill()
            raise RuntimeError(f"{engine} not healthy in 30s")
        time.sleep(0.005)


def stop(p):
    p.send_signal(signal.SIGTERM)
    try:
        p.wait(10)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()


def recall_body(prompt, ns):
    return ns, json.dumps({"prompt": prompt}).encode()


def post_recall(req_body):
    ns, body = req_body
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}/v1/recalls?namespace={urllib.parse.quote(ns)}",
        data=body,
        headers={"content-type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=30) as r:
        return r.read()


def summ(xs):
    xs = sorted(xs)
    return {"median": statistics.median(xs), "min": xs[0], "max": xs[-1], "n": len(xs)}


def engine_ok(engine, cfg):
    try:
        p, _ = start(engine, cfg)
    except Exception as e:
        return str(e)
    stop(p)
    return None


def bench_size(n, work, engines, raw):
    data = os.path.join(work, f"data-{n}")
    qfile = os.path.join(work, f"queries-{n}.jsonl")
    sh(
        [
            BENCH, "workload", "--out", data, "--seed", SEED, "--memories", str(n),
            "--namespaces", str(NAMESPACES), "--queries", "1000", "--graph", "1",
            "--queries-out", qfile, "--manifest", os.path.join(work, f"manifest-{n}.json"),
        ]
    )
    manifest = json.load(open(os.path.join(work, f"manifest-{n}.json")))
    cfg = os.path.join(work, f"cfg-{n}.json")
    write_cfg(cfg, data, os.path.join(work, "tokens.json"), [x["name"] for x in manifest["namespaces"]])
    res = {"memories": n, "digest": manifest["digest"], "namespaces": manifest["namespaces"], "engines": {}}
    for e in engines:
        res["engines"][e] = {"startup_ms": [], "idle_rss_kb": [], "rounds": [], "load_rss_kb": []}

    for i in range(STARTS):
        order = engines if i % 2 == 0 else engines[::-1]
        for e in order:
            p, ms = start(e, cfg)
            time.sleep(1.0)
            r = rss_kb(p.pid)
            stop(p)
            res["engines"][e]["startup_ms"].append(ms)
            res["engines"][e]["idle_rss_kb"].append(r)

    for rd in range(ROUNDS):
        order = engines if rd % 2 == 0 else engines[::-1]
        for e in order:
            p, _ = start(e, cfg)
            row = {}
            for mode, extra in (("keepalive", []), ("fresh_conn", ["--fresh-conn", "1"])):
                out = sh(
                    [BENCH, "recall", "--target", f"http://127.0.0.1:{PORT}", "--queries", qfile,
                     "--warmup", str(WARMUP), "--count", str(COUNT)] + extra
                )
                row[mode] = json.loads(out)
            res["engines"][e]["load_rss_kb"].append(rss_kb(p.pid))
            stop(p)
            res["engines"][e]["rounds"].append(row)

    qs = [json.loads(l) for l in open(qfile).read().splitlines()]
    picks = [qs[0], qs[len(qs) // 2], qs[-1]]
    for e in engines:
        det = {"queries": [], "restart_identical": True, "within_run_identical": True, "after_first_identical": True, "first_request_differs": 0}
        hashes_run1 = []
        p, _ = start(e, cfg)
        for q in picks:
            body = recall_body(q["prompt"], q["namespace"])
            hs = [hashlib.sha256(post_recall(body)).hexdigest() for _ in range(REPEAT)]
            hashes_run1.append(hs[-1])
            distinct = len(set(hs))
            if hs[0] != hs[1]:
                det["first_request_differs"] = det.get("first_request_differs", 0) + 1
            sample = post_recall(body).decode()
            det["queries"].append(
                {"prompt": q["prompt"], "namespace": q["namespace"], "requests": REPEAT,
                 "distinct_bodies": distinct, "sha256": hs[-1], "body_bytes": len(sample)}
            )
            if distinct != 1:
                det["within_run_identical"] = False
            if len(set(hs[1:])) != 1:
                det["after_first_identical"] = False
        stop(p)
        p, _ = start(e, cfg)
        for q, h1 in zip(picks, hashes_run1):
            h2 = hashlib.sha256(post_recall(recall_body(q["prompt"], q["namespace"]))).hexdigest()
            if h2 != h1:
                det["restart_identical"] = False
        stop(p)
        res["engines"][e]["determinism"] = det
    return res


def main():
    for b in (BIN, BENCH):
        if not os.path.exists(b):
            sys.exit(f"missing {b}: build with cargo build --release --locked -p memory-cli -p memory-bench")
    work = tempfile.mkdtemp(prefix="memory-readme-bench-")
    raw = {"host": host(), "params": {
        "sizes": SIZES, "rounds": ROUNDS, "count": COUNT, "warmup": WARMUP, "starts": STARTS,
        "repeat": REPEAT, "namespaces": NAMESPACES, "seed": SEED}, "results": []}
    try:
        engines = ["rust"]
        probe_cfg = os.path.join(work, "probe.json")
        os.makedirs(os.path.join(work, "probe-data"))
        write_cfg(probe_cfg, os.path.join(work, "probe-data"), os.path.join(work, "tokens.json"))
        err = engine_ok("node", probe_cfg)
        if err is None:
            engines.append("node")
            raw["node"] = "ran"
        else:
            raw["node"] = f"could not run: {err}"
        for n in SIZES:
            raw["results"].append(bench_size(n, work, engines, raw))
            shutil.rmtree(os.path.join(work, f"data-{n}"), ignore_errors=True)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    with open(OUT, "w") as f:
        json.dump(raw, f, indent=1)
    print(render(raw))


def render(raw):
    h = raw["host"]
    out = [
        f"host: {h['cpu']}, {h['cores']} cores, {h['ram_bytes'] // 2**30} GiB, {h['os']}",
        f"commit: {h['commit']}{' (dirty)' if h['dirty'] else ''}  rustc: {h['rustc']}  node: {h['node']}",
        f"node engine: {raw['node']}",
    ]
    for r in raw["results"]:
        out.append(f"\n== {r['memories']} memories ==")
        for e, d in r["engines"].items():
            su, rs = summ(d["startup_ms"]), summ(d["idle_rss_kb"])
            out.append(
                f"{e}: startup median {su['median']:.0f} ms (min {su['min']:.0f}, max {su['max']:.0f}, n={su['n']}); "
                f"idle RSS median {rs['median'] / 1024:.1f} MB; RSS after load {statistics.median(d['load_rss_kb']) / 1024:.1f} MB"
            )
            for mode in ("keepalive", "fresh_conn"):
                cells = []
                for k in ("p50", "p95", "p99", "max"):
                    vals = [rd[mode][k] for rd in d["rounds"]]
                    cells.append(f"{k} {statistics.median(vals):.2f} (rounds {min(vals):.2f}-{max(vals):.2f})")
                out.append(f"  recall {mode}: " + ", ".join(cells) + f" ms, n/round={d['rounds'][0][mode]['n']}, body~{d['rounds'][0][mode]['mean_bytes']} B")
            det = d["determinism"]
            out.append(
                f"  determinism: all {REPEAT} identical={det['within_run_identical']}, requests 2..{REPEAT} identical={det['after_first_identical']}, "
                f"queries whose first-ever response differs={det['first_request_differs']}/3, "
                f"across restart identical={det['restart_identical']}, "
                f"distinct bodies per query={[q['distinct_bodies'] for q in det['queries']]}"
            )
    return "\n".join(out)


if __name__ == "__main__":
    main()
