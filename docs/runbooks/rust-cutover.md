# Rust engine cutover and rollback

Background: `docs/internal/plans/2026-10-16-001-feat-full-rust-rewrite-plan.md`, sections
"Staged Cutover and Rollback" and "Performance Comparison Methodology".

The cutover swaps the engine under one store. The artifact is the switch: the
systemd unit's `ExecStart`, or the container image, changes from the Node
engine to the Rust `nevermem` binary. There is no runtime flag and no new
config key. Storage formats are frozen in both directions, so the swap
and its rollback are redeploys, never migrations. Only one engine serves a live
store at any moment.

## Evidence status

Nothing below is a claim of a production flip. This runbook was prepared and
partly rehearsed on a development Mac on 2026-10-19 at commit
`29c7c5d6c1f1355afb0425d02042e78724d39f6f`.

| Item | Status |
|---|---|
| Release binary builds (`cargo build --release --locked -p nevermem-cli`, aarch64-apple-darwin) | ran, see below |
| Container image builds and runs (linux/arm64, static musl binary) | ran, see below |
| `/healthz`, UI, `nevermem doctor` | ran, see below |
| Node -> Rust -> Node drill on a temp store | ran, transcript below |
| Repo bidirectional contract lane | ran, see "Store check" |
| Release archives for `linux-x86_64`, `linux-aarch64`; checksum publication | not run: needs the `release.yml` workflow on GitHub runners |
| Container build for linux/amd64 | not run: the only Docker host here is an arm64 Colima VM |
| `install.sh` against a real GitHub release | not run: no release exists yet; run locally against a file:// mirror |
| Drill on the staging deployment (office/Coolify) | not run: no staging access from this session |
| Drill against PostgreSQL 18 + Redis 8 | not run: no database in this session; the `contract_pg_*` lanes cover it when `NEVERMEM_TEST_DATABASE_URL` is set |
| Production flip, soak, Rob's approval of the trigger list | not run: pending |

## Preconditions

1. The hook shim change is landed and its direction is confirmed.
2. `pnpm check:all` and `pnpm check:rust` green on the commit to deploy.
3. The comparison report (`docs/research/2026-10-19-nevermem-rust-comparison.md`)
   is repeated on the staging shape and attached to the change record with this
   runbook's drill transcript.
4. The previous artifact (Node image tag, or `/opt/nevermem` Node checkout) is
   still pullable and recorded in the change.
5. A backup of the store exists: the nightly archive for the filesystem driver,
   `pg_dump` of the `nevermem` schema for PostgreSQL.
6. Rob has approved the window and the trigger list below.

## Flip

### systemd host (filesystem or PostgreSQL)

```bash
sudo systemctl stop nevermem.service
sudo install -m 0755 -D nevermem /opt/nevermem/bin/nevermem
sudo install -m 0644 apps/server/deploy/nevermem*.service apps/server/deploy/nevermem*.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl start nevermem.service
curl -fsS http://127.0.0.1:8787/healthz
sudo -u nevermem /opt/nevermem/bin/nevermem doctor --config /etc/nevermem/nevermem.json
```

The units differ from the Node ones only in `ExecStart`
(`/opt/nevermem/bin/nevermem serve ...`, `... maintain ...`); the unit names,
users, hardening and `/etc/nevermem/env` are unchanged. Keep the Node checkout
at its path until the soak ends.

### Container / Coolify

Point the application at the image built from `apps/server/Dockerfile`. Keep
the `/data` volume (or, for PostgreSQL, the same environment) and the same
variables. The entrypoint becomes `nevermem container --ui-dir /app/ui`. Health
check path `/healthz`, port 8787. Record the previous image tag before
deploying.

### Immediately after the flip

- `/healthz` answers 200 and the UI loads.
- `nevermem doctor` passes; hook reachability and scope lines show 200.
- One recall and one write round-trip through a real agent hook.
- `GET /v1/alerts` (admin) shows no new alarm class compared with the Node
  engine's baseline.

## Triggers for rollback

Any one rolls back; the call is made by whoever is on watch, without waiting.

- A defect that could have written wrong or lost data.
- Any auth or credential regression (sign-in, hook renewal, machine client
  exchange).
