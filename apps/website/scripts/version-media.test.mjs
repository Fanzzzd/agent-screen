import test from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { versionUrls, withVersion } from "./version-media.mjs";

const PUBLIC = join(dirname(fileURLToPath(import.meta.url)), "../public");
const v = () => "abc";

test("asset references in attributes, srcset, CSS url() and JSON-LD URLs get a version", () => {
  const cases = [
    ['<link rel="stylesheet" href="/styles.css">', '<link rel="stylesheet" href="/styles.css?v=abc">'],
    ["<script defer src='/analytics.js'></script>", "<script defer src='/analytics.js?v=abc'></script>"],
    ["<img src=/media/a.webp alt=x>", "<img src=/media/a.webp?v=abc alt=x>"],
    ['<video data-src-m="/media/a-m.mp4" poster="/media/a.webp">', '<video data-src-m="/media/a-m.mp4?v=abc" poster="/media/a.webp?v=abc">'],
    ['<meta property="og:image" content="https://agentscreen.app/og.png">', '<meta property="og:image" content="https://agentscreen.app/og.png?v=abc">'],
    ['<img srcset="/media/a.webp 1x, /media/b.webp 2x">', '<img srcset="/media/a.webp?v=abc 1x, /media/b.webp?v=abc 2x">'],
    ['<div style="background: url(\'/media/a.webp\')">', '<div style="background: url(\'/media/a.webp?v=abc\')">'],
    ["<style>.a { background: url(/media/a.webp) }</style>", "<style>.a { background: url(/media/a.webp?v=abc) }</style>"],
    ['<script type="application/ld+json">{"image": "https://agentscreen.app/og.png?v=old"}</script>', '<script type="application/ld+json">{"image": "https://agentscreen.app/og.png?v=abc"}</script>'],
    ['<a href="/media/a.mp4?t=1&amp;v=old#x">', '<a href="/media/a.mp4?t=1&amp;v=abc#x">'],
    ['<link href="//agentscreen.app/styles.css?v=old&amp;theme=light">', '<link href="//agentscreen.app/styles.css?v=abc&amp;theme=light">'],
    ['<link href=" /styles.css?v=old ">', '<link href=" /styles.css?v=abc ">'],
    ['<img srcset="/media/a.webp?crop=1,2 1x,/media/b.webp, /media/c.webp 2x">', '<img srcset="/media/a.webp?crop=1,2&v=abc 1x,/media/b.webp?v=abc, /media/c.webp?v=abc 2x">'],
    ['<style>.b { background: url( "/media/a.webp" ) }</style>', '<style>.b { background: url( "/media/a.webp?v=abc" ) }</style>'],
  ];
  for (const [input, want] of cases) {
    assert.equal(versionUrls(input, v), want, input);
    assert.equal(versionUrls(want, v), want, `second run of ${input}`);
  }
});

test("CSS strings and comments that look like url() stay as they were", () => {
  const html = [
    '<style>.a { content: "url(/media/none.webp)" } /* url(/media/none.webp) */</style>',
    `<p style="content: 'url(/media/none.webp)'">x</p>`,
  ].join("\n");
  assert.equal(versionUrls(html, (path) => assert.fail(`read ${path}`)), html);
});

test("text, headings, metadata text and JSON-LD text that name an asset stay as they were", () => {
  const html = [
    "<title>Caching /styles.css</title>",
    '<meta name="description" content="Why /styles.css and /media/hero.mp4 change">',
    '<meta property="og:title" content="Caching /styles.css">',
    '<script type="application/ld+json">{"headline": "Caching /styles.css", "description": "See /og.png"}</script>',
    "<h2>Caching /styles.css</h2><p>Open <code>/analytics.js</code> or /media/a.webp.</p>",
    "<!-- <link href=\"/styles.css\"> -->",
    '<script>const u = "/styles.css";</script>',
    '<a href="/styles.css.map">map</a><a href="https://example.com/styles.css">x</a>',
  ].join("\n");
  assert.equal(versionUrls(html, v), html);
});

test("withVersion replaces v= and keeps other parameters", () => {
  assert.equal(withVersion(undefined, "1"), "?v=1");
  assert.equal(withVersion("?a=1&v=0&v=2", "1"), "?a=1&v=1");
  assert.equal(withVersion("?a=1&amp;b=2", "1"), "?a=1&amp;b=2&amp;v=1");
});

// The v= hash of an asset reference that starts an attribute value, a JSON string, a srcset
// candidate after a comma, or a CSS url().
const STALE =
  /((?<=["'=(,])\s*(?:(?:https:)?\/\/agentscreen\.app)?(?:\/media\/[\w.-]+|\/og\.png|\/styles\.css|\/analytics\.js)\?(?:[^"'\s#<>]*?(?:&amp;|&))?v=)[0-9a-f]{10}/g;

// Every ?v= on the live pages comes back when the versions are stripped and rewritten,
// so narrowing the rewrite lost no real reference.
test("every versioned reference in public/ is still versioned", () => {
  const hash = (path) => createHash("sha256").update(readFileSync(join(PUBLIC, path.slice(1)))).digest("hex").slice(0, 10);
  const pages = readdirSync(PUBLIC, { recursive: true }).filter((p) => p.endsWith(".html"));
  assert.ok(pages.length > 3);
  let refs = 0;
  for (const rel of pages) {
    const html = readFileSync(join(PUBLIC, rel), "utf8");
    // Only the hash of an asset reference goes stale; the separators and other parameters stay.
    const stale = html.replace(STALE, (_, url) => {
      refs += 1;
      return `${url}stale`;
    });
    assert.equal(versionUrls(stale, hash), html, rel);
  }
  assert.ok(refs > 50, `only ${refs} versioned references`);
});
