import test from "node:test";
import assert from "node:assert/strict";
import { versionUrls, withVersion } from "./version-media.mjs";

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
    ['<meta content="https://AgentScreen.app:443/og.png?v=old">', '<meta content="https://AgentScreen.app:443/og.png?v=abc">'],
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
    '<pre><code>&lt;link href="/styles.css?v=5527177b16"&gt;</code></pre>',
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
