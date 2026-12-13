import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  build,
  inline,
  loadPosts,
  markdownToHtml,
  parseFrontMatter,
  rssDate,
  updateLlms,
  updateSitemap,
  writtenDate,
} from "./blog.mjs";
import worker from "../src/index.js";

const here = dirname(fileURLToPath(import.meta.url));
const FIXTURES = join(here, "fixtures/blog");
const PUBLIC = join(here, "../public");
const SCRIPT = join(here, "blog.mjs");

// A throwaway public/ with the files the generator reads.
function tempPublic() {
  const dir = mkdtempSync(join(tmpdir(), "blog-test-"));
  for (const name of ["sitemap.xml", "llms.txt", "styles.css", "analytics.js", "og.png"]) {
    copyFileSync(join(PUBLIC, name), join(dir, name));
  }
  return dir;
}

function between(text, start, end) {
  const from = text.indexOf(start);
  assert.ok(from >= 0, `no ${start}`);
  const rest = text.slice(from + start.length);
  return rest.slice(0, rest.indexOf(end));
}

test("parseFrontMatter reads quoted, plain and boolean values and skips comments", () => {
  const { data, body } = parseFrontMatter('---\n# note\ntitle: "A: b"\ndraft: true\npublished: 2026-12-14\n---\nBody\n');
  assert.deepEqual(data, { title: "A: b", draft: true, published: "2026-12-14" });
  assert.equal(body, "Body\n");
  assert.throws(() => parseFrontMatter("no front matter"), /no front matter/);
  assert.throws(() => parseFrontMatter("---\nnot a pair\n---\n"), /not "key: value"/);
});

test("inline escapes text and keeps code spans literal", () => {
  assert.equal(inline("a <b> & `<c>` **d** *e*"), "a &lt;b&gt; &amp; <code>&lt;c&gt;</code> <strong>d</strong> <em>e</em>");
  assert.equal(inline("[x](https://e.com/?a=1&b=2)"), '<a href="https://e.com/?a=1&amp;b=2">x</a>');
  assert.equal(inline("2 * 3 * 4"), "2 * 3 * 4");
});

