#!/usr/bin/env node
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

/**
 * Folds an `imd render` output into one file that opens with no network, and
 * adds the page furniture imd has no way to express.
 *
 * `imd render` writes the page beside the runtime it needs, which is right for
 * a site and wrong for something you attach to a message. Everything local gets
 * inlined here. The cover, the section bands, the footer and the outline are
 * added here too, for a worse reason: imd drops markdown images silently and
 * has no component for page-level decoration, so none of it can come from the
 * document.
 *
 * The syntax highlighter is dropped. Ten megabytes to colour four code blocks
 * that read fine in monospace, and it is ninety per cent of the output.
 */

const SKIP = new Set(["imd-feature-highlight.js"]);

/**
 * Vertical crop for each band, as an object-position. Reusing one image at
 * different offsets keeps the page coherent and costs nothing; a second
 * picture would read as a second subject.
 */
const BAND_OFFSETS = ["22%", "68%", "45%", "80%", "10%"];

const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

const args = process.argv.slice(2);
const [page, out, cover, footerArt] = args;

if (page === undefined || out === undefined) {
  process.stderr.write(
    "usage: standalone-doc.mjs <rendered.html> <out.html> [cover.jpg] [footer.jpg]\n",
  );
  process.exit(1);
}

const dir = path.dirname(page);
const read = (name) => readFileSync(path.join(dir, name), "utf8");

let html = readFileSync(page, "utf8");

for (const css of [...html.matchAll(/<link[^>]+href="([^"]+\.css)"[^>]*>/g)].map((m) => m[1])) {
  html = html.replace(new RegExp(`<link[^>]+href="${escapeRe(css)}"[^>]*>`), () =>
    `<style>\n${read(css)}\n</style>`,
  );
}

for (const js of [...html.matchAll(/<script[^>]+src="([^"]+\.js)"[^>]*><\/script>/g)].map((m) => m[1])) {
  const pattern = new RegExp(`<script[^>]+src="${escapeRe(js)}"[^>]*></script>`);
  html = html.replace(pattern, () => (SKIP.has(js) ? "" : `<script>\n${read(js)}\n</script>`));
}

/**
 * Forces the light ground.
 *
 * imd picks its ground from the OS colour scheme and exposes no way to pin it —
 * no CLI flag, no frontmatter field, and the viewer never passes the `ground`
 * render option it would need. A document that has to look the same for
 * everyone who opens it cannot be at the mercy of the reader's system setting,
 * so the media query the runtime reads is answered before the runtime loads.
 *
 * The body rule is separate because the ground token lands on an element
 * inside the body, which the body itself cannot read; without it a
 * dark-scheme machine frames the white page in black.
 */
const LIGHT = `
<script>
(function () {
  var real = typeof window.matchMedia === "function" ? window.matchMedia.bind(window) : null;
  var fixed = function (q) {
    return {
      matches: q.indexOf("dark") === -1, media: q, onchange: null,
      addListener: function () {}, removeListener: function () {},
      addEventListener: function () {}, removeEventListener: function () {},
      dispatchEvent: function () { return false; },
    };
  };
  window.matchMedia = function (q) {
    if (q.indexOf("prefers-color-scheme") !== -1) return fixed(q);
    return real === null ? fixed(q) : real(q);
  };
})();
</script>
<style>
  :root { color-scheme: light; }
  body { background: #ffffff; }
</style>`;

/**
 * An outline down the left, built from the headings after the runtime has
 * mounted, tracking the reader on scroll.
 *
 * It hides itself under 1180px rather than collapsing to a hamburger: the
 * document is readable without it, and a navigation control that needs its own
 * open state is a worse trade on a page nobody scrolls twice.
 */
