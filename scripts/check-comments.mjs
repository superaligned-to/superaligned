#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { basename, dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SHELL_SHEBANG_RE = /^#!\s*(?:\/usr\/bin\/env\s+(?:-S\s+)?)?(?:[^\s/]*\/)*(?:bash|zsh|dash|ash|ksh|sh)\b/;
const DOCKER_DIRECTIVE_RE = /^#\s*(?:syntax|escape)\s*=/i;
const HEREDOC_RE = /^(-?)[ \t]*(?:'([^']+)'|"([^"]+)"|\\([^\s;|&()<>]+)|([A-Za-z_][A-Za-z0-9_.-]*))/;

function skipQuoted(src, start, quote, allowEscapes, lineRef) {
  let i = start;
  while (i < src.length) {
    const ch = src[i];
    if (allowEscapes && ch === "\\" && i + 1 < src.length) {
      if (src[i + 1] === "\n") lineRef.line += 1;
      i += 2;
      continue;
    }
    if (ch === quote) return i + 1;
    if (ch === "\n") lineRef.line += 1;
    i += 1;
  }
  return i;
}

function skipTomlMultiline(src, start, quote, allowEscapes, lineRef) {
  let i = start;
  while (i < src.length) {
    const ch = src[i];
    if (allowEscapes && ch === "\\" && i + 1 < src.length) {
      if (src[i + 1] === "\n") lineRef.line += 1;
      i += 2;
      continue;
    }
    if (ch === quote) {
      let count = 0;
      while (i + count < src.length && src[i + count] === quote) count += 1;
      if (count >= 3) return i + Math.min(count, 5);
      i += count;
      continue;
    }
    if (ch === "\n") lineRef.line += 1;
    i += 1;
  }
  return i;
}

function skipTomlSingleLine(src, start, quote, allowEscapes) {
  let i = start;
  while (i < src.length && src[i] !== "\n") {
    if (allowEscapes && src[i] === "\\" && i + 1 < src.length && src[i + 1] !== "\n") {
      i += 2;
      continue;
    }
    if (src[i] === quote) return i + 1;
    i += 1;
  }
  return i;
}

function scanToml(src) {
  const lines = [];
  const state = { line: 1 };
  let i = 0;
  while (i < src.length) {
    if (src.startsWith('"""', i)) {
      i = skipTomlMultiline(src, i + 3, '"', true, state);
      continue;
    }
    if (src.startsWith("'''", i)) {
      i = skipTomlMultiline(src, i + 3, "'", false, state);
      continue;
    }
    if (src[i] === '"') {
      i = skipTomlSingleLine(src, i + 1, '"', true);
      continue;
    }
    if (src[i] === "'") {
      i = skipTomlSingleLine(src, i + 1, "'", false);
      continue;
    }
    if (src[i] === "#") {
      lines.push(state.line);
      while (i < src.length && src[i] !== "\n") i += 1;
      continue;
    }
    if (src[i] === "\n") state.line += 1;
    i += 1;
  }
  return lines;
}

function trySkipPsHereString(src, start, quote, state) {
  let cursor = start + 2;
  while (cursor < src.length && (src[cursor] === " " || src[cursor] === "\t")) cursor += 1;
  if (src[cursor] !== "\n") return -1;
  cursor += 1;
  state.line += 1;
  const closing = `${quote}@`;
  while (cursor < src.length) {
    const nl = src.indexOf("\n", cursor);
    const end = nl === -1 ? src.length : nl;
    if (src.slice(cursor, end) === closing) {
      return nl === -1 ? src.length : nl;
    }
    if (nl === -1) return src.length;
    state.line += 1;
    cursor = nl + 1;
  }
  return cursor;
}

function scanPowerShell(src) {
  const lines = [];
  const state = { line: 1 };
  let i = 0;
  if (src.startsWith("#!")) {
    const nl = src.indexOf("\n");
    i = nl === -1 ? src.length : nl;
  }
  while (i < src.length) {
    if (src.startsWith('@"', i) || src.startsWith("@'", i)) {
      const next = trySkipPsHereString(src, i, src[i + 1], state);
      if (next !== -1) {
        i = next;
        continue;
      }
    }
    if (src[i] === '"') {
      let j = i + 1;
      while (j < src.length) {
        if (src[j] === "`" && j + 1 < src.length) {
          if (src[j + 1] === "\n") state.line += 1;
          j += 2;
          continue;
        }
        if (src[j] === '"') {
          j += 1;
          break;
        }
        if (src[j] === "\n") state.line += 1;
        j += 1;
      }
      i = j;
      continue;
    }
    if (src[i] === "'") {
      let j = i + 1;
      while (j < src.length) {
        if (src[j] === "'") {
          if (src[j + 1] === "'") {
            j += 2;
            continue;
          }
          j += 1;
          break;
        }
        if (src[j] === "\n") state.line += 1;
        j += 1;
      }
      i = j;
      continue;
    }
    if (src.startsWith("<#", i)) {
      lines.push(state.line);
      let j = i + 2;
      while (j < src.length && !src.startsWith("#>", j)) {
        if (src[j] === "\n") state.line += 1;
        j += 1;
      }
      i = src.startsWith("#>", j) ? j + 2 : src.length;
      continue;
    }
    if (src[i] === "#") {
      lines.push(state.line);
      while (i < src.length && src[i] !== "\n") i += 1;
      continue;
    }
    if (src[i] === "\n") state.line += 1;
    i += 1;
  }
  return lines;
}

