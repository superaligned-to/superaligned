# Costs, traces and pagination verification

## Scope

Provider-reported AI attempt ledger and exact integer cost arithmetic, explicit Codex API-equivalent estimates separate from recorded bills, Costs navigation and charts, recorded live recall paths, stable faster 3D and richer 2D rendering, access-key setup for Claude Code/Codex/OpenCode, independently scrolling activity lists, and list/search pagination.

## Checks

- Server `check:all`: 1545 tests passed, followed by contract 7, acceptance 18 and parity 3; types, build and repository guards passed.
- UI: 137 tests passed; types and production build passed. Targeted graph, live trace, controls and shell checks passed again after the last control changes.
- Browser: real local installation at desktop 1440px and mobile 390px. Costs, access setup, access keys, activity and graph had no page errors, alerts or horizontal document overflow.
- Activity session/event panes scroll independently on both viewport sizes.
- Real API continuation checked for access keys, documents and Janitor runs with a page size of one; namespaces correctly terminated its single-page result. Memory inventory loaded 100 of 1625 matching records through two API pages.
- Live recall switch enabled and polled without errors; unit test verifies actual recorded-edge playback, playground exclusion and cancellation cleanup.
- 3D entry fits the graph and uses legible light-theme labels. Earlier same-data benchmark on 1790 nodes/4851 edges reduced orbit JS+canvas work from 141.01ms to 16.51ms per frame; unchanged idle redraws are skipped. This is not an end-to-end frame-rate claim.
- Single-day charts now display a point, verified during the visual pass.

## Review and limits

Manual review covered authentication/cursor binding, refusal indexing, integer arithmetic, unknown usage/billing, async cancellation and pagination contracts. Separate ce-code-review could not launch because the host's agent-thread limit was reached. No independent review is claimed for this change.

Known runtime conditions: the local embedding provider is returning quota errors; failed attempts without reported usage remain unknown rather than being assigned a made-up cost. Codex usage has an API-equivalent estimate, not a provider invoice. GitHub Actions has an account billing/spending restriction previously confirmed in this session; local verification does not claim that remote CI ran.

The existing Vite bundle-size advisory remains. See the pagination API document for cursor lifetime and lookup-table behavior.
