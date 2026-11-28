# Fixtures

Synthetic test corpora consumed by the Rust test suites. Commit only synthetic data: no real memory content, prompts, credentials, or tokens.

| Corpus | Consumed by |
| --- | --- |
| `aclp/context-result.schema.json` | `bfm-engine/src/server/aclp/tests.rs` |
| `config/config-cases.json` | `bfm-tests/tests/config/round_trip.rs` |
| `config/doctor-cases.json` | `bfm-tests/tests/config/doctor_golden.rs` |
| `curation/curation-cases.json` | `bfm-tests/tests/curation/ledgers.rs` |
| `parity/{baseline,queries,graph-queries,recall-vectors}.json` | `bfm-tests/tests/parity/recall_floors.rs` |
| `recall/source-turns.json` | `bfm-tests/tests/parity/recall_sources.rs` |

`parity/baseline.json` is the recall floor: assert against it, never move it to match a regression.
