# Logos

`works-with-dark.svg` and `works-with-light.svg` list the agent hosts Superaligned connects to. The README picks one by color scheme. Each strip is one composite SVG with the text outlined, so it looks the same everywhere.

## Sources

| Host                 | Source                                                                                               | Treatment                                 |
| -------------------- | ---------------------------------------------------------------------------------------------------- | ----------------------------------------- |
| Claude Code          | `claudecode-color.svg`, @lobehub/icons-static-svg 1.102.0 (MIT)                                      | Brand color `#D97757`                     |
| Codex                | `codex-color.svg`, @lobehub/icons-static-svg                                                         | Gradient glyph on its own white tile      |
| OpenCode             | `opencode.svg`, @lobehub/icons-static-svg                                                            | Black tile, white mark                    |
| OpenClaw             | `openclaw-color.svg`, @lobehub/icons-static-svg                                                      | Brand red with gradient                   |
| OMP                  | `packages/collab-web/public/favicon.svg` in [oh-my-pi](https://github.com/can1357/oh-my-pi) (MIT)    | Official gradient mark on the black tile  |
| Cursor               | `cursor.svg`, @lobehub/icons-static-svg                                                              | Black tile, white mark                    |
| Gemini CLI           | `geminicli-color.svg`, @lobehub/icons-static-svg                                                     | Gradient glyph on its own dark tile       |
| Copilot CLI          | `githubcopilot.svg`, [simple-icons](https://github.com/simple-icons/simple-icons) 16.37.0 (CC0 data) | The GitHub Copilot mark on the black tile |
| Kiro CLI             | `kiro-color.svg`, @lobehub/icons-static-svg                                                          | Brand purple tile                         |
| Amp                  | `amp-color.svg`, @lobehub/icons-static-svg                                                           | Brand color `#F34E3F`                     |
| Cline CLI            | `cline.svg`, @lobehub/icons-static-svg                                                               | Black tile, white mark                    |
| Devin CLI            | `devin-color.svg`, @lobehub/icons-static-svg                                                         | Brand blues and green                     |
| Claude Desktop (MCP) | `claude-color.svg`, @lobehub/icons-static-svg                                                        | Brand color `#D97757`                     |

No mark is redrawn or invented. The OMP mark is the vector from the project's own repository: it is the gradient `path` of that file, drawn on our tile instead of the file's dark rounded square.

## Tiles

A mark whose official color is black, white or near either (OpenCode, Cursor, Cline, GitHub Copilot) sits on a black rounded square, and so does OMP, whose mark is a light gradient made for a dark background. Every tile is 28 px with an 8 px radius, and the mark is fitted into a 16 px square in the middle. The tile is the same in both themes. On the dark theme it gets a 1 px border in `#3d444d` so its edge reads against the page.

Marks that carry their own tile (Codex, Gemini CLI, Kiro CLI) and colored marks (Claude, Amp, OpenClaw, Devin) are left as designed.

## Contrast

A mark color outside a tile that falls under 3:1 against the page background (`#ffffff` light, `#0d1117` dark) is moved along its own lightness until it reaches 3:1. Tile backgrounds are left as designed.

| Mark             | Theme | Original  | Adjusted  | Ratio before | Ratio after |
| ---------------- | ----- | --------- | --------- | ------------ | ----------- |
| Codex glyph      | light | `#B1A7FF` | `#9183ff` | 2.13         | 3.05        |
| Codex glyph      | light | `#7A9DFF` | `#668eff` | 2.59         | 3.05        |
| Gemini CLI glyph | light | `#B381DD` | `#b17ddc` | 2.96         | 3.07        |
| Devin            | light | `#21C19A` | `#1da785` | 2.29         | 3.04        |
| OpenClaw         | dark  | `#991B1B` | `#bc2121` | 2.28         | 3.04        |

Claude (`#D97757`, 3.12 on light), Amp (`#F34E3F`, 3.52) and the other Devin colors already pass on both themes.

## Layout

Marks are scaled to fit a 28 px square and centered on the row's center line by their drawn shape, so every logo center sits within 0.001 px of the line. Names use one baseline per row, set from the cap height of the font.

All names and marks belong to their owners. Their use here only says that Superaligned works with them and does not imply endorsement.