- A persistent panic or restart loop.
- A p95 regression beyond the measured tolerance on the production shape
  (more than 10% or the inter-run spread, whichever is larger, versus the
  Node engine's recorded numbers).
- An alarm (ingest, telegram, recall feedback) firing that the Node engine did
  not.

## Rollback

Redeploy the previous artifact. No data step accompanies it.

```bash
sudo systemctl stop nevermem.service
sudo install -m 0644 <previous unit files> /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl start nevermem.service
curl -fsS http://127.0.0.1:8787/healthz
```

For the container, redeploy the recorded previous image tag. Then run the store
check below and keep the failing binary, logs and `GET /v1/alerts` output for
the defect report.

## Store check (bidirectional)

After any rollback, and nightly during the soak, run the repo's contract lane
from a checkout of the deployed commit:

```bash
cargo test -p nevermem-tests --test contract_bidirectional --test contract_round_trip --locked
```

Direction A has Node write a tree that Rust reads; direction B has Rust write a
tree that Node reads, plus a negative case where a corrupted manifest must make
the Node checker fail. The lane works on throwaway trees, not on the live store.
For the live store, the drill below shows the operational equivalent: both
engines list the same ids with the same canonical bytes and the same counts.

Result on 2026-10-19: see "Verification run" at the end of this file.

## Rollback drill (Node -> Rust -> Node)

Run before the flip on staging, and rehearsed here against a temp store. The
script stops the engine between phases (one engine at a time on the store),
writes through the public `/v1/write` route, and after each phase takes the
canonical (key-sorted) JSON of every record plus the per-category counts. A
phase passes when the engine that did not write the data reads the same
canonical records and counts.

Environment of the rehearsal: Apple M4, macOS 26.5.2, Node v22.22.0 running the
checked-out sources through `apps/server/bin/nevermem.mjs`, Rust 1.98.0 release
binary, filesystem storage in a temp directory, embeddings off, loopback
listener on port 18787.

Reading the transcript: each `snapshot` line is a short SHA-256 of the
key-sorted `GET /v1/get` bodies of every id written so far, followed by the
`GET /v1/count?groupBy=category` answer. `tree:` is a short hash of file
checksums and the file count of the data directory.

```text
== phase 1: Node writes
node-1: up (node, pid 3669)
{"id":"mem-08728f55eea3d63fa0fa0920","duplicate":false}
{"id":"mem-f1a2cbd73d1fce70b42c7baa","duplicate":false}
snapshot(node):
0e6408c0d66ec366
{"groupBy":"category","total":2,"groups":[{"key":"decision","count":1},{"key":"fact","count":1}]}
tree: 89a6f0496108fbf0 3 
stopped pid 3669
== phase 2: Rust reads Node's store, then writes
rust-1: up (rust, pid 3717)
snapshot(rust, before write):
0e6408c0d66ec366
{"groupBy":"category","total":2,"groups":[{"key":"decision","count":1},{"key":"fact","count":1}]}
{"id":"mem-eac029135cfb0a83da685427","duplicate":false}
snapshot(rust, after write):
cabe3d267d971289
{"groupBy":"category","total":3,"groups":[{"key":"decision","count":1},{"key":"fact","count":1},{"key":"procedure","count":1}]}
tree: 3142fe924ef775e2 7 
stopped pid 3717
== phase 3: Node reads Rust-written store
node-2: up (node, pid 3775)
snapshot(node, after rollback):
cabe3d267d971289
{"groupBy":"category","total":3,"groups":[{"key":"decision","count":1},{"key":"fact","count":1},{"key":"procedure","count":1}]}
get mem-08728f55eea3d63fa0fa0920 -> 200
get mem-f1a2cbd73d1fce70b42c7baa -> 200
get mem-eac029135cfb0a83da685427 -> 200
{"id":"mem-333d5b935bd1c882413990d8","duplicate":false}
tree: afcf5b8db0c0d47a 8 
stopped pid 3775
== phase 4: Rust reads the Node-after-Rust store
rust-2: up (rust, pid 3832)
a70a415337176530
{"groupBy":"category","total":4,"groups":[{"key":"fact","count":2},{"key":"decision","count":1},{"key":"procedure","count":1}]}
stopped pid 3832
```

Verdict of the rehearsal:

- Rust read the Node-written store: the snapshot hash and counts at the start
  of phase 2 equal the end of phase 1 (`0e6408c0d66ec366`).
- Node read the Rust-written store after the rollback: the snapshot hash and
  counts in phase 3 equal the end of phase 2 (`cabe3d267d971289`), and all
  three ids answer 200.
- Rust then read what Node wrote after the rollback (four records, counts
  `fact 2, decision 1, procedure 1`).
- Rust writes more files per record than Node did here (3 files after the
  first two Node writes, 7 after Rust's first write); Node read them without
  complaint. The file set is not asserted equal by this drill; the contract
  lane owns byte-level comparison.

One observation worth knowing when reading a transcript like this: the Node
engine returns `GET /v1/get` frontmatter keys in insertion order in the same
process that wrote the record, and in sorted order after a restart. The drill
therefore compares key-sorted JSON; comparing raw bytes within one Node process
reports a false difference.

The drill does not cover: PostgreSQL, Redis, authenticated installs, the
maintenance timer, or hooks driving the service. Those are staging steps.

## Per-phase signals

| Phase | Watch | Source |
|---|---|---|
| Pre-flight | drill transcript clean; contract lane green; comparison report attached | this file, CI |
| Flip (first hour) | `/healthz`, `doctor`, error rate in the service log, recall and write round trip | `journalctl -u nevermem`, `nevermem doctor` |
| Day 1-3 | alerts (`GET /v1/alerts`), ingest funnel (`GET /v1/ingest-health`), recall feedback ratio, RSS of the process | admin routes, `systemctl status` |
| Soak (14 days proposed, office deployment and dev Mac) | bidirectional lane nightly, no rollback, previous artifact still pullable | CI schedule, registry |
| Close-out | decommission gate in the plan | plan |

## Evidence from the local run (2026-10-19)

Commands, as run, with the results observed:

```text
cargo build --release --locked -p nevermem-cli
    ok; 25.2 MB binary (aarch64-apple-darwin)
    first attempt failed: "queries overflow the depth limit" in nevermem-cli;
    fixed by #![recursion_limit = "512"] in crates/nevermem-cli/src/lib.rs
    (the debug and test profiles had not tripped it)

docker build -f apps/server/Dockerfile -t nevermem-rust-u13 .
    ok on a Colima arm64 VM; image 15.8 MB compressed content (56.2 MB on disk)
    the final stage is alpine:3.22 plus ca-certificates; no Node, no npm
    ldd on the binary: "Not a valid dynamic program" (statically linked)

docker run -d -p 127.0.0.1:18788:8787 -e NEVERMEM_AUTH_EXPOSURE_ACKNOWLEDGED=1 \
  -e NEVERMEM_PUBLIC_URL=http://127.0.0.1:18788 -v <vol>:/data nevermem-rust-u13
    log: "wrote /data/nevermem.json from the environment" ... "listening" 0.0.0.0:8787
    GET /healthz -> {"ok":true,"product":"nevermem"} 200
    GET /        -> 200 text/html (the UI bundle)
    docker health status: healthy
    docker exec <c> nevermem doctor -> exit 1, one line:
      "harness hooks: not installed - no harness config at /data/.claude/settings.json ..."
    that is the check telling a bare server container that no agent harness is
    installed in it; it is not a service fault. The provider and tier checks
    printed nothing in that run.

nevermem doctor --config <temp config>   (host run, HOME=temp, stub provider on
    loopback, `nevermem install claude-code` run first)
    exit 0:
      provider: openai-compatible at http://127.0.0.1:18999/v1
      fast tier (gpt-5.5): round-trip ok, ok
      deep tier (gpt-5.6-sol): round-trip ok, ok
      embeddings: disabled — recall falls back to lexical search alone
      sustained rate: 5/5 in 3ms (~100000/min), 0 throttled
      harness hooks (claude-code): SessionStart, UserPromptSubmit, PostToolUse, SessionEnd registered in <scratch>/dhome/.claude/settings.json
      hook script (claude-code): /Users/rhighs/.cache/nevermem-target/release/nevermem
      hook reachability: http://127.0.0.1:8787/v1/namespaces answered 200; the hook's credential reaches namespace team
      hook scope: http://127.0.0.1:8787/v1/memories?namespace=team answered 200 for the server's default scope
    Note that the installed hook command is the absolute binary path, as the
    plan requires.

install.sh against a file:// mirror, PATH without node (macOS arm64)
    happy path: installed <dir>/nevermem, exit 0, `nevermem --help` prints usage
    tampered checksums.txt: "checksum mismatch for nevermem-darwin-arm64.tar.gz:
      expected 0ca1..., got 3ca1...; refusing to install.", exit 1, nothing installed
```

## Verification run

2026-10-19, commit of this branch:

```text
cargo clippy --workspace --all-targets --locked -- -D warnings   exit 0
cargo test --workspace --locked --no-fail-fast                   exit 0; 1121 passed, 0 failed
    contract_bidirectional: node_writes_a_tree_that_rust_reads, rust_writes_a_tree_that_node_reads,
    a_lying_manifest_makes_the_node_checker_fail all ok
    contract_pg_*: no database configured here, so these did not exercise PostgreSQL
pnpm --filter nevermem run check:deps / check:module-size / check:config-ceiling   exit 0
pnpm --filter nevermem exec tsx --test test/credential-boundary.test.ts            3 pass, 0 fail
pnpm --filter nevermem run check:status-literals                                    exit 1 (see below)
```

`check:status-literals` fails on `crates/nevermem-service/src/service/{digest,graph,imports}.rs`
("reads the corpus but never calls is_current() or is_indexable()"). Those files
are outside this change; the failure is recorded here, not fixed.
