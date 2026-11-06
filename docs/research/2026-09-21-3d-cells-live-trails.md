# 3D Cells, live trails on by default, and dropping the cluster grid

## Scope

- Cells is now solved in three dimensions: a community is a ball rather than a
  disc, and communities pack as balls, so 3D is a genuinely volumetric
  arrangement rather than the flat plan with a jittered third axis.
- The `cluster grid` layout is removed. The layout list is now `cells` and
  `orbital` in both dimensions.
- Live recall trails run by default. The `Live recalls` toggle is gone; trails
  are withheld only where reading them would be wrong (a private or forced
  tier, a past instant, or while your own recall owns the overlay).

## How 3D Cells works

`apps/ui/src/graph/layouts.ts` gains `layoutSolution3`, which for `cells` calls
`cells3`. It mirrors the 2D algorithm one dimension up: each community's lead
holds the centre, members fill concentric spherical shells at the ring-by-ring
spacing, and the shell capacity uses the sphere's area (`4πr²/s²`, held to 0.8
so the golden-angle spiral never sinks below one diameter). Balls then pack by
tangent placement, trying 64 directions against each placed neighbour and
taking the candidate nearest the origin that clears every other ball; more than
128 communities fall back to a layered lattice.

`apps/ui/src/graph/engine.ts` solves through `#solve`, which is now
three-dimensional-aware and carries a `#targetZ`. The transition tween
interpolates depth on the same curve as x and y, so entering the volume reads
as the arrangement unfolding. A solved layout still holds still once it lands —
3D Cells does not run the force solver.

## Checks

- UI `check-types` and production build passed; 142 tests passed (was 139).
- `layouts.test.ts` adds two 3D cases: six communities pack as non-overlapping
  volumes with |z| beyond 40, and a 900-node fragmentation stays packed through
  the lattice fallback.
- `graph.test.tsx` asserts the recall journal is polled with no user action and
  that the toggle label is gone.
- Browser, real local installation at 1440px: entering 3D renders the
  community balls and orbits with depth falloff; the layout list reads
  `["cells","orbital"]`; a recall performed by a separate `cli:codex` token
  while the graph was open replayed without any toggle, shown as
  `live-trace-verify · 12 memories`. No page errors, no horizontal overflow.

## Limits

- The layout select stays disabled in 3D, so `orbital` remains a flat-only
  choice. 3D is deliberately the solved Cells arrangement; the flat force
  solver is quadratic and is not something to run over a large graph on a
  volume's behalf.
- The `step3` force solver is now only reachable by direct state, not through
  the UI. It is left in place rather than removed in the same change.
