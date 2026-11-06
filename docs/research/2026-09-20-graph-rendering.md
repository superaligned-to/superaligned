# Stable cells and bounded graph rendering

The default remains **cells**. It now computes a deterministic arrangement when data changes instead of running pairwise forces every frame. Each community reserves the visible central node's radius, packs surrounding nodes in rings with a gap, and occupies a separate circular footprint. Highly fragmented graphs use bounded row packing after 128 communities, avoiding cubic placement work.

Large graphs (over 400 nodes) batch ordinary node fills by category and status, cull offscreen nodes, and show relationships on focus. Hub labels have a collision check. Unchanged 2D frames skip painting; hidden tabs skip simulation and drawing. Canvas pixel density is capped at 2. Orbital and 3D remain optional animated views.

## Evidence

Local headless Chromium, 1440 × 1000 viewport, actual filesystem corpus of 1,769 nodes and 4,794 edges. Mean of 30 frames after one warm-up frame, timing the combined simulation and canvas draw calls:

| Work | Previous cells | Updated cells |
| --- | ---: | ---: |
| Idle frame | 49.62 ms | 0.003 ms |
| Pan frame | 53.64 ms | 3.92 ms |

These timings measure JavaScript/canvas command work in this environment, not an end-to-end frame-rate guarantee. GPU rasterization, different hardware, and animated modes can differ. The updated large graph intentionally omits background edges until focus.

Tests verify that large default layouts remain still, unchanged frames do not paint, camera/theme changes repaint, and circular cells preserve gaps around hubs and between communities.

## Sources

- [MDN: Optimizing canvas](https://developer.mozilla.org/en-US/docs/Web/API/Canvas_API/Tutorial/Optimizing_canvas): batch drawing calls, avoid repeated work, reduce unnecessary detail.
- [D3: Force simulations](https://d3js.org/d3-force/simulation): static layouts can stop automatic simulation and run bounded work.
- [D3: Collision force](https://d3js.org/d3-force/collide): visible radii must participate in overlap constraints.

No D3 or worker dependency was added. A deterministic layout eliminates the default view's continuous force cost; worker migration was unnecessary for the measured workload.

## Follow-up: retain detail and fix 3D simulation

On the live 1,790-node, 4,851-edge graph, a 30-frame Chromium canvas benchmark measured:

| Workload | Previous | Updated |
| --- | ---: | ---: |
| 2D pan | 3.94 ms | 5.50 ms |
| 3D orbit | 141.01 ms | 16.51 ms |
| 3D idle | 140.89 ms | below timer resolution |

The 2D increase restores a bounded sample of relationships, hollow entity outlines, and zoom-dependent labels. Cells positions remain unchanged. Fixed 3D layouts no longer run the quadratic force loop. Distant tiny nodes use one disc, offscreen nodes are culled, labels avoid collisions, and settled scenes skip painting. Measurements cover JavaScript simulation and canvas submission, not end-to-end display latency. Browser screenshots also confirmed an unchanged canvas after an idle interval in 3D.
