# Light theme and copy review

The light theme keeps Nevermem's Geist typography, teal accent, panel layout, and graph colors. It uses white panels on a gray page, with a darker teal for readable links and charts. Light is the initial theme; the top-bar toggle saves the selected theme in this browser. Changes also follow across tabs.

## Craft report

Checked: shared components, navigation, forms, chart labels, graph rendering, Activity, Memory tiers, Settings, keyboard navigation, and a 390px mobile layout.

| Before | After | Why |
| --- | --- | --- |
| Black backgrounds and white borders embedded in components | Theme tokens across views, menus, charts, and inputs | Both themes use the same controls and layout. |
| Pale graph nodes and labels | Darker graph colors and ink in light mode, including 3D rendering paths | Nodes and selected labels remain readable on gray. |
| Small all-caps page titles and section labels | Larger page titles and sentence-case labels | Separate page hierarchy from table metadata. |
| Repeated Activity and Memory tiers introductions | Removed | The heading and controls already identify the page. |
| Two explanatory blocks above the memory list | Collapsed “About memory tiers” disclosure | Keep access rules available without pushing the list down. |
| Verbose settings and graph instructions | Shorter copy retaining inheritance, audit, and access rules | Remove narration without hiding consequences. |
| No global keyboard outline or reduced-motion exception for panel entry | Shared visible outline and reduced-motion rule | Keep navigation discoverable without mouse or animation. |

Passed: 115 UI tests, TypeScript build, and production bundle. Keyboard navigation test includes the new theme control. Theme tests cover shared subscribers, blocked local storage, and cross-tab changes. Browser checks verified theme switching, saved dark mode after navigation/reload, Activity charts, memory inventory, graph controls, Settings, and mobile layout. No uncaught page errors observed.

Measured light-theme text contrast on white: main text 15.10:1, secondary text 6.47:1, muted text 4.99:1, teal 4.91:1. This is a token check, not a complete accessibility certification.

Left alone: graph layout and memory behavior; audit and privacy notices; data already recorded by agents; functional detail in parameter help. The existing production bundle-size warning remains (about 567 kB uncompressed).

Verdict: ready for use. Screenshots use synthetic data. The desktop memory/graph captures precede a final shortening of their audit notices; layout and theme are unchanged.

## Screenshots

- [Activity, light](activity-light.png)
- [Activity, dark](activity-dark.png)
- [Memory tiers](memories-light.png)
- [Graph](graph-light.png)
- [Settings](settings-light.png)
- [Memory tiers, mobile](memories-mobile.png)
