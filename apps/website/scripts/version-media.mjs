// Writes ?v=<hash of the file> into every reference to a /media/ file, the og.png link card, /styles.css and /analytics.js in every HTML file under public/: attribute values, srcset, CSS url() and JSON-LD URLs, never text.
// The Worker lets browsers keep versioned /media/ files, /styles.css and /analytics.js for a year, so run this after any of them changes.
// `node scripts/version-media.mjs --check` changes nothing and exits 1 if a version is stale.
import { createHash } from "node:crypto";
import { readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

// A whole asset URL: the path, on this site (https: or protocol-relative, any case, optional :443) or with no origin, then an optional query and #fragment.
// /styles.css.map or "Caching /styles.css" never match. The fragment stays as it was.
const ASSET_URL = /^((?:(?:[Hh][Tt][Tt][Pp][Ss]:)?\/\/[Aa][Gg][Ee][Nn][Tt][Ss][Cc][Rr][Ee][Ee][Nn]\.[Aa][Pp][Pp](?::443)?)?)(\/media\/[\w.-]+|\/og\.png|\/styles\.css|\/analytics\.js)(\?[^#\s]*)?(#\S*)?$/;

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

// Versions one URL when the whole of it, past any surrounding whitespace, is an asset URL;
// anything else comes back unchanged.
function versionUrl(value, versionOf) {
  const [, before, url, after] = /^(\s*)([\s\S]*?)(\s*)$/.exec(value);
  const m = ASSET_URL.exec(url);
  if (!m) return value;
  const [, origin, path, query, fragment = ""] = m;
  return `${before}${origin}${path}${withVersion(query, versionOf(path))}${fragment}${after}`;
}

// CSS url(...) references, quoted or bare, in a style attribute or a <style> block. Comments and
// strings are skipped, so content: "url(/media/x.webp)" stays as it was.
function versionCss(css, versionOf) {
  return css.replace(
    /\/\*[\s\S]*?\*\/|(?<![\w-])(url\(\s*)(?:"([^"]*)"|'([^']*)'|([^"'()\s]+))(\s*\))|"(?:[^"\\\n]|\\[\s\S])*"|'(?:[^'\\\n]|\\[\s\S])*'/gi,
    (whole, open, dq, sq, bare, close) => {
      if (!open) return whole;
      const quote = dq !== undefined ? '"' : sq !== undefined ? "'" : "";
      return `${open}${quote}${versionUrl(dq ?? sq ?? bare, versionOf)}${quote}${close}`;
    },
  );
}

// srcset, parsed as the HTML spec does: each candidate is a URL (a run without whitespace,
// whose trailing commas end the candidate) and then descriptors up to the next comma. So a
// comma inside a URL's query, as in ?crop=1,2, stays part of the URL.
function versionSrcset(value, versionOf) {
  let out = "";
  let rest = value;
  while (rest) {
    const [token, lead, raw] = /^([\s,]*)(\S*)/.exec(rest);
    const trail = /,*$/.exec(raw)[0];
    const url = raw.slice(0, raw.length - trail.length);
    rest = rest.slice(token.length);
    let descriptors = "";
    if (!trail) {
      descriptors = /^[^,]*/.exec(rest)[0];
      rest = rest.slice(descriptors.length);
    }
    out += `${lead}${url ? versionUrl(url, versionOf) : ""}${trail}${descriptors}`;
  }
  return out;
}

// Every attribute of one start tag. A value is rewritten only when it is a whole asset URL,
// so content="Caching /styles.css" stays as it was.
function versionTag(tag, versionOf) {
  return tag.replace(/(\s[^\s"'<>\/=]+\s*=\s*)(?:"([^"]*)"|'([^']*)'|([^\s"'<>`]+))/g, (whole, lead, dq, sq, bare) => {
    const value = dq ?? sq ?? bare;
    const quote = dq !== undefined ? '"' : sq !== undefined ? "'" : "";
    const name = lead.trim().slice(0, -1).trim().toLowerCase();
    let next;
    if (name === "srcset" || name === "imagesrcset") next = versionSrcset(value, versionOf);
    else if (name === "style") next = versionCss(value, versionOf);
    else next = versionUrl(value, versionOf);
    return next === value ? whole : `${lead}${quote}${next}${quote}`;
  });
}

// JSON-LD: only string values that are a whole asset URL, such as "image". A "headline" that
// names /styles.css is text and stays as it was.
function versionJsonLd(json, versionOf) {
  return json.replace(/"((?:[^"\\]|\\.)*)"/g, (whole, value) => {
    const next = versionUrl(value, versionOf);
    return next === value ? whole : `"${next}"`;
  });
}

// Rewrites the asset references in one HTML string: attribute values that are a whole asset URL,
// srcset candidates, CSS url() and whole-URL JSON-LD strings. Text, comments and other scripts
// stay as they were. versionOf(path) gives the hash for a path such as /styles.css.
export function versionUrls(html, versionOf) {
  const TOKEN =
    /<!--[\s\S]*?-->|<(script|style)\b((?:[^>"']|"[^"]*"|'[^']*')*)>([\s\S]*?)<\/\1\s*>|<[a-zA-Z](?:[^>"']|"[^"]*"|'[^']*')*>/gi;
  return html.replace(TOKEN, (whole, raw, attrs, body) => {
    if (whole.startsWith("<!--")) return whole;
    if (!raw) return versionTag(whole, versionOf);
    const open = versionTag(`<${raw}${attrs}>`, versionOf);
    const close = whole.slice(`<${raw}${attrs}>`.length + body.length);
    let inner = body;
    if (raw.toLowerCase() === "style") inner = versionCss(body, versionOf);
    else if (/\btype\s*=\s*["']?application\/ld\+json/i.test(attrs)) inner = versionJsonLd(body, versionOf);
    return `${open}${inner}${close}`;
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
