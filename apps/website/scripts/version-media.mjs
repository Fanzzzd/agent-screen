// Writes ?v=<hash of the file> after every /media/ URL, the og.png link card, /styles.css and /analytics.js in every HTML file under public/.
// The Worker lets browsers keep versioned /media/ files, /styles.css and /analytics.js for a year, so run this after any of them changes.
// `node scripts/version-media.mjs --check` changes nothing and exits 1 if a version is stale.
import { createHash } from "node:crypto";
import { readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

// An asset path counts only when the URL ends right after it or goes on with a query or fragment,
// so /styles.css never matches /styles.css.map. The query stops before any #fragment, which stays as it was.
const ASSET_URL = /(\/media\/[\w.-]+|\/og\.png|\/styles\.css|\/analytics\.js)(?=$|["'?#\s>])(\?[^"'\s>#]*)?/g;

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

const TEXT_META = /^(?:og:(?:title|description|site_name)|twitter:(?:title|description)|description)$/i;
const TEXT_ITEM = /^(?:headline|name|description)$/;
const TEXT_JSON = new Set(["headline", "name", "description", "alternativeHeadline", "caption", "text"]);
const ATTRIBUTE = /(\s+([^\s=/>]+)\s*=\s*)("[^"]*"|'[^']*'|[^\s>]+)/g;

// Match markup and raw text elements, leaving ordinary text nodes alone.
const TAG_END = /(?:[^>"']|"[^"]*"|'[^']*')*>/.source;
const MARKUP = new RegExp(
  String.raw`<!--[\s\S]*?-->|(<(script|style|title)(?=[\s/>])${TAG_END})(?<!\/>)([\s\S]*?)<\/\2\s*>|<[a-z]${TAG_END}`,
  "gi",
);

function textMeta(tag) {
  for (const [, , key, raw] of tag.matchAll(ATTRIBUTE)) {
    const value = raw.replace(/^["']|["']$/g, "");
    if (/^(name|property)$/i.test(key) && TEXT_META.test(value)) return true;
    if (/^itemprop$/i.test(key) && value.split(/\s+/).some((item) => TEXT_ITEM.test(item))) return true;
  }
  return false;
}

// Array entries and JSON-LD values, lists and sets inherit their enclosing property.
// Edit string tokens in place to preserve JSON whitespace and escapes.
function versionJson(json, version) {
  const parents = [];
  let field;
  return json.replace(/"((?:\\.|[^"\\])*)"(\s*:)?|[{}[\]]/g, (token, text, colon) => {
    if (colon) field = ["@value", "@list", "@set"].includes(text) ? parents.at(-1) : text;
    else if (token === "{" || token === "[") parents.push(field);
    else if (token === "}" || token === "]") field = parents.pop();
    else if (!TEXT_JSON.has(field)) return version(token);
    return token;
  });
}

export function versionUrls(html, versionOf) {
  const version = (text) => text.replace(ASSET_URL, (_, path, query) => path + withVersion(query, versionOf(path)));
  return html.replace(MARKUP, (block, tag, kind, body) => {
    if (block.startsWith("<!--")) return block;
    if (/^title$/i.test(kind)) return version(tag) + block.slice(tag.length);
    if (/^<meta(?=[\s/>])/i.test(block) && textMeta(block)) {
      return block.replace(ATTRIBUTE, (attr, prefix, key) => /^content$/i.test(key) ? attr : version(attr));
    }
    if (/^script$/i.test(kind) && /\stype\s*=\s*["']?\s*application\/ld\+json\s*["'>]/i.test(tag)) {
      return version(tag) + versionJson(body, version) + block.slice(tag.length + body.length);
    }
    return version(block);
  });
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

// Through a symlinked path (/tmp is /private/tmp) too: Node loads the module by its real path.
if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) main();
