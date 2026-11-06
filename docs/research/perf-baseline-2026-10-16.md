# Nevermem UI — performance baseline (U1)

Second round, after the cache and route splitting: `docs/perf/2026-10-16-ui-after.md`. Budgets: `docs/perf/budgets.md`.

Ticket **END-1146** (child of **END-1102**, plan
`docs/internal/plans/2026-10-16-002-feat-nevermem-ui-performance-and-caching-plan.md`, unit U1).
Commit **`7a74658b0628cd834640030384eaaba6b6aca75c`** (`exec/end-1102-u1` — the
commit that carries the harness, this report and the traces; the only commit
after it, `docs(perf): pin the baseline commit hash`, changed nothing but this
line). The branch is cut from `main` @
`2721dc9` — the merge that chained the UI lane and the Rust gate into
`check:all` — which is four commits on from `aec214c` (the Rust-rewrite-plan
commit the unit's placeholder text named as the base). Captured **2026-10-16** on
the machine below against a scratch server on loopback. Status: **numbers
recorded; proposed budgets await sign-off.**

This is the "before" every later claim in END-1102 must be measured against. It
records what the current UI does on fixed fixtures; it proposes budgets from
those numbers and marks them as proposals; it invents no targets and claims no
speed-up. Requirements R1 and R2 are what this unit satisfies.

## Method

The harness in `apps/ui/scripts/perf/` (see its `README.md`) launches the
installed Chrome headless (`--headless=new`, 155.0.8059.80) through the Chrome
DevTools Protocol, connecting with Node 22's built-in `WebSocket` and `fetch` —
no driver dependency, nothing added to any `package.json`. It measures the
**built** UI (`apps/ui/dist` after `pnpm --filter nevermem-ui build`) served by
`nevermem serve` from source on loopback with filesystem storage and embedding
driver `none`. Each scenario writes one JSON result; `environment.json` records
the machine, browser, commit and viewport; `--trace` adds Chrome traces of the
cold start and of the large graph's pan/zoom. The whole suite ran twice
(`--repeat 2`) against the same seeded data; the two runs are the repeatability
check.

Definitions the harness fixes: **painted** = the view's content is on screen
(`main` has text and holds no loader plate; the graph route renders outside
`main`, so for it painted means the canvas exists and its `/v1/graph` response
has settled after the request that triggered the navigation). **shell** = the
first DOM mutation after a navigation click. **frame times** =
`requestAnimationFrame` intervals, 31 stamps = 30 deltas, one warm-up frame
included — main-thread work in headless Chrome's virtual frame source, not
display latency. The in-page helper wraps the application's own `fetch` to
record each settled call; every number that depends on it says so.

The scratch install ran with the janitor posture set to `off` (propose-only)
and its daily pass already fired on the empty store before seeding, so the
fixture and the graphs cannot change under the measurement. The operator's live
install was not touched.

## Environment

| Thing | Value |
|---|---|
| Machine | Apple M4, 10 cores, 16 GiB |
| OS | macOS 26.5.2 (build 25F84), kernel 25.5.0, arm64 |
| Browser | Chrome 155.0.8059.80 headless (`--headless=new`), CDP protocol 1.3, pinned by the harness to 1440×1000 at deviceScaleFactor 1 |
| Node | v22.22.0 (global `WebSocket` and `fetch`; no driver dependency) |
| Server | `nevermem serve` from source (`apps/server/bin/nevermem.mjs`), filesystem storage, embedding driver `none`, loopback `127.0.0.1:8791`, serving the built UI (`apps/ui/dist`) |
| UI build | `pnpm --filter nevermem-ui build` — Vite 7.3.6 (dependency range `^7.1.0`), React 19.2.0; `dist/assets/index-CEjyd5J6.js` 648.24 kB, `index-BhyjNAbl.css` 53.71 kB |
| Fixtures | synthetic corpora seeded through `POST /v1/write`; manifest in `fixtures-manifest.json` beside this file |

The raw environment record is `environment.json` (collected 2026-10-16T12:55:17Z).
It records `"dirty": true`, because at capture the harness, the fixtures seeder
and this report were uncommitted in the worktree; the product tree was exactly
`2721dc9` and no product file was modified.

## What this proves, and what it does not

It proves: for the recorded commit, machine, browser and fixture manifest, what
the served build did on a loopback server — navigation-to-content time, request
counts and transferred bytes, request sets per route, frame intervals during
pan and zoom, JS heap at rest, and the server-side read times of the routes the
UI depends on (`api-probe-*.json`).

It does not prove: display latency (frames are `requestAnimationFrame` intervals
in headless Chrome's virtual frame source, so "16.7 ms" means the main thread
was not blocking the virtual frame cadence, not that a monitor drew 60 Hz);
numbers for a real network (loopback only, no CPU or network throttling was
applied); anything about a different machine, browser build or OS; anything
about CI (which never runs this — timing there is not reproducible); anything
about the Rust rewrite (END-1099). The corpora are synthetic: they exercise
node/edge scale and list/activity volume, but not the declared link kinds
(`supports`, `elaborates`, `contradicts`, `corrects`, `supersedes`) that only
links and supersession produce, and not the LLM extraction path (no provider
key; the activity rows come from recall writes instead). The large tier reaches
the plan's "20k nodes / 50k edges" through the memory/entity split plus the
`about` + `co_occurs` edges the public write path can produce — the extra edge
kinds are unreachable from the wire, and the report says so again under
"What could not be measured".

## Commands

```bash
# install + build (repo root; pnpm 10.30.3)
pnpm install --frozen-lockfile                       # 2.9 s, lockfile already up to date
pnpm --filter nevermem-ui build                      # 1.98 s, Vite 7.3.6

# scratch server (its own config/data dir under the session temp root)
node apps/server/bin/nevermem.mjs serve \
  --config /private/var/folders/d4/7qk4b0cn7hlfd_d_6vx2g_2h0000gn/T/supercode-501/nm-perf/config.json \
  --ui-dir "$PWD/apps/ui/dist"

# fixtures: seed through the public HTTP write path, then re-check loudly
node apps/ui/scripts/perf/fixtures.mjs seed \
  --base-url http://127.0.0.1:8791 \
  --out /private/var/folders/d4/7qk4b0cn7hlfd_d_6vx2g_2h0000gn/T/supercode-501/nm-perf/fixtures-manifest.json \
  --corpora small,medium,large,list --activity-rows 5000
node apps/ui/scripts/perf/fixtures.mjs verify \
  --base-url http://127.0.0.1:8791 \
  --manifest /private/var/folders/d4/7qk4b0cn7hlfd_d_6vx2g_2h0000gn/T/supercode-501/nm-perf/fixtures-manifest.json

# server-side read latency of the routes the UI depends on
node apps/ui/scripts/perf/api-probe.mjs --base-url http://127.0.0.1:8791 --namespace perf-medium --calls 5
node apps/ui/scripts/perf/api-probe.mjs --base-url http://127.0.0.1:8791 --namespace perf-large  --calls 3

# the measured suite: both repeats, traces on, screenshots off, profiles in scratch
node apps/ui/scripts/perf/run.mjs \
  --base-url http://127.0.0.1:8791 \
  --out docs/internal/research/perf-baseline-2026-10-16 \
  --fixtures /private/var/folders/d4/7qk4b0cn7hlfd_d_6vx2g_2h0000gn/T/supercode-501/nm-perf/fixtures-manifest.json \
  --repeat 2 --trace --no-screenshots \
  --profile-dir /private/var/folders/d4/7qk4b0cn7hlfd_d_6vx2g_2h0000gn/T/supercode-501/nm-perf/harness-chrome

# tables beside the JSON (read-only)
node apps/ui/scripts/perf/digest.mjs docs/internal/research/perf-baseline-2026-10-16
```

`--no-screenshots` keeps the committed artifact set bounded; the painted state
each scenario recorded is asserted per scenario (`paintedOk`, DOM counts) and
the traces are the raw evidence for the frame claims. Screenshots can be
regenerated by re-running the command without the flag.

## Fixtures

Seeded through the server's public HTTP write path (one `POST /v1/write` per
record, `idempotencyKey` `perf:<corpus>:<index>`), synthetic and deterministic:
the same corpus name always produces the same bytes. The manifest records both
what was meant to be written (spec + spec hash) and what the server reports
afterwards (counts from `GET /v1/count` and `GET /v1/graph`); the seeder's own
verify step and the explicit re-check both passed with **exact** counts.

