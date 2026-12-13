// Writes ?v=<hash of the file> after every /media/ URL, the og.png link card, /styles.css and /analytics.js in every HTML file under public/.
// The Worker lets browsers keep versioned /media/ files, /styles.css and /analytics.js for a year, so run this after any of them changes.
// `node scripts/version-media.mjs --check` changes nothing and exits 1 if a version is stale.
import { createHash } from "node:crypto";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

// A tag with its quoted attributes, and one attribute in it: name, then an optional quoted or bare value.
const TAG = /<[A-Za-z][^\s/>]*(?:[^>"']|"[^"]*"|'[^']*')*>/g;
const ATTRIBUTE = /(\s+)([^\s"'>/=]+)(?:(\s*=\s*)(?:"([^"]*)"|'([^']*)'|([^\s"'<>`]+)))?/g;
// Attributes that hold one URL, and the srcset family that holds a list of them.
const URL_ATTRIBUTES = /^(src|href|poster|content|data-[\w-]+)$/i;
const SRCSET_ATTRIBUTES = /^(srcset|imagesrcset)$/i;
// A versioned asset: the whole path, so /styles.css never matches /styles.css.map.
const ASSET_PATH = /^(\/media\/[\w.-]+|\/og\.png|\/styles\.css|\/analytics\.js)$/;

// Calls rewrite(name, value) for each attribute of each tag, with the value as written (entities kept).
// A string it returns replaces the value, written in double quotes; null keeps the attribute as it was.
// Text between tags, a blog post's escaped code included, is never touched.
export function rewriteAttributes(html, rewrite) {
  return html.replace(TAG, (tag) => {
    const name = /^<[^\s/>]*/.exec(tag)[0];
    const rest = tag.slice(name.length).replace(ATTRIBUTE, (all, space, attr, eq, double, single, bare) => {
      if (eq === undefined) return all;
      const next = rewrite(attr, double ?? single ?? bare);
      return next == null ? all : `${space}${attr}${eq}"${next.replace(/"/g, "&quot;")}"`;
    });
    return name + rest;
  });
}

// Maps each URL of a srcset value through fn and keeps the descriptors (1x, 640w), commas and spacing.
// As the HTML standard reads it: a URL runs to the next whitespace, a comma at its end ends the
// candidate, and otherwise its descriptors run to the next comma. Commas inside a URL stay in it.
export function mapSrcset(value, fn) {
  let out = "";
  let i = 0;
  while (i < value.length) {
    const gap = /^[\s,]*/.exec(value.slice(i))[0];
    out += gap;
    i += gap.length;
    if (i >= value.length) break;
    const run = /^\S+/.exec(value.slice(i))[0];
    i += run.length;
    const commas = /,*$/.exec(run)[0];
    out += fn(run.slice(0, run.length - commas.length)) + commas;
    if (commas) continue;
    const descriptors = /^[^,]*/.exec(value.slice(i))[0];
    out += descriptors;
    i += descriptors.length;
  }
  return out;
}

