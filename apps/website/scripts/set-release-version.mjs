// Updates the pinned release version (and optional YYYY-MM-DD release date) across
// apps/website/{src/index.js,public/index.html,public/llms.txt,public/llms-full.txt}
// and the repository's server.json (the MCP Registry entry). When a page that
// carries the version changes, its <lastmod> in public/sitemap.xml and its own
// "dateModified" (and visible Updated date) become the release date.
//
// Usage:
//   node apps/website/scripts/set-release-version.mjs <x.y.z> [YYYY-MM-DD]
//
// Called by release.yml after a GitHub Release + DMG finishes publishing so
// /download never points at an unpublished DMG, and runnable locally as well.
import { readFileSync, realpathSync, writeFileSync } from "node:fs";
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

// Only the intro, the text before the first "## " heading, carries the release.
// Later text, such as a blog post's title or description, stays as written.
export function updateLlmsTxt(text, version, date) {
  const at = text.search(/^## /m);
  const intro = at < 0 ? text : text.slice(0, at);
  const rest = at < 0 ? "" : text.slice(at);
  const next = intro
    .replace(
      /(Current release:\s*)[^\s(]+(\s*\(\d{4}-\d{2}-\d{2}\))?/g,
      date ? `$1${version} (${date})` : `$1${version}$2`,
    )
    .replace(
      /(This file describes release\s+)[^\s(]+(\s*\(\d{4}-\d{2}-\d{2}\))?/g,
      date ? `$1${version} (${date})` : `$1${version}$2`,
    );
  return next + rest;
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

// Sets a page's "dateModified" and its visible "Updated <time>" (when it has
// one) to `date`, so they stay equal to the page's sitemap <lastmod>.
export function updatePageDate(html, date) {
  const modified = /("dateModified":\s*)"[^"]*"/;
  if (!modified.test(html)) {
    throw new Error('Could not find `"dateModified": "..."` in a page whose <lastmod> changes');
  }
  const [y, m, d] = date.split("-").map(Number);
  const written = `${MONTHS[m - 1]} ${d}, ${y}`;
  return html
    .replace(modified, `$1"${date}"`)
    .replace(
      /(Updated <time datetime=")[^"]*(">)[^<]*(<\/time>)/,
      `$1${date}$2${written}$3`,
    );
}

// Sets <lastmod> to `date` for each sitemap <url> whose <loc> is in `locs`.
export function updateSitemap(xml, locs, date) {
  let next = xml;
  for (const loc of locs) {
    const escaped = loc.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const entry = new RegExp(
      `(<loc>${escaped}</loc>\\s*<lastmod>)[^<]*(</lastmod>)`,
    );
    if (!entry.test(next)) {
      throw new Error(`Could not find <lastmod> for ${loc} in public/sitemap.xml`);
    }
    next = next.replace(entry, `$1${date}$2`);
  }
  return next;
}

// The MCP Registry entry; its version is the app's.
export function updateServerJson(text, version) {
  const server = JSON.parse(text);
  if (typeof server.version !== "string") {
    throw new Error('Could not find "version" in server.json');
  }
  server.version = version;
  return `${JSON.stringify(server, null, 2)}\n`;
}

const SITE = "https://agentscreen.app";

export function applyReleaseVersion(websiteDir, version, date) {
  if (!SEMVER.test(version)) {
    throw new Error(`Invalid version "${version}": expected x.y.z`);
  }
  if (date && !ISO_DATE.test(date)) {
    throw new Error(`Invalid date "${date}": expected YYYY-MM-DD`);
  }

  // Files that carry the release version, relative to apps/website/, with
  // the sitemap URL a page serves.
  const files = [
    ["src/index.js", (s) => updateWorkerSource(s, version)],
    ["public/index.html", (s) => updateIndexHtml(s, version), `${SITE}/`],
    ["public/llms.txt", (s) => updateLlmsTxt(s, version, date)],
    ["public/llms-full.txt", (s) => updateLlmsTxt(s, version, date)],
    ["../../server.json", (s) => updateServerJson(s, version)],
  ];

  // Compute every file first and write only when all succeed, so a file
  // that fails to match leaves the others as they were.
  const writes = new Map();
  const changedLocs = [];
  const pageOf = new Map();
  const compute = (rel, transform) => {
    const abs = new URL(rel, websiteDir);
    const before = writes.get(rel) ?? readFileSync(abs, "utf8");
    const after = transform(before);
    if (after === before) return false;
    writes.set(rel, after);
    return true;
  };
  for (const [rel, transform, loc] of files) {
    if (compute(rel, transform) && loc) {
      changedLocs.push(loc);
      pageOf.set(loc, rel);
    }
  }
  // Only pages that changed get a new date, so rerunning for a version
  // already in place leaves the sitemap alone.
  if (changedLocs.length && date) {
    compute("public/sitemap.xml", (s) => updateSitemap(s, changedLocs, date));
    for (const loc of changedLocs) compute(pageOf.get(loc), (s) => updatePageDate(s, date));
  }
  for (const [rel, text] of writes) writeFileSync(new URL(rel, websiteDir), text);
  const changed = [...writes.keys()];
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

// Through a symlinked path (/tmp is /private/tmp) too: Node loads the module by its real path.
if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) main();
