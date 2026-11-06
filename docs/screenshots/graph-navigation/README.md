# Graph navigation overhaul

Screenshots of the graph as a navigable map, captured against the live local
corpus (5,790 memories / 114 regions) in headless Chromium at 1440×900, dark
theme unless noted.

| File | What it shows |
| --- | --- |
| `graph-fit.png` | The fitted semantic map: organic regions, always-on names taken from the dominant entity, region hulls on by default. Captured when far zoom still drew a bounded dot sample. |
| `graph-search.png` | Searching `runner architecture`: 147 matches rolled up by region, everything unrelated dimmed, matching regions kept lit. |
| `graph-memory.png` | Entering a search result: the camera lands on the memory, its edges draw with their kinds and confidences, and the inspector answers where it came from (session, quote, tags) and what it relates to. |
| `graph-region.png` | Clicking inside a region: the camera frames the neighborhood and the panel opens on summary, memories, people, sources, and timeline. |
| `graph-timeline.png` | *Removed.* The timeline lens: one lane per community, a real date axis, dots positioned by when the store learned them. Kept as a record of that iteration. |
| `graph-recent.png` | *Removed.* The recent lens: the change ledger for the window, with a count badge and the map dimmed to what changed. Kept as a record. |
| `graph-light.png` | The same fitted map in the light theme. |
| `graph-live-installed.png` | The installed build served by the local daemon at `127.0.0.1:8787`, after `pnpm build` and a restart. |

Verified in the same session: search dimming and fly-to; region and memory
inspectors; keyboard `/`, `Esc`, `Home`, `l`; the trail panel recording the
path; the links toggle restoring background edges.

Later iteration (2026-09-27): the lens switcher, the timeline layout, and the
recent-changes panel were removed — the map is the semantic reading only — and
the far-zoom dot sample went with them, so every memory is painted at every
zoom. Keyboard focus is the app's soft accent halo rather than a hard outline,
and the wheel zooms about the pointer instead of the frame centre.