| Corpus | Namespace | Memories (spec = actual) | Entities | Graph nodes (target = actual) | Graph edges (target = actual) | Spec hash (sha256, first 16) | Write p50 / p95 | Seed time |
| --- | --- | ---: | ---: | ---: | ---: | --- | ---: | ---: |
| small | perf-small | 700 | 300 | 1,000 | 2,097 | `1df8adc5e0b5b2ec…` | 7 ms / 20 ms | 6.2 s |
| medium | perf-medium | 4,000 | 2,000 | 6,000 | 11,997 | `aa566cc23705da49…` | 10 ms / 27 ms | 49.6 s |
| large | perf-large | 16,700 | 3,300 | 20,000 | 50,097 | `873832b7a1469f26…` | 46 ms / 107 ms | 892.6 s |
| list | perf-list | 5,000 | 2,500 | 7,500 | 14,997 | `7f629e32685ca2e5…` | 15 ms / 28 ms | 78.4 s |

Full hashes are in `fixtures-manifest.json`; every write was unique
(`duplicates: 0` on all four corpora; 26,400 writes total). Activity rows come
from 5,000 `POST /v1/recall` calls per corpus (20,000 total, 0 failed;
22.8 s / 38.1 s / 180.9 s / 46.4 s) — the recall journal is what the activity
list reads; the ingest journal itself needs the LLM extraction path, which this
harness does not have without a provider key. Verified graph versions: small
`180d2ff2c3dd3f68`, medium `bdc0b68400db4757`, large `1815c508e8eb45fc`, list
`53db8c3eaec95637`.

