# Fixtures

Recorded, synthetic corpora the Rust tests replay. Most were recorded from the
former Node implementation, whose generators are no longer in this repository;
they now pin its behaviour as a contract. Edit a corpus in place only for a
rename or a deliberate behaviour change, and recompute any derived value it
carries (an id hashed from content, a `content-length`, a digest) from the
current code rather than by hand. Commit only synthetic data: no real memory
content, prompts, credentials or tokens.

| Corpus | Consumed by |
| --- | --- |
| `aclp/context-result.schema.json`: the `input.submitted` result schema, hand-copied from `CONTEXT_SCHEMA` | `memory-server/src/aclp/tests.rs`, ACLP clients in hooks and plugins |
| `config/config-cases.json`: `~` expansion and host classification | `memory-tests/tests/config/round_trip.rs` |
| `config/settings-cases.json`: cron corpus, pattern compilation, refusals | `memory-tests/tests/config/settings_round_trip.rs` |
| `config/doctor-cases.json` | `memory-tests/tests/config/doctor_golden.rs` |
| `curation/curation-cases.json` | `memory-tests/tests/curation/{governance,ledgers}.rs` |
| `curation/import-cases.json` | `memory-tests/tests/curation/import.rs` |
| `curation/janitor-clock-cases.json` | `memory-tests/tests/curation/janitor_files.rs`, `tests/schedule/dst.rs` |
| `curation/memory-ops-cases.json` | `memory-tests/tests/curation/{correction,purge,sweep}.rs` |
| `ingest/costs-cases.json` | `memory-tests/tests/ingest/costs_golden.rs` |
| `ingest/embeddings-cases.json` | `memory-tests/tests/ingest/embeddings_golden.rs` |
| `ingest/extraction-cases.json` | `memory-tests/tests/ingest/extraction_golden.rs` |
| `ingest/journal-alarm-cases.json` | `memory-tests/tests/ingest/journal_alarm_golden.rs` |
| `ingest/llm-cases.json` | `memory-tests/tests/ingest/llm_golden.rs` |
| `ingest/persist-cases.json` | `memory-tests/tests/wire/observe_golden.rs` |
| `ingest/signal-buffer.json` | `memory-tests/tests/ingest/signal_buffer_golden.rs` |
| `lifecycle-matrix.json` | `memory-tests/tests/lifecycle/matrix.rs` |
| `parity/{baseline,queries,graph-queries,recall-vectors}.json` | `memory-tests/tests/parity/recall_floors.rs` |
| `search/ranking-vectors.json` | `memory-tests/tests/wire/search_golden.rs` |
| `store/frontmatter-shapes.json` | `memory-tests/tests/wire/frontmatter_golden.rs`, `memory-core/src/frontmatter.rs` |
| `store/fs-small.json`, `store/fs-small/` | `memory-tests/tests/contract/fs_round_trip.rs`, `memory-bench` |
| `wire/http-transport-cases.json` | `memory-tests/src/http_bridge.rs` |
| `wire/pagination-vectors.json` | `memory-tests/tests/wire/pagination_golden.rs`, `memory-core` pagination |

`parity/baseline.json` is the recall floor: assert against it, never move it
to match a regression.

## The wire fixture format

One JSON document per scenario (`fixtures/wire/<scenario>.json`), read by
`crates/memory-bench/src/journal.rs` and written by the recorder:

```jsonc
{
  "version": 1,
  "generatedBy": "<recorder>",
  "scenario": "local-surface",
  "oracle": { "commit": "2ec9265", "node": "v22.22.0" },   // provenance, not contract
  "corpus": { "name": "golden-local", "records": 9 },
  "requests": [
    {
      "name": "GET /healthz",                 // the label a failing lane cites
      "request": {
        "method": "GET",                      // upper-cased; the runner asserts it
        "path": "/healthz",                   // may carry <secret:NAME>
        "headers": [["accept", "application/json"]],
        "body": null                          // JSON, or null for no body
      },
      "response": {
        "status": 200,
        "headers": [["content-type", "application/json"]],   // the *named set*
        "body": { "type": "json", "value": { "ok": true } }   // or "text"/"empty"
      },
      "normalize": {                          // optional, journeys need it
        "volatile": ["items[*].seenAt"],      // body paths compared by shape
        "unordered": ["items"],               // arrays compared as multisets
        "tolerance": [{ "path": "trace[*].score", "ulp": 1 }]
      }
    }
  ]
}
```

