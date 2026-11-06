# UI routing polish

Captures are desktop (about 1309 x 748 viewport, light theme) of `/review` after pressing Tab once on a fresh load. Before is the build at 7065442 (main); after is the routing-polish branch. Mobile (390 px) was checked in an iframe of that width across all twelve views: no horizontal page overflow on any view, so no layout change was made.

| Before | After | Why |
| --- | --- | --- |
| ![review before](review-desktop-light-before.jpg) Tab shows nothing: no skip link, a keyboard reader tabs through every navbar entry first | ![review after](review-desktop-light-after.jpg) "skip to content" appears on first Tab and moves focus to the main landmark | A keyboard path past the navbar |
| `review`, `Agent activity` and `Memory tiers` drew their own `h1` with a private size and casing (`text-[24px]` lowercase, `text-2xl`) | All three use the shared `Title` (first letter uppercase, same scale) | One title treatment across views; "Review" now matches "Costs" |

No colour was changed, so no contrast numbers moved. Not changed, with the reason: the 2px solid and 3px halo focus spellings stay as they are, because unifying to the 3px 0.22 halo would weaken the focus indicator on navigation items.