One incident worth recording, because the smoke test exists for it: the first
attempt at this seed was discarded. A one-off duplicate/idempotency probe run
by another session 4 s after seeding started wrote 100 foreign records into
`perf-large` using exactly the fixture keys `perf:large:0..99`, so the seeder's
first 100 large writes correctly came back `duplicate: true`, and verify failed
loudly — memories 16,700/16,700 but nodes 20,072/20,000 and edges
50,094/50,097 (the foreign records carried `threadId: direct`, a second
`co_occurs` bucket). The corpus was re-seeded from a **fresh data directory**;
the numbers in this report, the manifest and the artifacts all come from the
clean seed, where verify is exact.

## Results

All 16 scenario runs (8 scenarios × 2 repeats) completed without failures; the
runs took 48 s of scenario time in total. Tables below are the digest's, plus
values read from the JSONs where the digest is terse. Raw JSON is in this
directory.

### Cold start, warm reload, deep link

Cold start: fresh Chrome profile (empty HTTP cache), one navigation to
`?view=overview&namespace=perf-medium`. Warm reload: a fresh tab on the same
profile, so immutable `assets/*` entries are on disk. Deep link: a full load
straight into `?view=memories&namespace=perf-medium`.

| Scenario | run | nav→painted ms | FCP ms | LCP ms | requests | transfer B | cached | DOM nodes | heap MiB | loadEnd ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| cold start | 1 | 1398.7 | 80 | 236 | 13 | 766,649 | 0 | 303 | 2.00 | 28.8 |
| cold start | 2 | 172.8 | — | — | 13 | 766,649 | 0 | 303 | 1.99 | 53.8 |
| warm reload | 1 | 112.8 | 64 | 64 | 12 | 18,721 | 3 | 303 | — | 22.0 |
| warm reload | 2 | 139.3 | 64 | 64 | 12 | 18,721 | 3 | 303 | — | 25.0 |
| deep link | 1 | 71.4 | — | — | 11 | 51,961 | 3 | 553 | — | 24.2 |
| deep link | 2 | 78.9 | 52 | 52 | 11 | 51,961 | 3 | 553 | — | 25.2 |

The cold-start run 1 outlier is not browser work: its `/v1/overview` call took
1339.4 ms (per-call record in `cold-start-run1.json`), versus 80.3 ms in run 2.
The api probe shows the same first-read penalty on its own first call
(`/v1/overview` max 838.31 ms, min 28.84 ms). Warm reload transfers 18,721 B
against 766,649 B cold with three `assets/*` entries served from disk cache —
the immutable static caching already works, so later "cold vs warm" budget work
is about application data, not assets. Deep link paints the memory list with
50 rows in ~75 ms once assets are cached.

### Route transitions

Clicking each target view twice in one page session (first visit / repeat
visit), shell = first DOM mutation after the click, content = route painted.
Content in ms, one column per run; requests = total requests in the transition
window. The API set per view and pass was identical across both runs (three of
24 samples differ only in a recorded response size — a byte-count race in CDP,
never in the request set), so the set is printed once, from run 1.

| View | Pass | shell ms | content run 1 | content run 2 | requests | API set (run 1) |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| traffic | first | 1.9 | 322.9 | 291.9 | 3 | GET /v1/activity x1, GET /v1/tokens x1 |
| traffic | second | 0.9 | 246.1 | 247.6 | 2 | GET /v1/activity x1, GET /v1/tokens x1 |
| costs | first | 2.0 | 25.6 | 57.0 | 1 | GET /v1/costs x1 |
| costs | second | 1.3 | 28.2 | 42.7 | 1 | GET /v1/costs x1 |
| memories | first | 1.1 | 30.3 | 30.4 | 2 | GET /v1/memories x1, GET /v1/settings x1 |
| memories | second | 0.9 | 16.3 | 15.7 | 2 | GET /v1/memories x1, GET /v1/settings x1 |
| review | first | 1.3 | 13.1 | 9.0 | 1 | GET /v1/digest x1 |
| review | second | 0.9 | 13.3 | 13.6 | 1 | GET /v1/digest x1 |
| graph | first | 5.6 | 114.2 | 78.0 | 4 | GET /v1/graph, /v1/recall-journal, /v1/settings, /v1/tokens |
| graph | second | 1.5 | 101.7 | 104.0 | 4 | GET /v1/graph, /v1/recall-journal, /v1/settings, /v1/tokens |
| ingestion | first | 2.0 | 157.9 | 187.9 | 2 | GET /v1/documents x1, GET /v1/import-sources x1 |
| ingestion | second | 1.4 | 138.4 | 215.5 | 2 | GET /v1/documents x1, GET /v1/import-sources x1 |
| janitor | first | 1.2 | 15.1 | 9.7 | 1 | GET /v1/janitor/runs x1 |
| janitor | second | 0.9 | 15.6 | 15.7 | 1 | GET /v1/janitor/runs x1 |
| observer | first | 0.8 | 14.2 | 15.1 | 1 | GET /v1/settings x1 |
| observer | second | 0.7 | 15.2 | 15.4 | 1 | GET /v1/settings x1 |
| agents | first | 1.5 | 12.7 | 12.9 | 3 | GET /v1/settings x2, GET /v1/traffic x1 |
| agents | second | 1.2 | 13.5 | 13.8 | 3 | GET /v1/settings x2, GET /v1/traffic x1 |
| access | first | 1.1 | 14.4 | 14.0 | 2 | GET /auth/status x1, GET /v1/settings x1 |
| access | second | 1.0 | 14.9 | 14.9 | 2 | GET /auth/status x1, GET /v1/settings x1 |
| settings | first | 0.9 | 14.6 | 149.1 | 1 | GET /v1/settings x1 |
| settings | second | 0.7 | 164.7 | 166.0 | 1 | GET /v1/settings x1 |
| overview | first | 1.0 | 212.2 | 46.9 | 3 | GET /v1/ingest-health x2, GET /v1/overview x1 |
| overview | second | 0.9 | 80.4 | 47.5 | 3 | GET /v1/ingest-health x2, GET /v1/overview x1 |

