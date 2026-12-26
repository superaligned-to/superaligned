# Fixtures

Synthetic test corpora consumed by the Rust test suites. Commit only synthetic data: no real memory content, prompts, credentials, or tokens.

| Corpus | Consumed by |
| --- | --- |
| `config/config-cases.json` | `superaligned-tests/tests/config/round_trip.rs` |
| `briefs/leaked.txt`, `briefs/kept.txt` | `superaligned-tests/tests/eval/task_briefs.rs` |
| `hook-recall/cases.json` | `superaligned-tests/tests/wire/hook_recall.rs`, `workers/default/tests/injection.rs` |
| `changed-facts/cases.json` | `superaligned-engine/src/service/service/changed_facts_tests.rs` |
