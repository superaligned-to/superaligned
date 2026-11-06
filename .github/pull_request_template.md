## What changed

<!-- One or two sentences. Name the surface: crate, app, docs, or gate. -->

## Why

<!-- The problem, and what breaks or stays expensive if this does not land. -->

## How it was verified

<!-- Commands and results, not a claim. -->

- [ ] `pnpm check:all`
- [ ] `pnpm check:rust` (if the Rust workspace changed)
- [ ] Zero-skip database run with PostgreSQL 18 and Redis 8
      (`MEMORY_TEST_DATABASE_URL`, `MEMORY_TEST_REDIS_URL`)
- [ ] Tests added or updated: <!-- file names -->
- [ ] Recorded fixtures regenerated, not hand-edited (if any changed)

Skipped lanes and why:

## Risk and rollback

<!-- What could break for a stored format, a wire answer, a config key or a
     running install, and how to undo it. Write "none" if it is a docs-only
     change. -->

## Budgets

<!-- Delete rows that do not apply. The rules are in CONTRIBUTING.md. -->

- [ ] No new storage driver, or one removed
- [ ] No new config key, or one removed
- [ ] No new MCP tool, or one removed
- [ ] No new GitHub workflow, or one folded
- [ ] If a count moved: the rule, the guard and a `CHANGELOG.md` line are in this
      PR

## Screenshots

<!-- Required for a visible UI change: desktop and mobile widths. Remove this
     section when nothing visible changed. -->

## Security

<!-- Does this touch credentials, auth, logging, purge or egress? If yes, say
     what you checked. Never paste a secret or a token here. -->