test("markdownToHtml builds headings with unique ids, lists, quotes, fences and raw HTML", () => {
  const html = markdownToHtml("## A b\n\npara\nline two\n\n- x\n- y\n\n> q\n\n```js\n<x>\n```\n\n<div>raw</div>\n\n## A b");
  assert.equal(
    html,
    [
      '<h2 id="a-b">A b</h2>',
      "<p>para line two</p>",
      "<ul>\n<li>x</li>\n<li>y</li>\n</ul>",
      "<blockquote>\n<p>q</p>\n</blockquote>",
      '<div class="code"><pre><code class="language-js">&lt;x&gt;</code></pre></div>',
      "<div>raw</div>",
      '<h2 id="a-b-2">A b</h2>',
    ].join("\n"),
  );
  assert.throws(() => markdownToHtml("# Title"), /start at ##/);
  assert.throws(() => markdownToHtml("```\nopen"), /never closes/);
});

test("dates are written the way the pages and RSS write them", () => {
  assert.equal(writtenDate("2026-12-03"), "Dec 3, 2026");
  assert.equal(rssDate("2026-12-14"), "Mon, 14 Dec 2026 00:00:00 GMT");
});

test("loadPosts sorts newest first, skips drafts and rejects bad front matter", () => {
  const posts = loadPosts(FIXTURES);
  assert.deepEqual(
    posts.map((p) => [p.slug, p.published, p.updated]),
    [
      ["placeholder-newer", "2026-02-01", "2026-02-01"],
      ["placeholder-older", "2026-01-02", "2026-01-05"],
    ],
  );
  const dir = mkdtempSync(join(tmpdir(), "blog-bad-"));
  writeFileSync(join(dir, "bad.md"), "---\ntitle: T\ndescription: D\npublished: 2026-02-30\n---\n");
  assert.throws(() => loadPosts(dir), /published must be a date/);
  writeFileSync(join(dir, "bad.md"), "---\ntitle: T\ndescription: D\npublished: 2026-02-03\nupdated: 2026-02-01\n---\n");
  assert.throws(() => loadPosts(dir), /before published/);
  writeFileSync(join(dir, "bad.md"), "---\ntitle: T\npublished: 2026-02-03\n---\n");
  assert.throws(() => loadPosts(dir), /needs description/);
  assert.deepEqual(loadPosts(join(dir, "missing")), []);
});

test("a post page carries canonical, OG, JSON-LD and visible dates that agree", () => {
  const pub = tempPublic();
  const { files } = build(FIXTURES, pub);
  const page = files.get("blog/placeholder-older/index.html");
  const url = "https://agentscreen.app/blog/placeholder-older/";
  assert.ok(page.includes(`<link rel="canonical" href="${url}">`));
  assert.ok(page.includes(`<meta property="og:url" content="${url}">`));
  assert.ok(page.includes('<meta property="og:type" content="article">'));
  assert.ok(page.includes('<meta property="og:title" content="Placeholder: older post">'));
  assert.match(page, /<link rel="stylesheet" href="\/styles\.css\?v=[0-9a-f]{10}">/);
  assert.match(page, /<img src="\/og\.png\?v=[0-9a-f]{10}"/);
  assert.ok(!/https?:\/\/(?!agentscreen\.app|github\.com|example\.com|schema\.org)[^"\s<]+\.(js|css|woff2?)\b/.test(page));
  const ld = JSON.parse(between(page, '<script type="application/ld+json">', "</script>"));
  const types = ld["@graph"].map((n) => n["@type"]);
  assert.deepEqual(types, ["BreadcrumbList", "BlogPosting"]);
  const [crumbs, post] = ld["@graph"];
  assert.deepEqual(
    crumbs.itemListElement.map((c) => c.item),
    ["https://agentscreen.app/", "https://agentscreen.app/blog/", url],
  );
  assert.equal(post.datePublished, "2026-01-02");
  assert.equal(post.dateModified, "2026-01-05");
  assert.equal(post.author.name, "Fanzzzd");
  // The published_lists test reads the first "dateModified" and the visible Updated date.
  assert.equal(between(page, '"dateModified": "', '"'), "2026-01-05");
  assert.ok(page.includes('Published <time datetime="2026-01-02">Jan 2, 2026</time>'));
  assert.ok(page.includes('Updated <time datetime="2026-01-05">Jan 5, 2026</time>'));
  assert.ok(page.includes('<a href="https://example.com/?a=1&amp;b=2">link</a>'));
});

test("the index lists posts newest first and dates itself by the newest update", () => {
  const { files } = build(FIXTURES, tempPublic());
  const index = files.get("blog/index.html");
  assert.ok(index.indexOf("/blog/placeholder-newer/") < index.indexOf("/blog/placeholder-older/"));
  assert.ok(!index.includes("Placeholder draft"));
  assert.ok(!index.includes('name="robots"'));
  assert.equal(between(index, '"dateModified": "', '"'), "2026-02-01");
  assert.ok(index.includes('Updated <time datetime="2026-02-01">Feb 1, 2026</time>'));
});

test("the feed has one item per post with link, guid, pubDate and content", () => {
  const { files } = build(FIXTURES, tempPublic());
  const rss = files.get("blog/rss.xml");
  assert.ok(rss.startsWith('<?xml version="1.0" encoding="UTF-8"?>\n<rss version="2.0"'));
  const items = rss.split("<item>").slice(1);
  assert.equal(items.length, 2);
  const url = "https://agentscreen.app/blog/placeholder-newer/";
  assert.ok(items[0].includes(`<link>${url}</link>`));
  assert.ok(items[0].includes(`<guid isPermaLink="true">${url}</guid>`));
  assert.ok(items[0].includes("<pubDate>Sun, 01 Feb 2026 00:00:00 GMT</pubDate>"));
  assert.ok(items[0].includes("<description>A second test fixture, written as HTML. It ends with ]]&gt; on purpose.</description>"));
  assert.ok(items[0].includes("<![CDATA[<p>HTML fragment body with ]]]]><![CDATA[> inside.</p>]]>"));
  assert.ok(rss.includes("<lastBuildDate>Sun, 01 Feb 2026 00:00:00 GMT</lastBuildDate>"));
  const xmllint = spawnSync("xmllint", ["--noout", "-"], { input: rss });
  if (!xmllint.error) assert.equal(xmllint.status, 0, String(xmllint.stderr));
});

test("sitemap and llms.txt get the blog's entries, and an empty blog adds none", () => {
  const pub = tempPublic();
  const sitemap = readFileSync(join(pub, "sitemap.xml"), "utf8");
  const llms = readFileSync(join(pub, "llms.txt"), "utf8");
  const posts = loadPosts(FIXTURES);
  const withBlog = updateSitemap(sitemap, posts);
  assert.ok(withBlog.includes("<loc>https://agentscreen.app/blog/</loc>\n    <lastmod>2026-02-01</lastmod>"));
  assert.ok(withBlog.includes("<loc>https://agentscreen.app/blog/placeholder-older/</loc>\n    <lastmod>2026-01-05</lastmod>"));
  assert.equal(updateSitemap(withBlog, posts), withBlog);
  assert.equal(updateSitemap(withBlog, []), sitemap);
  const llmsBlog = updateLlms(llms, posts);
  assert.ok(llmsBlog.includes("## Blog\n\n- [Blog index](https://agentscreen.app/blog/)"));
  assert.ok(llmsBlog.indexOf("## Blog") < llmsBlog.indexOf("## Install"));
  assert.equal(updateLlms(llmsBlog, posts), llmsBlog);
  assert.equal(updateLlms(llmsBlog, []), llms);
  const empty = build(join(pub, "none"), pub).files;
  assert.ok(empty.get("blog/index.html").includes('<meta name="robots" content="noindex">'));
  assert.ok(!empty.get("blog/index.html").includes("dateModified"));
  assert.ok(!empty.get("blog/rss.xml").includes("<item>"));
});

test("--check fails on stale output, the build fixes it, and removed posts go away", () => {
  const pub = tempPublic();
  const run = (...args) => spawnSync(process.execPath, [SCRIPT, "--src", FIXTURES, "--public", pub, ...args]);
  assert.equal(run("--check").status, 1);
  assert.equal(run().status, 0);
  assert.equal(run("--check").status, 0, String(run("--check").stderr));
  assert.ok(existsSync(join(pub, "blog/placeholder-older/index.html")));
  // A post whose source is gone is deleted; a folder the generator didn't write stays.
  mkdirSync(join(pub, "blog/gone"));
  writeFileSync(join(pub, "blog/gone/index.html"), "<!-- Generated by scripts/blog.mjs from blog/gone.md. -->");
  mkdirSync(join(pub, "blog/hand-made"));
  writeFileSync(join(pub, "blog/hand-made/index.html"), "<p>mine</p>");
  assert.equal(run("--check").status, 1);
  execFileSync(process.execPath, [SCRIPT, "--src", FIXTURES, "--public", pub]);
  assert.ok(!existsSync(join(pub, "blog/gone")));
  assert.ok(existsSync(join(pub, "blog/hand-made/index.html")));
});

test("the fixtures stay out of the real site", () => {
  for (const file of ["sitemap.xml", "llms.txt", "blog/index.html", "blog/rss.xml"]) {
    assert.ok(!readFileSync(join(PUBLIC, file), "utf8").includes("placeholder-"), `${file} names a fixture`);
  }
});

async function fetchWorker(path, asset = { body: "", type: "text/html" }) {
  const env = {
    ASSETS: {
      fetch: async () => new Response(asset.body, { status: 200, headers: { "content-type": asset.type } }),
    },
  };
  return worker.fetch(new Request(`https://agentscreen.app${path}`), env, {});
}

test("the Worker redirects /blog and /blog/<slug> to the slash form with 301", async () => {
  for (const [path, to] of [
    ["/blog", "https://agentscreen.app/blog/"],
    ["/blog/my-post", "https://agentscreen.app/blog/my-post/"],
    ["/blog/my-post?ref=x", "https://agentscreen.app/blog/my-post/?ref=x"],
  ]) {
    const res = await fetchWorker(path);
    assert.equal(res.status, 301, path);
    assert.equal(res.headers.get("location"), to);
  }
  assert.equal((await fetchWorker("/blog/")).status, 200);
  assert.equal((await fetchWorker("/blog/my-post/")).status, 200);
});

test("the Worker serves /blog/rss.xml as RSS with UTF-8", async () => {
  const rss = await fetchWorker("/blog/rss.xml", { body: "<rss/>", type: "application/xml" });
  assert.equal(rss.status, 200);
  assert.equal(rss.headers.get("content-type"), "application/rss+xml; charset=utf-8");
  const sitemap = await fetchWorker("/sitemap.xml", { body: "<urlset/>", type: "application/xml" });
  assert.equal(sitemap.headers.get("content-type"), "application/xml; charset=utf-8");
});