// The URL with ?v= set when it names a versioned asset on this site, as a path or as https://agentscreen.app/...
function versionUrl(url, versionOf) {
  const m = /^(\s*)(https:\/\/agentscreen\.app)?(\/[^?#\s]*)(\?[^#]*)?(#.*)?$/s.exec(url);
  if (!m || !ASSET_PATH.test(m[3])) return url;
  return `${m[1]}${m[2] ?? ""}${m[3]}${withVersion(m[4], versionOf(m[3]))}${m[5] ?? ""}`;
}

// Sets v= in the query, in place when it is there, appended otherwise, and keeps every other parameter.
export function withVersion(query, version) {
  const sep = query && query.includes("&amp;") ? "&amp;" : "&";
  const parts = query ? query.slice(1).split(/&amp;|&/).filter(Boolean) : [];
  let found = false;
  const out = [];
  for (const part of parts) {
    if (/^v(=|$)/.test(part)) {
      if (!found) out.push(`v=${version}`);
      found = true;
    } else out.push(part);
  }
  if (!found) out.push(`v=${version}`);
  return `?${out.join(sep)}`;
}

// Rewrites every asset URL in one HTML string; versionOf(path) gives the hash for a path such as /styles.css.
// URLs count in URL attributes, in each srcset candidate, and as https://agentscreen.app strings in JSON-LD.
export function versionUrls(html, versionOf) {
  const attributes = rewriteAttributes(html, (name, value) => {
    if (SRCSET_ATTRIBUTES.test(name)) {
      const next = mapSrcset(value, (url) => versionUrl(url, versionOf));
      return next === value ? null : next;
    }
    if (!URL_ATTRIBUTES.test(name)) return null;
    const next = versionUrl(value, versionOf);
    return next === value ? null : next;
  });
  return attributes.replace(/(<script type="application\/ld\+json">)([\s\S]*?)(<\/script>)/g, (all, open, json, close) =>
    open + json.replace(/"(https:\/\/agentscreen\.app\/[^"\s]*)"/g, (_, url) => `"${versionUrl(url, versionOf)}"`) + close,
  );
}

function collectHtml(dir, out = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) collectHtml(full, out);
    else if (entry.isFile() && entry.name.endsWith(".html")) out.push(full);
  }
  return out;
}

function main() {
  const pub = new URL("../public/", import.meta.url);
  const pubDir = fileURLToPath(pub);
  const pages = collectHtml(pubDir).sort();
  const check = process.argv.includes("--check");
  const stale = [];
  const hashes = new Map();
  let updated = 0;

  for (const page of pages) {
    const rel = page.slice(pubDir.length);
    const before = readFileSync(page, "utf8");
    const after = versionUrls(before, (path) => {
      if (!hashes.has(path)) {
        let bytes;
        try {
          bytes = readFileSync(new URL(path.slice(1), pub));
        } catch {
          console.error(`${rel} names ${path}, which is not in public/.`);
          process.exit(1);
        }
        hashes.set(path, createHash("sha256").update(bytes).digest("hex").slice(0, 10));
      }
      return hashes.get(path);
    });
    if (after !== before) {
      if (check) stale.push(rel);
      else {
        writeFileSync(page, after);
        updated += 1;
      }
    }
  }

  const names = "/media/, /og.png, /styles.css and /analytics.js";
  const workerSrc = readFileSync(new URL("../src/index.js", import.meta.url), "utf8");
  const indexHtml = readFileSync(new URL("../public/index.html", import.meta.url), "utf8");
  const latestMatch = /const LATEST = "([^"]+)";/.exec(workerSrc);
  const schemaMatch = /"softwareVersion":\s*"([^"]+)"/.exec(indexHtml);
  if (!latestMatch || !schemaMatch || latestMatch[1] !== schemaMatch[1]) {
    console.error(
      `Download version mismatch: src/index.js LATEST (${latestMatch?.[1] ?? "missing"}) != public/index.html softwareVersion (${schemaMatch?.[1] ?? "missing"}).`,
    );
    process.exit(1);
  }
  const repoSkill = readFileSync(new URL("../../../skills/agent-screen/SKILL.md", import.meta.url), "utf8");
  const webSkillPath = new URL("../public/SKILL.md", import.meta.url);
  let webSkill = null;
  try {
    webSkill = readFileSync(webSkillPath, "utf8");
  } catch {
    webSkill = null;
  }
  if (webSkill !== repoSkill) {
    if (check) {
      console.error("public/SKILL.md does not match skills/agent-screen/SKILL.md. Run: node scripts/version-media.mjs");
      process.exit(1);
    } else {
      writeFileSync(webSkillPath, repoSkill);
      updated += 1;
    }
  }
  if (check) {
    if (stale.length) {
      console.error(`Stale ${names} versions in: ${stale.join(", ")}. Run: node scripts/version-media.mjs`);
      process.exit(1);
    }
  } else if (updated > 0) {
    console.log(`Updated ${names} versions in ${updated} HTML file(s).`);
  } else {
    console.log(`The ${names} versions in all HTML files are current.`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
