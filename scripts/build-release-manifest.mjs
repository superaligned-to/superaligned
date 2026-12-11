import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export const RELEASE_TARGETS = Object.freeze([
  "darwin-arm64",
  "darwin-x86_64",
  "linux-x86_64",
  "linux-aarch64",
  "windows-x86_64",
  "windows-aarch64",
]);

export const EXPECTED_INSTALLERS = Object.freeze({
  "darwin-arm64": ["pkg"],
  "darwin-x86_64": ["pkg"],
  "linux-x86_64": ["deb", "rpm"],
  "linux-aarch64": ["deb", "rpm"],
  "windows-x86_64": ["exe", "msi", "zip"],
  "windows-aarch64": ["exe", "msi", "zip"],
});

const SHA256_RE = /^[0-9a-fA-F]{64}$/;

export function formatForFilename(file) {
  if (file.endsWith(".tar.gz")) return "tar.gz";
  if (file.endsWith("-setup.exe") || file.endsWith(".exe")) return "exe";
  if (file.endsWith(".msi")) return "msi";
  if (file.endsWith(".zip")) return "zip";
  if (file.endsWith(".pkg")) return "pkg";
  if (file.endsWith(".deb")) return "deb";
  if (file.endsWith(".rpm")) return "rpm";
  throw new Error(`unrecognized release artifact format: ${file}`);
}

export function parseSha256Lines(raw, sourceLabel) {
  const entries = [];
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const match = trimmed.match(/^([0-9a-fA-F]{64})\s+\*?(.+)$/);
    if (!match?.[1] || !match[2] || !SHA256_RE.test(match[1])) {
      throw new Error(`invalid sha256 line in ${sourceLabel}: ${trimmed}`);
    }
    entries.push({
      file: match[2].trim(),
      sha256: match[1].toLowerCase(),
    });
  }
  if (entries.length === 0) {
    throw new Error(`no sha256 entries found in ${sourceLabel}`);
  }
  return entries;
}

export function buildReleaseManifest({ dir, tag, now = new Date() }) {
  if (!tag?.startsWith("v")) {
    throw new Error(`tag must start with v, got: ${tag}`);
  }
  const version = tag.replace(/^v/, "");
  const assets = {};
  const installers = {};
  const allChecksums = new Map();

  for (const target of RELEASE_TARGETS) {
    const sumFile = join(dir, `${target}.sha256`);
    if (!existsSync(sumFile)) {
      throw new Error(`missing checksum file: ${target}.sha256`);
    }
    const entries = parseSha256Lines(readFileSync(sumFile, "utf8"), `${target}.sha256`);
    const targetInstallers = [];
    const expectedArchive = `superaligned-${target}.tar.gz`;

    for (const entry of entries) {
      if (!existsSync(join(dir, entry.file))) {
        throw new Error(`artifact listed in ${target}.sha256 does not exist: ${entry.file}`);
      }
      if (allChecksums.has(entry.file)) {
        throw new Error(`duplicate artifact across targets: ${entry.file}`);
      }
      allChecksums.set(entry.file, entry.sha256);

      if (entry.file === expectedArchive) {
        assets[target] = { file: entry.file, sha256: entry.sha256 };
      } else {
        targetInstallers.push({
          format: formatForFilename(entry.file),
          file: entry.file,
          sha256: entry.sha256,
        });
      }
    }

    if (!assets[target]) {
      throw new Error(`missing required archive ${expectedArchive} in ${target}.sha256`);
    }

    const gotFormats = new Set(targetInstallers.map((item) => item.format));
    for (const wantFormat of EXPECTED_INSTALLERS[target]) {
      if (!gotFormats.has(wantFormat)) {
        throw new Error(`missing required ${wantFormat} installer for ${target}`);
      }
    }

    targetInstallers.sort((a, b) => a.format.localeCompare(b.format));
    installers[target] = targetInstallers;
  }

  const checksumsText = `${[...allChecksums.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([file, sha256]) => `${sha256}  ${file}`)
    .join("\n")}\n`;

  const manifest = {
    version,
    tag,
    pub_date: now.toISOString().replace(/\.\d{3}Z$/, "Z"),
    assets,
    installers,
  };

  return { checksumsText, manifest };
}

function parseCliArgs(argv) {
  let dir = "";
  let tag = "";
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--dir") {
      dir = argv[i + 1] ?? "";
      i += 1;
    } else if (argv[i] === "--tag") {
      tag = argv[i + 1] ?? "";
      i += 1;
    } else {
      throw new Error(`unknown argument: ${argv[i]}`);
    }
  }
  if (!dir || !tag) {
    throw new Error("usage: build-release-manifest.mjs --dir <out_dir> --tag <vX.Y.Z>");
  }
  return { dir, tag };
}

function main(argv) {
  const { dir, tag } = parseCliArgs(argv);
  const { checksumsText, manifest } = buildReleaseManifest({ dir, tag });
  writeFileSync(join(dir, "checksums.txt"), checksumsText);
  writeFileSync(join(dir, "latest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  return 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    process.exit(main(process.argv.slice(2)));
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  }
}
