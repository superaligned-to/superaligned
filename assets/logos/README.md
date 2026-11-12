# Logos

`works-with-dark.svg` and `works-with-light.svg` list the agent hosts BFM connects to. The README picks one by color scheme. Each strip is one composite SVG with the text outlined, so it looks the same everywhere.

## Sources

Marks are the official full-color marks from [@lobehub/icons-static-svg](https://www.npmjs.com/package/@lobehub/icons-static-svg) 1.102.0 (MIT). Brand colors were checked against [simple-icons](https://github.com/simple-icons/simple-icons) 16.37.0 (data is CC0).

| Host | File used | Treatment |
| --- | --- | --- |
| Claude Code | `claudecode-color.svg` | Brand color `#D97757` |
| Codex | `codex-color.svg` | Gradient mark on its white tile |
| OpenCode | `opencode.svg` | Monochrome brand, theme text color |
| OpenClaw | `openclaw-color.svg` | Brand red with gradient |
| OMP | none | Name only, no official mark found |
| Cursor | `cursor.svg` | Monochrome brand (`#000000`), theme text color |
| Gemini CLI | `geminicli-color.svg` | Gradient glyph on its dark tile |
| Copilot CLI | `copilot-color.svg` | Official multicolor Copilot mark |
| Kiro CLI | `kiro-color.svg` | Brand purple tile |
| Amp | `amp-color.svg` | Brand color `#F34E3F` |
| Cline CLI | `cline.svg` | Monochrome brand (`#18181B`), theme text color |
| Devin CLI | `devin-color.svg` | Brand blues and green |
| Claude Desktop (MCP) | `claude-color.svg` | Brand color `#D97757` |

OpenCode, Cursor and Cline publish monochrome marks only, so they follow the theme text color (`#1f2328` on light, `#e6edf3` on dark). No mark is redrawn or invented.

## Contrast

A mark color that falls under 3:1 against the page background (`#ffffff` light, `#0d1117` dark) is moved along its own lightness until it reaches 3:1. Tile backgrounds (the white Codex tile, the dark Gemini CLI tile, the Kiro tile) are left as designed. The ratio is the color against the page background.

| Mark | Theme | Original | Adjusted | Ratio before | Ratio after |
| --- | --- | --- | --- | --- | --- |
| Codex glyph | light | `#B1A7FF` | `#9183ff` | 2.13 | 3.05 |
| Codex glyph | light | `#7A9DFF` | `#668eff` | 2.59 | 3.05 |
| Gemini CLI glyph | light | `#B381DD` | `#b17ddc` | 2.96 | 3.07 |
| Copilot | light | `#109df2` | `#0d9bf0` | 2.95 | 3.02 |
| Copilot | light | `#aad445` | `#7a9e24` | 1.72 | 3.11 |
| Copilot | light | `#ffd400` | `#ad9000` | 1.43 | 3.10 |
| Copilot | light | `#ffb152` | `#dc7900` | 1.80 | 3.10 |
| Copilot | light | `#3dcbff` | `#009dd6` | 1.88 | 3.09 |
| Copilot | light | `#f8adfa` | `#ef48f4` | 1.70 | 3.04 |
| Devin | light | `#21C19A` | `#1da785` | 2.29 | 3.04 |
| OpenClaw | dark | `#991B1B` | `#bc2121` | 2.28 | 3.04 |

Claude (`#D97757`, 3.12 on light), Amp (`#F34E3F`, 3.52) and the other Devin colors already pass on both themes.

## Layout

Marks are scaled to fit a 28 px square and centered on the row's center line by their drawn shape, so every logo center sits within 0.001 px of the line. Names use one baseline per row, set from the cap height of the font.

All names and marks belong to their owners. Their use here only says that BFM works with them and does not imply endorsement.
