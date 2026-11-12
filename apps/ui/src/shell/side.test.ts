import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const read = (p: string): string => readFileSync(p, "utf8");

const side = read("src/shell/side.css");

const tokens = read("src/design/tokens.css");

const topLevel = (css: string): string[] => {
  const out: string[] = [];

  let depth = 0;

  let start = 0;

  for (let i = 0; i < css.length; i++) {
    if (css[i] === "{") {
      depth++;
    } else if (css[i] === "}") {
      depth--;

      if (depth === 0) {
        out.push(css.slice(start, i + 1));
        start = i + 1;
      }
    }
  }

  return out;
};

describe("desktop titlebar", () => {
  it("reserves the inset only under the overlay titlebar", () => {
    expect(tokens).toContain(':root[data-titlebar="overlay"]');
    expect(tokens).not.toContain(":root[data-desktop]");
  });

  it("keeps links in the drag strip clickable", () => {
    expect(side).toMatch(/\[data-titlebar="overlay"\] \.side__brand \{[^}]*-webkit-app-region: no-drag;/);
  });

  it("starts the page below the drag strip instead of scrolling under it", () => {
    expect(side).toMatch(/\[data-titlebar="overlay"\] \.shell__main \{[^}]*margin-top: var\(--ui-inset-top\);/);
    expect(side).toMatch(/\[data-titlebar="overlay"\] \.shell__drag \{[^}]*background: var\(--ui-canvas\);/);
  });
});

describe("collapsed sidebar", () => {
  it("hides labels visually, not from assistive technology", () => {
    expect(side).not.toMatch(/\.side__label[^{]*\{[^}]*display: none/);
  });

  it("keeps the namespace picker reachable", () => {
    expect(side).not.toMatch(/\.side__ns-row\s*\{[^}]*display: none/);
  });

  it("tells statuses apart by shape as well as color", () => {
    expect(side).toMatch(/\.shell__dot--warn \{[^}]*clip-path/);
    expect(side).toMatch(/\.shell__dot--down \{[^}]*border-radius: 0/);
  });
});

describe("hover styles", () => {
  it.each(["src/shell/side.css", "src/shell/layout.css", "src/index.css", "src/controls/styles.css"])(
    "%s applies hover only on fine pointers",
    (file) => {
      const loose = topLevel(read(file)).filter((rule) => {
        const head = rule.split("{")[0] ?? "";

        return head.includes(":hover") && !head.includes(":focus") && !head.trimStart().startsWith("@");
      });

      expect(loose).toEqual([]);
    },
  );
});