Two facts sit here for the caching work: the **request set and the content
time are the same on the first and the repeat visit** (no cache; navigating
away and back repeats every read), and `/v1/settings` is read by 6 of the 12
views in a single first visit — 7 reads, because `agents` asks twice inside
one transition. The slow samples
(settings 149–216 ms, overview 212/230 ms, ingestion 138–216 ms, traffic
246–322 ms) are server reads, not view swaps: the shell mutation is always
0.5–8 ms. The content spread for those views across the four samples (up to
15×) is recorded as variance, not a difference in the view.

### Repeated fetch

Five round trips to each of `graph` and `memories`, coming back through
`overview` between visits. Content ms and request counts per visit:

| Run | View | content ms per visit | request counts |
| --- | --- | --- | --- |
| 1 | graph | 117.7, 98.2, 107.6, 91.5, 99.3 | 5, 4, 4, 4, 4 |
| 1 | memories | 16.2, 30.1, 14.3, 14.5, 14.3 | 2, 2, 2, 2, 2 |
| 2 | graph | 109.4, 47.7, 47.7, 103.7, 47.4 | 5, 4, 4, 4, 4 |
| 2 | memories | 30.7, 31.0, 14.7, 14.5, 14.9 | 2, 2, 2, 2, 2 |

Every return to `graph` re-issues `/v1/graph`, `/v1/settings`, `/v1/tokens`
and `/v1/recall-journal`; every return to `memories` re-issues `/v1/memories`
and `/v1/settings`. Nothing is deduplicated in the baseline — this is the
request-count target U2–U5 must move.

### Large list (5k memories, 5k activity rows, corpus `list`)

| Run | What | nav→painted ms | rows | summary | requests |
| --- | --- | ---: | ---: | --- | ---: |
| 1 | memories | 74.7 | 50 | 5000 matching memories · 50 shown | 11 |
| 2 | memories | 180.1 | 50 | 5000 matching memories · 50 shown | 11 |

- Scroll (31 frames, 120 px steps): mean 16.7 ms, p95 16.8/16.7 ms, scrolled
  3,720 px of a 6,482 px list — no frame over 33 ms in either run.
- Filter typing (`record 04000`, 35 ms per char): settle to the results text
  **195.4 ms / 192.6 ms** (this includes the view's own 180 ms debounce by
  construction), 1 matching row, summary `1 matching memories · 1 shown`,
  exactly **1** `GET /v1/memories` after the typing started; typing frames
  locked at 16.7 ms mean in both runs.
- Activity view on the same namespace: painted in 272.7/280.0 ms with 11
  requests, showing 2 exchanges and 2 sessions (the recall journal for this
  corpus is one `sessionKey`, so the list groups into one session — the row
  counts describe the fixture, not a load).

### Memory: 50 varied navigations (heap at rest)

| Run | navigations | total requests | heap before | heap after | delta | DOM nodes (last) | long tasks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 1 | 50 | 115 | 1.98 MiB | 3.85 MiB | +1.87 MiB | 102 | 1 (max 63 ms) |
| 2 | 50 | 115 | 1.98 MiB | 3.89 MiB | +1.90 MiB | 102 | 1 (max 60 ms) |

Fifty navigations across graph/memories/traffic/review/costs/overview/
ingestion with varied namespaces and filters (including five typed searches)
cost 115 requests and leave ~1.9 MiB of heap growth behind with no cache
present. `cacheEntries` is `null` by construction — U5 compares against 0
entries; this row is the baseline for "bounded growth".

### Large graph (20k nodes / 50,097 edges, corpus `large`)