function skipShellBraceExpansion(src, start, state) {
  let i = start;
  let depth = 1;
  while (i < src.length && depth > 0) {
    const ch = src[i];
    if (ch === "\\" && i + 1 < src.length) {
      if (src[i + 1] === "\n") state.line += 1;
      i += 2;
      continue;
    }
    if (ch === "'") {
      i = skipQuoted(src, i + 1, "'", false, state);
      continue;
    }
    if (ch === '"') {
      i = skipQuoted(src, i + 1, '"', true, state);
      continue;
    }
    if (ch === "{") depth += 1;
    else if (ch === "}") depth -= 1;
    else if (ch === "\n") state.line += 1;
    i += 1;
  }
  return i;
}

function consumeHeredocs(src, start, heredocs, state) {
  let cursor = start;
  for (const { delim, stripTabs } of heredocs) {
    while (cursor < src.length) {
      const nl = src.indexOf("\n", cursor);
      const end = nl === -1 ? src.length : nl;
      const rawLine = src.slice(cursor, end);
      const candidate = stripTabs ? rawLine.replace(/^\t+/, "") : rawLine;
      cursor = nl === -1 ? src.length : nl + 1;
      if (nl !== -1) state.line += 1;
      if (candidate === delim) break;
    }
  }
  return cursor;
}

function scanScript(src, allowDockerfileDirective) {
  const lines = [];
  const state = { line: 1 };
  let i = 0;
  const firstNl = src.indexOf("\n");
  const line1 = firstNl === -1 ? src : src.slice(0, firstNl);
  if (line1.startsWith("#!") || (allowDockerfileDirective && DOCKER_DIRECTIVE_RE.test(line1))) {
    i = firstNl === -1 ? src.length : firstNl;
  }
  let pendingHeredocs = [];
  while (i < src.length) {
    const ch = src[i];
    if (ch === "\\" && i + 1 < src.length) {
      if (src[i + 1] === "\n") state.line += 1;
      i += 2;
      continue;
    }
    if (ch === "'" || src.startsWith("$'", i)) {
      const allowEscapes = ch === "$";
      i = skipQuoted(src, i + (allowEscapes ? 2 : 1), "'", allowEscapes, state);
      continue;
    }
    if (ch === '"') {
      i = skipQuoted(src, i + 1, '"', true, state);
      continue;
    }
    if (src.startsWith("${", i)) {
      i = skipShellBraceExpansion(src, i + 2, state);
      continue;
    }
    if (src.startsWith("$#", i)) {
      i += 2;
      continue;
    }
    if (src.startsWith("<<", i) && src[i + 2] !== "<") {
      const match = HEREDOC_RE.exec(src.slice(i + 2));
      if (match) {
        const delim = match[2] ?? match[3] ?? match[4] ?? match[5];
        if (delim) {
          pendingHeredocs.push({ delim, stripTabs: match[1] === "-" });
          i += 2 + match[0].length;
          continue;
        }
      }
    }
    if (ch === "#" && (i === 0 || /[\s;|&(){}<>]/.test(src[i - 1]))) {
      lines.push(state.line);
      while (i < src.length && src[i] !== "\n") i += 1;
      continue;
    }
    if (ch === "\n") {
      state.line += 1;
      i += 1;
      if (pendingHeredocs.length > 0) {
        const queue = pendingHeredocs;
        pendingHeredocs = [];
        i = consumeHeredocs(src, i, queue, state);
      }
      continue;
    }
    i += 1;
  }
  return lines;
}

export function classifyFile(relPath, content) {
  const norm = relPath.replaceAll("\\", "/");
  const name = basename(norm);
  if (norm.endsWith(".toml")) return "toml";
  if (norm.endsWith(".ps1")) return "ps1";
  if (name === "Dockerfile" || name.startsWith("Dockerfile.")) return "dockerfile";
  if (norm.startsWith(".githooks/") && !name.includes(".")) return "shell";
  if (!name.includes(".")) {
    const firstNl = content.indexOf("\n");
    const line1 = (firstNl === -1 ? content : content.slice(0, firstNl)).replace(/\r$/, "");
    if (SHELL_SHEBANG_RE.test(line1)) return "shell";
  }
  return null;
}

export function findStrayComments(relPath, rawContent) {
  const content = rawContent.replaceAll("\r\n", "\n");
  const kind = classifyFile(relPath, content);
  if (!kind) return [];
  if (kind === "toml") return scanToml(content);
  if (kind === "ps1") return scanPowerShell(content);
  return scanScript(content, kind === "dockerfile");
}

function listTrackedFiles(root) {
  const raw = execFileSync("git", ["ls-files", "-z"], { cwd: root, encoding: "utf8" });
  return raw.split("\0").filter((entry) => entry.length > 0);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const hits = [];
  for (const rel of listTrackedFiles(root)) {
    const abs = resolve(root, rel);
    if (!existsSync(abs)) continue;
    const raw = readFileSync(abs, "utf8");
    for (const line of findStrayComments(rel, raw)) {
      hits.push(`${rel}:${line}`);
    }
  }
  if (hits.length > 0) {
    for (const hit of hits) {
      console.error(`check:comments  ${hit} comments are banned (GEN-CS-001)`);
    }
    process.exit(1);
  }
  console.log("check:comments  ok");
}