const OUTLINE = `
<nav id="doc-outline" aria-label="Outline"></nav>
<style>
  html { scroll-behavior: smooth; }
  @media (prefers-reduced-motion: reduce) { html { scroll-behavior: auto; } }
  #doc-outline {
    position: fixed; top: 0; width: 14rem; height: 100vh;
    overflow-y: auto; overscroll-behavior: contain;
    padding: 4rem 1rem 3rem 0; box-sizing: border-box;
    font-size: 12px; line-height: 1.5; z-index: 40;
    -webkit-mask-image: linear-gradient(to bottom, transparent 0, #000 2.5rem, #000 calc(100% - 2rem), transparent 100%);
    mask-image: linear-gradient(to bottom, transparent 0, #000 2.5rem, #000 calc(100% - 2rem), transparent 100%);
  }
  @media (max-width: 1180px) { #doc-outline { display: none; } }

  .doc-art { display: block; width: 100%; }

  /* Literal colours rather than the ground tokens: those are declared on the
     imd root, which is a sibling of this element, so var() cannot reach them.
     Pinning the ground makes hardcoding them safe. */
  #doc-outline a {
    display: block; padding: 3px 0 3px 11px;
    border-left: 2px solid transparent;
    color: #74747b; text-decoration: none;
    transition: color 0.15s, border-color 0.15s;
  }
  #doc-outline a.sub { padding-left: 24px; font-size: 11px; }
  #doc-outline a:hover { color: #191c1f; }
  #doc-outline a.here { color: #191c1f; border-left-color: #494fdf; }
</style>
<script>
(function () {
  var mount = function () {
    var nav = document.getElementById("doc-outline");
    if (nav === null) return;
    var heads = [].slice.call(document.querySelectorAll("h2, h3"));
    if (heads.length < 3) { nav.remove(); return; }

    // Sit just left of the text, not at the window edge. On a wide monitor the
    // column can be a thousand pixels in, and an outline pinned to the frame
    // reads as belonging to the browser rather than to the document.
    var column = function () {
      var h1 = document.querySelector("h1");
      var box = (h1 === null ? document.body : h1.parentElement).getBoundingClientRect();
      return { left: box.left, width: box.width };
    };

    var GAP = 40;
    var place = function () {
      var col = column();
      var width = nav.offsetWidth || 224;
      var left = col.left - width - GAP;
      if (left < 12) {
        nav.style.display = "none";
        return false;
      }
      nav.style.display = "";
      nav.style.left = Math.round(left) + "px";
      return true;
    };

    // The art is full-bleed and the rail is fixed over the left of the window,
    // so at either end of the page they occupy the same pixels. Rather than
    // hiding the rail, shorten it: it starts below whatever is left of the
    // cover and stops above the footer, and is pinned to the full height in
    // between.
    var cover = document.getElementById("doc-cover");
    var footer = document.getElementById("doc-footer");
    var clear = function () {
      var floor = window.innerHeight;
      var top = cover === null ? 0 : Math.max(0, Math.min(cover.getBoundingClientRect().bottom, floor));
      var bottom = footer === null ? floor : Math.max(top, Math.min(floor, footer.getBoundingClientRect().top));
      nav.style.top = Math.round(top) + "px";
      nav.style.height = Math.round(bottom - top) + "px";
      nav.style.paddingTop = top > 0 ? "1.5rem" : "4rem";
    };

    var links = heads.map(function (h, i) {

      if (h.id === "") h.id = "sec-" + i;
      var a = document.createElement("a");
      a.href = "#" + h.id;
      a.textContent = h.textContent;
      if (h.tagName === "H3") a.className = "sub";
      a.addEventListener("click", function (e) {
        e.preventDefault();
        h.scrollIntoView({ behavior: "smooth", block: "start" });
      });
      nav.appendChild(a);
      return a;
    });

    // Nearest heading at or above the top quarter of the viewport, which is
    // what a reader would point at if asked where they are.
    var mark = function () {
      var best = 0;
      for (var i = 0; i < heads.length; i += 1) {
        if (heads[i].getBoundingClientRect().top <= window.innerHeight * 0.25) best = i;
      }
      for (var j = 0; j < links.length; j += 1) {
        links[j].classList.toggle("here", j === best);
      }
      var active = links[best];
      if (active !== undefined) {
        var box = nav.getBoundingClientRect();
        var at = active.getBoundingClientRect();
        if (at.top < box.top + 40 || at.bottom > box.bottom - 40) {
          active.scrollIntoView({ block: "center" });
        }
      }
    };

    var queued = false;

    window.addEventListener("scroll", function () {
      if (queued) return;
      queued = true;
      requestAnimationFrame(function () { queued = false; clear(); mark(); });
    }, { passive: true });
    window.addEventListener("resize", function () { place(); clear(); });
    place();
    clear();
    mark();
  };
  // After the runtime has mounted, so headings the document produced exist.
  if (document.readyState === "complete") setTimeout(mount, 400);
  else window.addEventListener("load", function () { setTimeout(mount, 400); });
})();
</script>`;

if (cover !== undefined) {
  const b64 = readFileSync(cover).toString("base64");
  const type = cover.endsWith(".png") ? "image/png" : "image/jpeg";
  const uri = `data:${type};base64,${b64}`;

  // Width and the side margins live in the .doc-art class, not here: an inline
  // declaration outranks it, and the class is what tracks the text column.
  const band = (h, pos, top, bottom) =>
    `<img alt="" class="doc-art" src="${uri}" ` +
    `style="height:${h};object-fit:cover;object-position:center ${pos};` +
    `margin-top:${top};margin-bottom:${bottom}">`;

  // Section bands are placed after mount for the same reason the outline is:
  // the rendered file contains no headings, the runtime creates them.
  const bands = `
<script>
(function () {
  var uri = document.getElementById("doc-cover").getAttribute("src");
  var offsets = ${JSON.stringify(BAND_OFFSETS)};
  var place = function () {
    var heads = [].slice.call(document.querySelectorAll("h2"));
    // Every third section, not every one. A band before each of eleven
    // headings stops marking anything as a break.
    heads.slice(1).forEach(function (h, i) {
      if ((i + 1) % 3 !== 0) return;
      var img = document.createElement("img");
      img.alt = "";
      img.src = uri;
      img.style.cssText =
        "display:block;width:100%;height:74px;object-fit:cover;object-position:center " +
        offsets[i % offsets.length] + ";margin:3.5rem 0 3rem;opacity:0.85";
      h.parentNode.insertBefore(img, h);
    });
  };
  if (document.readyState === "complete") setTimeout(place, 400);
  else window.addEventListener("load", function () { setTimeout(place, 400); });
})();
</script>`;

  html = html.replace(
    /<body([^>]*)>/,
    (_m, attrs) =>
      `<body${attrs}>\n` +
      LIGHT +
      band("clamp(190px,30vh,350px)", "40%", "0", "2.5rem").replace("<img ", '<img id="doc-cover" ') +
      OUTLINE +
      bands,
  );

  const closing =
    footerArt === undefined
      ? band("clamp(150px,24vh,280px)", "82%", "4rem", "0").replace("<img ", '<img id="doc-footer" ')
      : `<img alt="" id="doc-footer" class="doc-art" src="data:${footerArt.endsWith(".png") ? "image/png" : "image/jpeg"};base64,` +
        `${readFileSync(footerArt).toString("base64")}" ` +
        `style="height:clamp(150px,24vh,280px);object-fit:cover;object-position:center 50%;` +
        `margin-top:4rem;margin-bottom:0">`;
  html = html.replace(/<\/body>/, closing + "\n</body>");
}

writeFileSync(out, html, "utf8");
const mb = (Buffer.byteLength(html) / 1_000_000).toFixed(2);
process.stdout.write(`${out}  ${mb} MB\n`);
