// Updates the pinned release version (and optional YYYY-MM-DD release date) across
// apps/website/{src/index.js,public/index.html,public/llms.txt,public/llms-full.txt}.
//
// Usage:
//   node apps/website/scripts/set-release-version.mjs <x.y.z> [YYYY-MM-DD]
//
// Called by release.yml after a GitHub Release + DMG finishes publishing so
// /download never points at an unpublished DMG, and runnable locally as well.
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath, pathToFileURL } from "node:url";

const SEMVER = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const ISO_DATE = /^\d{4}-\d{2}-\d{2}$/;

export function updateWorkerSource(src, version) {
  const next = src.replace(
    /^(const LATEST = )"[^"]+";/m,
    `$1"${version}";`,
  );
  if (next === src && !src.includes(`const LATEST = "${version}";`)) {
    throw new Error("Could not find `const LATEST = \"...\";` in src/index.js");
  }
  return next;
}

export function updateIndexHtml(html, version) {
  let next = html.replace(
    /("softwareVersion":\s*)"[^"]+"/,
    `$1"${version}"`,
  );
  if (next === html && !html.includes(`"softwareVersion": "${version}"`)) {
    throw new Error('Could not find `"softwareVersion": "..."` in public/index.html');
  }
  next = next.replace(
    /Downloading AgentScreen-[^<"]+\.dmg\./g,
    `Downloading AgentScreen-${version}.dmg.`,
  );
  return next;
}

export function updateLlmsTxt(text, version, date) {
  return text
    .replace(
      /(Current release:\s*)[^\s(]+(\s*\(\d{4}-\d{2}-\d{2}\))?/g,
      date ? `$1${version} (${date})` : `$1${version}$2`,
    )
    .replace(
      /(This file describes release\s+)[^\s(]+(\s*\(\d{4}-\d{2}-\d{2}\))?/g,
      date ? `$1${version} (${date})` : `$1${version}$2`,
    );
}

export function applyReleaseVersion(websiteDir, version, date) {
  if (!SEMVER.test(version)) {
    throw new Error(`Invalid version "${version}": expected x.y.z`);
  }
  if (date && !ISO_DATE.test(date)) {
    throw new Error(`Invalid date "${date}": expected YYYY-MM-DD`);
  }

  const files = [
    ["src/index.js", (s) => updateWorkerSource(s, version)],
    ["public/index.html", (s) => updateIndexHtml(s, version)],
    ["public/llms.txt", (s) => updateLlmsTxt(s, version, date)],
    ["public/llms-full.txt", (s) => updateLlmsTxt(s, version, date)],
  ];

  const changed = [];
  for (const [rel, transform] of files) {
    const abs = new URL(rel, websiteDir);
    const before = readFileSync(abs, "utf8");
    const after = transform(before);
    if (after !== before) {
      writeFileSync(abs, after);
      changed.push(rel);
    }
  }
  return changed;
}

function main() {
  const [, , rawVersion, rawDate] = process.argv;
  if (!rawVersion) {
    console.error("Usage: node apps/website/scripts/set-release-version.mjs <x.y.z> [YYYY-MM-DD]");
    process.exit(1);
  }
  const version = rawVersion.replace(/^v/, "");
  const date = rawDate || new Date().toISOString().slice(0, 10);
  const websiteDir = new URL("../", import.meta.url);
  const changed = applyReleaseVersion(websiteDir, version, date);
  if (changed.length) {
    console.log(`Updated website release version to ${version} (${date}): ${changed.join(", ")}`);
  } else {
    console.log(`Website release version is already ${version} (${date}).`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
