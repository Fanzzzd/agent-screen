import test from "node:test";
import assert from "node:assert/strict";
import { versionUrls } from "./version-media.mjs";

test("meta text exclusions do not apply to custom elements", () => {
  const html = '<meta-card name="description" content="/og.png"></meta-card><meta name="description" content="/og.png">';
  assert.equal(versionUrls(html, () => "new"), html.replace("/og.png", "/og.png?v=new"));
});

test("JSON-LD lists and sets inherit text and URL properties", () => {
  const html = `<script type="application/ld+json">
{"headline":{"@list":["/styles.css"]},"description":{"@set":["/styles.css"]},
 "image":{"@list":["/og.png?v=old"]},"logo":{"@set":["/og.png?v=old"]}}
</script>`;
  assert.equal(versionUrls(html, () => "new"), html.replaceAll("v=old", "v=new"));
});

test("custom elements and self-closing SVG titles do not swallow later assets", () => {
  for (const html of [
    '<title-card><img src="/og.png"></title-card><svg><title>Logo</title></svg>',
    '<svg><title /><image href="/og.png"/><title>Logo</title></svg>',
  ]) {
    assert.equal(versionUrls(html, () => "new"), html.replace("/og.png", "/og.png?v=new"));
  }
});

test("title attributes receive versions while title text stays literal", () => {
  const html = '<title data-preview="/og.png">/og.png</title>';
  assert.equal(versionUrls(html, () => "new"), html.replace("/og.png", "/og.png?v=new"));
});

test("JSON-LD text arrays and value objects preserve text without hiding URL fields", () => {
  const html = `<script type="application/ld+json">
{"headline":["/styles.css",{"@value":"/styles.css"},"/styles.css"],
 "description":{"@value":"/styles.css","@language":"en"},
 "image":[{"@value":"/og.png?v=old","caption":"/styles.css"},"/og.png?v=old"]}
</script>`;
  assert.equal(versionUrls(html, () => "new"), html.replaceAll("v=old", "v=new"));
});

test("an asset path used as a title, description or body text stays literal", () => {
  const html = `<title>/styles.css | Blog</title>
<h1>/styles.css</h1><p>Read /styles.css here.</p>
<meta property="og:title" content="/styles.css">
<meta content='/styles.css' property='og:description'>
<meta property="og:site_name" content="/styles.css">
<meta name="twitter:title" content="/styles.css">
<meta name="twitter:description" content="/styles.css">
<meta name="description" content="/styles.css">
<meta itemprop="headline" content="/styles.css">
<meta itemprop="name description" content="/styles.css">
<script type=" application/ld+json ">
{"headline":"/styles.css","alternativeHeadline":"/styles.css","description":"/styles.css",
 "author":{"name":"/styles.css"},"caption":"/styles.css","text":"Read /styles.css here."}
</script>`;
  assert.equal(versionUrls(html, () => assert.fail("unexpected asset lookup")), html);
});

test("unknown URL fields and existing asset references keep receiving versions", () => {
  const html = `<base href="/">
<link href="../styles.css?a=1&amp;v=old#main" imagesrcset="/media/fleet-m.webp?v=old 1x, /media/fleet.webp?v=old 2x">
<script defer src='/analytics.js?v=old'></script>
<img src=" ./media/fleet.webp?v=old " srcset="/media/fleet-m.webp?v=old 1x, /media/fleet.webp?v=old 2x">
<video data-av1-m="/media/mobile.mp4?v=old" poster="/media/poster.webp?v=old"></video>
<object data="/og.png?v=old"></object><svg><image xlink:href="/og.png?v=old"/></svg>
<style>@import "/styles.css?v=old"; .hero { background: image-set("/media/fleet.webp?v=old" 1x, url('/og.png?v=old') 2x) }</style>
<div style='background: url("/media/fleet.webp?v=old")'></div>
<meta content="https://AGENTSCREEN.APP:443/og.png?v=old" property="og:image">
<meta name="twitter:image" content="https://www.agentscreen.app/og.png?v=old">
<meta property="og:video" content="/media/autonomy.mp4?v=old">
<meta property="og:audio" content="/media/audio.mp3?v=old">
<meta name="twitter:player:stream" content="/media/autonomy.mp4?v=old">
<meta itemprop="image thumbnailUrl" content="/og.png?v=old">
<meta property="custom:preview" content="/og.png?v=old">
<a href="/styles.css.map">map</a>
<script type="application/ld+json">
{"headline":"/styles.css","image":[{"@id":"/og.png?v=old"}],"screenshot":"/media/app.webp?v=old",
 "publisher":{"logo":"/og.png?v=old","url":"/styles.css?v=old","name":"/styles.css"},
 "contentUrl":"/media/autonomy.mp4?v=old","thumbnailUrl":"/og.png?v=old","embedUrl":"/media/autonomy.mp4?v=old",
 "primaryImageOfPage":"/og.png?v=old","customPreview":"/og.png?v=old"}
</script>`;
  const expected = html.replaceAll("v=old", "v=new");
  assert.equal(versionUrls(html, () => "new"), expected);
  assert.equal(versionUrls(expected, () => "new"), expected);
});
