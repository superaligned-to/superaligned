# memory UI - performance budgets

Ticket END-1151 (plan `docs/internal/plans/2026-10-16-002-feat-nevermem-ui-performance-and-caching-plan.md`, unit U6). Numbers come from the baseline (`docs/research/perf-baseline-2026-10-16.md`, commit `7a74658`) and the second round (`docs/perf/2026-10-16-ui-after.md`, `main` @ `ddacaa4`).

**Status: proposed, sign-off pending.** The plan makes budgets depend on Rob's sign-off. It has not been given. Until it is, the bundle ceilings below run in CI as provisional guards (they sit about 10% over what was measured, so they catch a regression and block no honest change), and every other row is a release check with no enforcement. A budget changes only by a written edit to this file, with the reason, never by a silent constant edit: `apps/ui/src/bundle-size.test.ts` fails when a constant and the table below disagree.

Every row is a ceiling unless it says floor. A ceiling is there because the number is something users pay for; the tolerance is what run-to-run noise on the recorded rig showed, and a result inside it is not a regression.

## Enforced in CI (provisional)

`apps/ui/scripts/check-bundle-size.mjs`, run by `pnpm --filter memory-ui check:all` after the build (and so by the root `pnpm check:all` that `.github/workflows/ci.yml` runs). Counting rule: size is the built file's byte length on disk, uncompressed, 1 kB = 1000 B (as Vite prints it); the entry chunk is the module script `index.html` names; every other `.js` chunk is checked against its own ceiling by name, or `CHUNK_MAX`; `JS_TOTAL_MAX` sums every `.js` chunk; `CSS_MAX` sums every `.css` file. A new route chunk is covered by `CHUNK_MAX` and by the total the day it exists, and a failure names the chunk.

| Constant | Ceiling (B) | Measured (B) | Tolerance | Why a ceiling | What breaks it |
|---|---:|---:|---|---|---|
| ENTRY_MAX | 460000 | 418552 | 10% | the entry is what every first load parses; it was 794,710 B before route splitting and 648,240 B at the baseline | a dependency or a shared module imported by the shell instead of a route |
| GRAPH_MAX | 175000 | 157144 | 11% | the graph engine is the one large chunk and only the graph route pays for it | engine growth; a view pulled into the engine |
| CHUNK_MAX | 28000 | 25346 (janitor) | 10% | a route chunk over this is a view that should be split or slimmed | a view that grows past the largest today |
| JS_TOTAL_MAX | 880000 | 804565 | 9% | total JS shipped across all chunks, so splitting cannot hide growth | any new code |
| CSS_MAX | 60000 | 54195 | 11% | one stylesheet loads on every route | new utility-heavy views |

## Release checks (harness, recorded evidence, not run in CI)

`apps/ui/scripts/perf/README.md` has the procedure. Timing in CI is not reproducible (the rig, other load, and the server's first read all move it), so none of these gates a merge. Run them before a release and record the JSON.

| Id | Metric | Baseline | After cache and split | Budget | Tolerance | Note |
|---|---|---|---|---|---|---|
| B1 | Cold start, server warm, fresh profile: nav to painted | 172.8 ms | 117.7 ms | 250 ms | 25% (includes a server read) | the first read after a server restart costs 1.4 to 5.6 s and is reported as its own row, never averaged in |
| B1 | Cold start: requests / transfer | 13 / 766,649 B | 19 / 577,667 B | 20 / 620,000 B | 5% | requests rose because route chunks are separate files |
| B2 | Warm reload: nav to painted / transfer | 112.8, 139.3 ms / 18,721 B | 96.2, 97.2 ms / 18,967 B | 175 ms / 25,000 B | 25% / 5% | |
| B3 | Deep link into memories: painted / rows / transfer | 71.4, 78.9 ms / 50 / 51,961 B | 69.1, 79.1 ms / 50 / 66,760 B | 100 ms / 50 / 70,000 B | 25% / 5% | |
| B5 | Large graph (20k nodes, 50,097 edges), idle: requests per 8.2 s window | 7 | 7 and 8 | 8 | 5% | each graph poll is 12.7 MB; the cut that matters is server-side (a conditional read) |
| B5 | Large graph, idle frames over 33 ms per 30-frame window; max frame | 1; 200 ms | 1; 150 to 250 ms | 1; 300 ms | 5% / 25% | one parse hiccup per window is the measured floor |
| B6 | Large graph pan and zoom: frames over 33 ms; p95 | 0; 16.8 ms | 0; 16.7 ms | 0; 33 ms | 5% | |
| B7 | Heap delta after 50 varied navigations | +1.87, +1.90 MiB | +8.88, +8.81 MiB | 12 MiB | 35% | **decision for Rob**: the baseline proposal was 2.5 MiB; the cache retains reads for `gcTime` (5 min). A 2.5 MiB budget needs a `gcTime` or per-family retention change that U5 could not show a measured win for |
| B8 | Large list: filter settle (includes the 180 ms debounce) / requests per settled query | 195.4, 192.6 ms / 1 | 187 to 198 ms / 1 | 250 ms / 1 | 25% / 0 | |
| B8 | Large list: scroll frames over 33 ms | 0 | 0 | 0 | 5% | |

## Enforced by tests (reproducible counts, not timings)

| Id | Count | Baseline | After | Budget | Test |
|---|---|---|---|---|---|
| B4 | Data requests on a return to a route within its freshness window (non-live families) | 2 per memories return, 4 per graph return | 0 per memories return, 2 per graph return (the live reads) | 0 for non-live families | `apps/ui/src/data/queries.test.tsx` (navigate away and back is 1 request, not 2) and `apps/ui/src/views/*.test.tsx` |
| B4 | Requests for two readers of one family in one render tree | 2 | 1 | 1 | `apps/ui/src/data/queries.test.tsx` |
| B4 | Writes with no invalidation row, and views importing a write or read from `api.ts` | n/a | 0 | 0 | `apps/ui/src/data/invalidation.test.ts`, `apps/ui/src/data/read-boundary.test.ts` |

## Not budgeted, on purpose

- Display latency and real-network behaviour: not measured (headless virtual frames, loopback, no throttling), so no number is claimed.
- A time budget for route transitions: the 12-view run varied up to 15x between repeats on shared load; the stable facts are the request counts above.