| Run | payload | nodes | edges | nav→painted ms | idle frames mean / p95 / max | pan mean / p95 | zoom mean / p95 | idle requests (8.2 s) | heap |
| --- | ---: | ---: | ---: | ---: | --- | --- | --- | ---: | ---: |
| 1 | 12,676,669 B (12.09 MiB) | 20,000 | 50,097 | 279.9 | 22.78 / 16.8 / 200.0 ms | 16.67 / 16.8 ms | 16.67 / 16.8 ms | 7 | 34.14 MiB |
| 2 | 12,676,669 B (12.09 MiB) | 20,000 | 50,097 | 235.3 | 22.22 / 16.8 / 183.4 ms | 16.67 / 16.7 ms | 16.66 / 16.7 ms | 7 | 34.06 MiB |

- The payload's size is the node-side fetch of the same URL (a fact independent
  of the browser); the CDP byte summary at paint time misses bodies still
  streaming, so it is not quoted here.
- Pan and zoom held 16.7 ms on every frame in both runs — zero frames over
  33 ms. The traced pass cross-checks it: 62 main-thread `Commit` slices at
  mean 16.67 ms (p95 17.6/17.61, max 21.86/29.57), 62 `BeginFrame` instants at
  16.67 ms, total run-task time 204.48/184.91 ms over the traced pass.
- Idle frames are also 16.7 ms except **one** hiccup per window (200/183.4 ms).
- Idle requests over the 8.2 s window: **/v1/graph ×4, /v1/recall-journal ×3**
  — the route's 2 s poll of the 12.7 MB payload plus the live-recall overlay.
  At 34 MiB heap the page holds the settled graph comfortably; the cost is in
  the repeated reads, not the steady state.

### Server-side reads (`api-probe-*.json`, node against the same server)

p50 / p95 ms and response bytes, five calls per route (`perf-medium`):

| Route | p50 ms | p95 ms | bytes | Route | p50 ms | p95 ms | bytes |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: |
| /v1/memories | 8.2 | 12.3 | 32,829 | /v1/graph | 36.8 | 39.0 | 3,134,829 |
| /v1/activity | 194.0 | 233.0 | 792,736 | /v1/traffic | 171.3 | 345.2 | 899 |
| /v1/recall-journal | 223.6 | 295.2 | 3,041,700 | /v1/costs | 15.1 | — | 2,945 |
| /v1/overview | 30.4 | 838.3 | 4,699 | /v1/settings | 1.6 | — | 7,717 |

The same probe against `perf-large`: `/v1/graph` p50 **202.95 ms** (min 201.93,
max 208.99) for **12,676,669 B**. The first `/v1/overview` read after idle was
838.31 ms against a 28.84 ms warm floor — the same first-read penalty the
cold-start scenario caught at 1339.4 ms. `/v1/traffic` takes 171 ms to return
899 bytes: the cost is the read behind it, not the payload.

### Dev-served beside the served build (`vite-dev/`)

The plan asks for the dev-served numbers beside the served build's headline:
same scratch server and fixture manifest, only the UI delivery differs
(unbundled modules, HMR, React development build). Run by the standby session
on the same rig and day; artifacts in `vite-dev/` with its `SUMMARY.txt`.

| Scenario | nav→painted ms | FCP ms | requests | transfer B | cached | DOM nodes | heap MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| cold start (fresh profile) | 2284.2 | 1700 | 83 | 11,079,566 | 0 | 305 | 34.35 |
| warm reload | 865.2 | 800 | 82 | 36,332 | 7 | 305 | — |
| deep link (memories) | 779.8 | 752 | 79 | 71,399 | 7 | 555 | — |

Route transitions in dev (12 views, two passes): first-visit content 4.2–625.2 ms
(traffic 625.2, agents 447.8, overview 291.2, settings 187.3, graph 174.8), the
rest 4.2–110.5 ms; the second pass 9.8–606.5 ms. These are on-demand module
transforms on first touch, not view cost — the served build's medians (memories
16.3 ms, graph 101.7 ms, overview 80.4 ms) are the comparable numbers.

Two caveats for reading these: dev cold start pays 67 module `Script` requests
and 11.1 MB (against 13 requests / 766,649 B for the served build), and the dev
build runs React `StrictMode`, which double-invokes mount effects in
development — dev request counts (`/auth/status` ×2, `/v1/ingest-health` ×4)
are therefore not comparable with the served build's read sets and must not be
quoted as production duplication.

### Docker-served (`docker/`)

