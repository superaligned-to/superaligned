# Documentation

Start with [Set up memory](setup.md) for the local service or to configure a
client for a secured remote service. The OSS docs describe local operation and
generic client authentication; they do not document hosted identity providers
or account administration.

## Install and operate

| Document | What it covers |
|---|---|
| [setup.md](setup.md) | Source install (no tagged binary release yet), local service setup, secured remote-client authentication, storage choices, moving between stores, harness wiring |
| [runbooks/rust-cutover.md](runbooks/rust-cutover.md) | The engine cutover and rollback drill, with the evidence status stated |
| [document-import.md](document-import.md) | How "save this document" works and what is still missing; written as a proposal with today's behaviour marked |

## Performance

| Document | What it covers |
|---|---|
| [perf/2026-10-19-readme-benchmarks.md](perf/2026-10-19-readme-benchmarks.md) | The README's latency, startup and determinism numbers, with the method and the limits |
| [perf/budgets.md](perf/budgets.md) | The UI performance budgets, which rows run in CI and which are release checks |
| [perf/2026-10-16-ui-after.md](perf/2026-10-16-ui-after.md) | The second UI measurement round: the cache, route splitting and the optimisations that were refused |
| [research/](research/) | The human-readable research notes behind the storage, recall, correction and cost decisions |

Research dossiers describe the upstream code and implementation choices at the
time they were written. Their procedural-mining and recall-section inventories
are historical evidence, not memory's current feature or API reference.

## Media and evidence

- [media/README.md](media/README.md): the synthetic graph and handoff
  recordings, how they were made and what they do not show.
- `screenshots/`: historical UI captures; evidence for the reports above, not a
  current product tour.

## Repository and contributing

- [../README.md](../README.md): what memory does, install, harnesses, storage.
- [../ARCHITECTURE.md](../ARCHITECTURE.md): crate boundaries, the storage port,
  the read path and why two engines exist.
- [../CONTRIBUTING.md](../CONTRIBUTING.md): toolchain pins, the gate, the
  authoritative tree, commit and PR rules, published budgets.
- [../CHANGELOG.md](../CHANGELOG.md): unreleased changes and current state.
- [../SECURITY.md](../SECURITY.md): the private vulnerability route.

## Stage A identity notes

- Binary downloads are not published yet; install instructions use a source
  checkout until a real release exists. No product domain or DNS cutover is
  claimed here.
- The 2026-11-06 browser-storage migration reads `nevermem.settings` and
  `nevermem-theme` only as one-time migration inputs. New storage uses
  `memory.settings` and `memory-theme`; old values are removed after copying or
  when a new value already exists.
- The 2026-11-06 graph-preference migration moves `nm-theme` and `nm-scope` only
  as one-time inputs to `memory.graph-theme` and `memory.graph-scope`.
- Historical changelog, research, measured-performance, migration and cutover
  reports retain the names and paths that were true when recorded. The handoff
  recording, screenshots and retained brand images are generated/legacy
  artwork; refresh them from their owning sources rather than editing generated
  evidence by hand.
- OSS and EE are separate repositories. Hosted deployment and account-policy
  documentation belongs to EE; this index covers the OSS local service and its
  generic remote-client support.