The requests are exactly what the oracle was sent, captures included: the
second page of a listing replays the cursor the first page returned, recorded
in the request. A hosted scenario would write `<secret:NAME>` in a header, the
path or a body string; the runner substitutes the value given with
`--secret NAME=VALUE`, and an unresolved reference aborts the run rather than
sending the placeholder.

## The comparison rules (what the comparator asserts)

Written here because both the Node recorder and the Rust runner implement
them; a rule that is not on this list is not normalization, it is a bug.

- **Status**: exact, always.
- **Headers**: the golden's recorded set is the contract — case-insensitive
  names, trimmed values, a missing or changed header fails. Headers the
  golden does not record are not asserted (framework noise: `date`,
  `connection`, `keep-alive`). The A/B flow (no golden) uses the named set in
  `crates/memory-bench/src/replay.rs::NAMED_HEADERS`.
- **Body kind**: `json` / `text` / `empty` must agree.
- **JSON objects**: compared by key. Key order is never asserted; a missing or
  an added key is a diff.
- **JSON arrays**: element order is asserted, unless the entry declares the
  path `unordered` — then both sides sort by canonical JSON text (object keys
  sorted recursively) and compare as multisets.
- **Scalars**: equality. At a path declared in `tolerance`, two numbers that
  differ by at most `ulp` units in the last place are equal — the one place
  the two engines' arithmetic legitimately differs (V8's `Math.log` is its own
  fdlibm port). A difference past the bound
  is reported as `tolerance-exceeded`, named as such.
- **Text bodies**: exact.
- **Path syntax**: dot-separated segments relative to the response body —
  `nextCursor`, `items[*].id`, `trace[0].score`. `*` matches any one segment,
  a trailing `[*]` any array index. Keys containing `.` are not addressable.
- **Volatile fields**: a recorded golden carries the string
  `"<volatile:CLASS>"` where the recorder could not commit to a value, and
  the comparator accepts any value of the class. Classes:
  `id` (non-empty string), `token` (non-empty string),
  `timestamp` (an ISO-8601-shaped string), `string`, `number`, `boolean`,
  `null`, `array`, `object`. A *missing* or *added* field is still a diff:
  structure is contract even where values are not. A journey (no golden)
  expresses the same thing with `normalize.volatile`, whose paths compare by
  shape — same kind, and for arrays the same length, so a cursor may move but
  a list may not silently shrink.
- **Error bodies** are compared wholly: reasons and codes are contract
  (`no such route: METHOD PATH`, `tokens_retired`, private-tier refusals, …).

A failure prints a patch: one line per divergence with the body path, the
named reason, the golden value and the actual value
(`crates/memory-bench/src/diff.rs::render_patches`).

## Using the runner

```sh
cargo run -p memory-bench -- replay --journal <journal.json> --target http://127.0.0.1:18789
cargo run -p memory-bench -- diff --journal journeys.json \
  --left http://127.0.0.1:18789 --right http://127.0.0.1:18790
cargo run -p memory-bench -- workload --out /tmp/corpus-w --seed 20261016 \
  --memories 50000 --namespaces 25 --queries 1000 --journey-out /tmp/journeys.json
cargo run -p memory-bench -- report --results results.json --out report.md
```

Exit codes: `0` matched, `1` divergences or failures, `2` usage or I/O error.
A corpus that writes mutates the target's store, so replay it against a fresh
engine or a snapshot copy, never a live store: two writers on one store is a
correctness hazard, not a test.