The plan's Docker row: the same served build inside the image, on the 6k-node
medium corpus, cold start plus a deep link (and, as run, warm reload, route
transitions and the repeated-fetch probe). Run by the standby session on the
same day; the image was rebuilt first and produced byte-identical runtime
artifacts (the worktree's asset hashes match the image), so the comparison is
like-for-like. The container's Node is 22.23.3 against the host's 22.22.0.
Artifacts in `docker/` with its `SUMMARY.txt`.

| Scenario | nav→painted ms | FCP ms | LCP ms | requests | transfer B | cached | DOM nodes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| cold start (fresh profile) | 610.8 | 84 | 276 | 13 | 765,881 | 0 | 297 |
| warm reload | 129.9 | 68 | 68 | 12 | 17,953 | 3 | 297 |
| deep link (memories) | 75.7 | — | — | 11 | 50,894 | 3 | 553 |

- The same 13 requests and the identical bundle bytes as the host run
  (648,566 B JS / 54,027 B CSS / 29,709 B font); the API JSON differs slightly
  (install metadata), hence 765,881 B here against 766,649 B on the host.
- Cold start 610.8 ms sits between the host's pair (1398.7 and 172.8 ms); the
  host outlier was one cold `/v1/overview` read, and the container was seeded
  immediately before this row, so no equivalent cold read is recorded here.
- Route transitions carry the same shape as the host: the shell mutation is
  0.8–5.3 ms; content is 5.7–339.3 ms on the first visit (memories 339.3 ms on
  its first touch, 31.7 ms on the repeat) and 14.0–79.3 ms on the second.
- Repeated fetch: `/v1/graph` 5,4,4,4,4 requests and `/v1/memories` 2 per
  return — the same no-dedup baseline through the container.
- Deployment deviations are in the row's `SUMMARY.txt`: the host bind mount
  failed twice mid-seed with virtiofs `EACCES`, so a named volume
  `nevermem-perf-data` was used; the container was removed and the volume
  kept.

## What could not be measured

- **Display latency / real frame pacing.** rAF intervals in the headless
  virtual frame source measure main-thread blocking, not what a monitor draws.
  No display-latency claim is made anywhere.
- **Network and CPU throttling.** None applied; the plan's "no CPU throttling
  unless stated" (A1) — stated: none. No 3G/slow-CPU numbers exist here and
  none should be inferred.
- **Declared link kinds** (`supports`, `elaborates`, `contradicts`, `corrects`,
  `supersedes`): no HTTP write request can set them, so the large corpus's
  50,097 edges are `about` + `co_occurs` only; rendering paths specific to
  declared links are not exercised.
- **The LLM extraction / ingest journal path.** No provider key: the ingest
  journal stays empty and activity rows come from recall writes. Extraction
  latency and journal volume are not measured.
- **Cache behaviour by construction.** The baseline has no query cache, so
  hit ratios, entry counts and eviction are not measured — `cacheEntries` is
  `null`; U5 measures those on the cached build.
- **Two scenario runs reported no paint entries to the observer** (cold-start
  run 2, deep-link run 1), so their FCP/LCP are `null`. Recorded as absent,
  not estimated.
- **Other browsers, machines and OSes.** One machine, one Chrome build.
- **CI timing.** Never measured here; the harness is a recorded release check
  and is not wired into any gate.
- **The traced passes** add Chrome tracing overhead; their numbers are quoted
  as evidence only, beside the untraced headlines.

## Repeatability

The same commit and fixture, two full runs, same machine: frame and heap
metrics repeat tightly; server-read-dependent metrics do not.

| Metric | Run 1 | Run 2 | Spread |
| --- | ---: | ---: | --- |
| Cold start nav→painted | 1398.7 ms | 172.8 ms | 8.1× — run 1's `/v1/overview` read took 1339.4 ms vs 80.3 ms |
| Warm reload nav→painted | 112.8 ms | 139.3 ms | 1.23× |
| Deep link nav→painted | 71.4 ms | 78.9 ms | 1.10× |
| Memory list nav→painted | 74.7 ms | 180.1 ms | 2.41× |
| Large graph nav→painted | 279.9 ms | 235.3 ms | 1.19× |
| Large graph pan mean | 16.67 ms | 16.67 ms | 1.00× |
| Large graph zoom mean | 16.67 ms | 16.66 ms | 1.00× |
| Idle frame mean (one hiccup each) | 22.78 ms | 22.22 ms | 1.03× |
| Heap delta, 50 navigations | +1.87 MiB | +1.90 MiB | 1.02× |
| Filter settle (list) | 195.4 ms | 192.6 ms | 1.01× |
| Repeated-fetch graph requests | 5,4,4,4,4 | 5,4,4,4,4 | 1.00× |

Reading: browser-side metrics (frames, heap, request sets, filter settle)
reproduce within a few percent. Navigation-to-painted on the loopback rig is
dominated by the server's read state — the first `/v1/overview` read after
minutes of idleness costs 0.8–1.4 s, then 30–80 ms warm; this is recorded and
explained where the scenario kept per-call durations. The memory-list
navigation spread (74.7 vs 180.1 ms, identical 11-request sets) has no
per-call record in that scenario, so it is reported as an unexplained spread
rather than assigned a cause. **Proposed protocol for any budget** (for
U5/U6, awaiting sign-off): before the measured cold start, warm the server
with one unrecorded navigation (or treat the first read as its own reported
row), and state tolerance per family: ±5% for frame/heap/request-count
metrics, ±25% for content times that include a server read, and call out the
server's first-read row explicitly. A tolerance that assumes a fully warm
server and then fails on the first read of a suite would be measuring the
wrong thing.

## Proposed budgets (awaiting sign-off)

Proposals only — derived from the numbers above, marked for review, and
**enforced nowhere** until U6 and Rob's sign-off (plan A4). Every line names
its baseline sample.

| # | Budget (proposal) | Baseline it derives from |
| --- | --- | --- |
| B1 | Cold start, server warm, fresh profile: nav→painted ≤ 250 ms; ≤ 13 requests; ≤ 767 KB transferred; 0 long tasks > 50 ms | 172.8 ms, 13, 766,649 B, 0 long tasks (run 2) |
| B2 | Warm reload: nav→painted ≤ 175 ms; transferred ≤ 25 KB | 112.8/139.3 ms; 18,721 B |
| B3 | Deep link into the memory list: ≤ 100 ms; 50 rows on the first page; ≤ 60 KB | 71.4/78.9 ms; 51,961 B |
| B4 | Repeat visit to a route within its freshness window: no data request beyond the first (baseline: each return re-issues its full read set); and the per-view content median must not regress | graph 4 req/visit, memories 2 req/visit (repeated-fetch); first = second visit in route-transitions |
| B5 | Large graph idle: request count in an 8.2 s idle window ≤ 7 and no idle frame > 33 ms per window | 7 (4× /v1/graph, 3× /v1/recall-journal); one 183–200 ms frame per window |
| B6 | Large graph pan/zoom: p95 frame ≤ 33 ms, 0 frames > 33 ms | 16.67 ms mean, 0 frames > 33 ms |
| B7 | Memory: heap delta after 50 varied navigations ≤ 2.5 MiB; no navigation adds more than 1 MiB | +1.87/+1.90 MiB |
| B8 | Large list filter: settle ≤ 250 ms including the 180 ms debounce, exactly one request per debounced query; scroll with no frame > 33 ms | 195.4/192.6 ms, 1 request; 16.7 ms frames |
| B9 | Bundle: entry JS uncompressed ≤ 700 KB | 648.24 KB today (the cache must not push past the ceiling) |

B4 and B5 are the two that require the cache work to move: B4 is the request
count, B5 is the poll cadence; everything else is a "do not regress" ceiling.

## Findings for other units

1. **No deduplication, no cache (U2–U5).** Repeat visits cost exactly what
   first visits cost: route-transitions' first and second passes carry the same
   API set and the same content time; repeated-fetch re-issues every read on
   every return (graph: `/v1/graph`, `/v1/settings`, `/v1/tokens`,
   `/v1/recall-journal`; memories: `/v1/memories`, `/v1/settings`).
2. **Cross-view duplication (U2/U3).** `/v1/settings` is read by 6 of the 12
   views in a single first visit — 7 reads, because `agents` asks twice in one
   transition; `/v1/alerts` is read once per cold load by the shell; `overview`
   reads `/v1/ingest-health` twice in a single transition.
3. **Polling cadence (U6/U7).** The graph route polls `/v1/graph` every ~2 s
   (4 poles in the 8.2 s idle window) and the live-recall overlay reads
   `/v1/recall-journal` (3 in the same window). At the large tier each graph
   poll is a 12.7 MB read — the single biggest request-volume lever recorded
   here, and the one budget B5 constrains.
4. **Graph payload shape (server-side; END-1099 candidate).** 12,676,669 B for
   20,000 nodes / 50,097 edges is ~630 B per node — memory nodes carry their
   text and category. The server read is p50 203 ms; the browser then parses
   it before painting (nav→painted 235–280 ms) and re-parses it on every poll.
   A cheaper projection (or a poll that does not carry memory bodies) is a
   server-side lever, filed here as evidence rather than assumed.
5. **Server reads worth a look (not UI work).** `/v1/recall-journal` 3.04 MB in
   224 ms, `/v1/activity` 0.79 MB in 194 ms, `/v1/traffic` 171 ms for 899 B
   (the read behind it), and the first `/v1/overview` after idle at 0.8–1.4 s
   against a 29–80 ms warm floor. `/v1/memories` (8 ms) and `/v1/graph`
   (37 ms at 6k nodes) are fine warm.
6. **Static caching already works (do not re-fix).** Warm reload transfers
   18.7 KB against 766.6 KB cold, with the three immutable `assets/*` entries
   from disk cache. The bundle-splitting work is about the cold path and the
   648 KB entry chunk, not about repeat fetches.
7. **Baseline for the graph's frame claims (U5).** Pan/zoom already hold
   16.7 ms on the 20k corpus with zero frames over 33 ms; the graph's cost is
   I/O and parse, not steady-state rendering. Budgets that "improve frame
   times" have nothing to win here — the honest target is not regressing them
   while cutting reads.
8. **The filter's 180 ms debounce is inside every "filter cost" number**
   (settle 192–195 ms, of which ~180 ms is the debounce by construction). A
   budget for typing must not double-count it.
9. **A harness note for other CDP work:** the graph canvas's `data-mode`
   attribute flips `field` → `names` once the label layer takes over, so a
   value-specific selector misses it a second later; use `canvas[data-mode]`
   (the repo's own GraphCanvas test does). The harness was fixed for this.

## Deviations from the plan's file list

- **`apps/ui/bench/*` → `apps/ui/scripts/perf/*`.** The harness landed under
  `scripts/perf/` instead of a new `bench/` directory, and grew beyond the
  plan's four files: `cdp.mjs` (Chrome + CDP client), `session.mjs` (page
  session, helpers, tracing), `fixtures.mjs`, `scenarios.mjs`, `run.mjs`, plus
  `README.md`, `digest.mjs` (results → markdown) and `api-probe.mjs`
  (server-side read latency appendix). Nothing was added to any `package.json`
  and nothing runs in CI (plan KTD10).
- **`docs/perf/2026-10-16-ui-baseline.md` → this file**
  (`docs/research/perf-baseline-2026-10-16.md`) with raw JSON, traces and
  probes in the sibling directory `docs/internal/research/perf-baseline-2026-10-16/`.
- **The root `package.json` `bench:ui` script was not added.** This unit ran
  under a no-`package.json`-edits constraint; the commands are documented in
  the harness README and in this report instead. If the executor wants the
  script, it is a two-line change for U6 when budgets land in the gate.
- **`docs/ui-server-contract.md` was not modified: it does not exist on this
  branch** (no history in this clone; it belongs to the routing/rewrite work).
  The pagination (`x-next-cursor` / `x-total-count`) and status behaviours the
  harness leans on are exercised as served; no contract gap was found that
  this unit could file.
- **Screenshots were disabled** (`--no-screenshots`) to bound the committed
  artifact set; painted state is asserted per scenario and traces carry the
  frame evidence.
- **Docker-served and dev-served rows** are recorded as subdirectories
  `docker/` and `vite-dev/` in the same artifact set, run by the standby
  session against the same rig after the loopback suite (the plan's A1 asks
  for one Docker-served run; the plan's "measure the dev-served app beside the
  built one" is the vite-dev row). They are cross-checks of the same harness
  and fixtures — the loopback suite stays the headline — and their environment,
  commands and numbers are in their own `SUMMARY.txt` and JSON.
- **Five harness fixes landed during this unit.** Three were made before the
  canonical run and shaped what it could measure: the canvas selector (the
  graph canvas's `data-mode` flips `field` → `names`, so pan/zoom had been
  unmeasurable), the digest's warm-reload crash and its grouping of
  non-scenario JSON under `undefined`, and the large-list filter measurement
  (the request mark now sits before typing and the settle waits past the
  loading suffix to the results text). Two came from the standby during the
  Docker row and do not affect the canonical artifacts (the loopback seed hit
  neither path): `fixtures.mjs` now creates its `--out` directory and treats a
  resumed seed's exact-content "write refused: duplicate" as "record already
  present", so a resume after a half-written idempotency append is possible.
- **The scratch install ran with the janitor posture `off`** (propose-only,
  no decay) and its daily pass fired on the empty store before seeding, so no
  janitor action can mutate the fixture mid-measurement. This is a scratch-rig
  choice, recorded here; the operator's install is untouched.

## Raw artifacts

Everything below is committed in this directory unless marked *local-only*.

| File | What it is |
| --- | --- |
| `environment.json` | machine, browser, commit, viewport at capture (dirty tree: harness/report uncommitted) |
| `fixtures-manifest.json` | corpora spec, spec hashes, counts, write timings, activity rows, verify result |
| `<scenario>-run<1,2>.json` | one envelope per scenario per repeat (16 files) — result + failure=null + the fixture spec |
| `cold-start-traced.trace-run<1,2>.json` | Chrome traces of the traced cold-start pass (~0.75 MB each; summary inline in the JSON) |
| `large-graph-pan-zoom.trace-run<1,2>.json` | Chrome traces of the traced pan/zoom pass (~3.4 MB each; summary inline in the JSON) |
| `api-probe-medium.json`, `api-probe-large.json` | server-side read latency per route (5 / 3 calls) |
| `chrome-run<1,2>.log` | Chrome launch logs, ~65 KB each — *local-only* (`.gitignore` has `*.log`) and safe to delete |
| `vite-dev/` | dev-served row: 4 scenario JSONs, `environment.json`, `SUMMARY.txt` (standby session) |
| `docker/` | Docker-served row: 5 scenario JSONs, `environment.json`, `fixtures-manifest.json`, `SUMMARY.txt` (standby session) |

Scratch rig (outside the repo, not committed):
`/private/var/folders/d4/7qk4b0cn7hlfd_d_6vx2g_2h0000gn/T/supercode-501/nm-perf/`
— `config.json`, `data/` (the seeded store), `fixtures-manifest.json`,
`seeding.log`, `server.log`, `harness.log`, and the Chrome profiles under
`harness-chrome/`. Re-running the suite from the same commit and this
manifest should reproduce the tables above within the tolerances under
"Repeatability".
