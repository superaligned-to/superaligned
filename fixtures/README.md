# Fixtures

Synthetic test corpora consumed by the Rust test suites. Commit only synthetic data: no real memory content, prompts, credentials, or tokens.

| Corpus | Consumed by |
| --- | --- |
| `aclp/context-result.schema.json` | `bfm-server/src/aclp/tests.rs` |
| `config/config-cases.json` | `bfm-tests/tests/config/round_trip.rs` |
| `config/doctor-cases.json` | `bfm-tests/tests/config/doctor_golden.rs` |
| `curation/curation-cases.json` | `bfm-tests/tests/curation/ledgers.rs` |
| `curation/import-cases.json` | `bfm-tests/tests/curation/import.rs` |
| `curation/memory-ops-cases.json` | `bfm-tests/tests/curation/correction.rs` |
| `lifecycle-matrix.json` | `bfm-tests/tests/lifecycle/matrix.rs` |
| `parity/{baseline,queries,graph-queries,recall-vectors}.json` | `bfm-tests/tests/parity/recall_floors.rs` |
| `recall/source-turns.json` | `bfm-tests/tests/parity/recall_sources.rs` |
| `wire/http-transport-cases.json` | `bfm-tests/src/http_bridge.rs` |

`parity/baseline.json` is the recall floor: assert against it, never move it to match a regression.
