import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  build,
  isGenerated,
  loadPosts,
  parseFrontMatter,
  rssDate,
  updateLlms,
  updateSitemap,
  writtenDate,
} from "./blog.mjs";
import { updateLlmsTxt } from "./set-release-version.mjs";
import { versionUrls } from "./version-media.mjs";
import { createHash } from "node:crypto";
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
  writeFileSync(join(dir, "bad.html"), "---\ntitle: T\ndescription: D\npublished: 2026-02-30\n---\n");
  assert.throws(() => loadPosts(dir), /published must be a date/);
  writeFileSync(join(dir, "bad.html"), "---\ntitle: T\ndescription: D\npublished: 2026-02-03\nupdated: 2026-02-01\n---\n");
  assert.throws(() => loadPosts(dir), /before published/);
  writeFileSync(join(dir, "bad.html"), "---\ntitle: T\npublished: 2026-02-03\n---\n");
  assert.throws(() => loadPosts(dir), /needs description/);
  assert.throws(() => loadPosts(join(dir, "missing")), /missing: no such folder of posts/);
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
  assert.match(page, /<img src="\/og\.png\?v=[0-9a-f]{10}" alt="Fixture image"/);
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

test("the feed has one summary item per post: title, link, guid, pubDate and description", () => {
  const { files } = build(FIXTURES, tempPublic());
  const rss = files.get("blog/rss.xml");
  assert.ok(rss.startsWith('<?xml version="1.0" encoding="UTF-8"?>\n<!-- Generated by scripts/blog.mjs'));
  assert.ok(rss.includes('\n<rss version="2.0"'));
  const items = rss.split("<item>").slice(1);
  assert.equal(items.length, 2);
  const url = "https://agentscreen.app/blog/placeholder-newer/";
  assert.ok(items[0].includes(`<link>${url}</link>`));
  assert.ok(items[0].includes(`<guid isPermaLink="true">${url}</guid>`));
  assert.ok(items[0].includes("<pubDate>Sun, 01 Feb 2026 00:00:00 GMT</pubDate>"));
  assert.ok(items[0].includes("<description>A second test fixture, written as HTML. It ends with ]]&gt; on purpose.</description>"));
  assert.ok(items[0].includes("<title>Placeholder newer post</title>"));
  // A summary feed: no post HTML.
  assert.ok(!rss.includes("CDATA") && !rss.includes("content:encoded") && !rss.includes("fragment body"));
  assert.ok(rss.includes("<lastBuildDate>Sun, 01 Feb 2026 00:00:00 GMT</lastBuildDate>"));
  const xmllint = spawnSync("xmllint", ["--noout", "-"], { input: rss });
  if (!xmllint.error) assert.equal(xmllint.status, 0, String(xmllint.stderr));
});

test("sitemap and llms.txt get the blog's entries, and an empty blog adds none", () => {
  const pub = tempPublic();
  // The baseline drops the real site's blog entries, so this holds once real posts exist.
  const sitemap = updateSitemap(readFileSync(join(pub, "sitemap.xml"), "utf8"), []);
  const llms = updateLlms(readFileSync(join(pub, "llms.txt"), "utf8"), []);
  assert.ok(!sitemap.includes("/blog/") && !llms.includes("## Blog"));
  const posts = loadPosts(FIXTURES);
  const withBlog = updateSitemap(sitemap, posts);
  assert.ok(withBlog.includes("<loc>https://agentscreen.app/blog/</loc>\n    <lastmod>2026-02-01</lastmod>"));
  assert.ok(withBlog.includes("<loc>https://agentscreen.app/blog/placeholder-older/</loc>\n    <lastmod>2026-01-05</lastmod>"));
  assert.equal(updateSitemap(withBlog, posts), withBlog);
  assert.equal(updateSitemap(withBlog, []), sitemap);
  const llmsBlog = updateLlms(llms, posts);
  assert.ok(llmsBlog.includes("<!-- blog:start -->\n\n## Blog\n\n- [Blog index](https://agentscreen.app/blog/)"));
  assert.ok(llmsBlog.includes("): A test fixture for the blog generator, never published.\n\n<!-- blog:end -->\n"));
  assert.equal(updateLlms(llmsBlog, posts), llmsBlog);
  assert.equal(updateLlms(llmsBlog, []), llms);
  mkdirSync(join(pub, "none"));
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
  // A removed post's page and any other file the blog did not write are named, never deleted.
  mkdirSync(join(pub, "blog/gone"));
  writeFileSync(join(pub, "blog/gone/index.html"), "<!-- Generated by scripts/blog.mjs from blog/gone.html. -->");
  writeFileSync(join(pub, "blog/gone/chart.png"), "png");
  for (const args of [["--check"], []]) {
    const res = run(...args);
    assert.equal(res.status, 1, args.join());
    assert.match(String(res.stderr), /not the blog's output: blog\/gone\/chart\.png, blog\/gone\/index\.html/);
  }
  assert.ok(existsSync(join(pub, "blog/gone/index.html")));
  assert.ok(existsSync(join(pub, "blog/gone/chart.png")));
  // A --src that does not exist is an error and writes nothing.
  const typo = spawnSync(process.execPath, [SCRIPT, "--src", join(pub, "nope"), "--public", pub]);
  assert.equal(typo.status, 1);
  assert.match(String(typo.stderr), /nope: no such folder of posts/);
  assert.ok(existsSync(join(pub, "blog/placeholder-older/index.html")));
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

// A blog with posts whose text could trip the generator, built twice.
function trickyBlog() {
  const src = mkdtempSync(join(tmpdir(), "blog-tricky-"));
  writeFileSync(
    join(src, "new-post.html"),
    '---\ntitle: "Costs $& more ## not a heading <!-- blog:end -->"\ndescription: "Uses $1 and ## Install too"\npublished: 2026-03-01\n---\n<p><img src="/og.png" alt="Output of ls"></p>\n<pre><code>&lt;link href=&quot;/styles.css&quot;&gt;</code></pre>\n',
  );
  writeFileSync(
    join(src, "old-post.html"),
    "---\ntitle: \"Current release: 0.1.52\"\ndescription: This file describes release 0.1.52 (2026-12-13).\npublished: 2026-01-01\nupdated: 2026-03-03\n---\n<p>Body.</p>\n",
  );
  return src;
}

test("an old post updated last dates the index, as published_lists reads it", () => {
  const { files } = build(trickyBlog(), tempPublic());
  const index = files.get("blog/index.html");
  assert.equal(between(index, '"dateModified": "', '"'), "2026-03-03");
  assert.ok(index.includes('Updated <time datetime="2026-03-03">Mar 3, 2026</time>'));
  assert.ok(files.get("sitemap.xml").includes("<loc>https://agentscreen.app/blog/</loc>\n    <lastmod>2026-03-03</lastmod>"));
});

test("a second build of tricky posts changes nothing, and the feed parses", () => {
  const src = trickyBlog();
  const pub = tempPublic();
  const run = (...args) => spawnSync(process.execPath, [SCRIPT, "--src", src, "--public", pub, ...args]);
  assert.equal(run().status, 0);
  assert.equal(run("--check").status, 0, String(run("--check").stderr));
  const llms = readFileSync(join(pub, "llms.txt"), "utf8");
  assert.equal(llms.split("## Blog\n").length, 2);
  assert.ok(llms.includes("- [Costs $& more ## not a heading <!-- blog:end -->](https://agentscreen.app/blog/new-post/): Uses $1 and ## Install too"));
  const rss = readFileSync(join(pub, "blog/rss.xml"), "utf8");
  assert.ok(rss.includes("<title>Costs $&amp; more ## not a heading &lt;!-- blog:end --&gt;</title>"));
  assert.ok(!rss.includes("<p>") && !rss.includes("&lt;p&gt;"));
  const xmllint = spawnSync("xmllint", ["--noout", "-"], { input: rss });
  if (!xmllint.error) assert.equal(xmllint.status, 0, String(xmllint.stderr));
  const page = readFileSync(join(pub, "blog/new-post/index.html"), "utf8");
  assert.ok(page.includes('<pre><code>&lt;link href=&quot;/styles.css&quot;&gt;</code></pre>'));
  assert.match(page, /<img src="\/og\.png\?v=[0-9a-f]{10}" alt="Output of ls"/);
  // A release after the first post leaves the blog's llms.txt lines alone, so --check still passes.
  writeFileSync(join(pub, "llms.txt"), updateLlmsTxt(readFileSync(join(pub, "llms.txt"), "utf8"), "9.9.9", "2026-12-31"));
  const released = readFileSync(join(pub, "llms.txt"), "utf8");
  assert.ok(released.includes("Current release: 9.9.9 (2026-12-31)"));
  assert.ok(
    released.includes(
      "- [Current release: 0.1.52](https://agentscreen.app/blog/old-post/): This file describes release 0.1.52 (2026-12-13).",
    ),
  );
  assert.equal(run("--check").status, 0, String(run("--check").stderr));
});

test("a CRLF sitemap keeps CRLF when blog entries are removed and added", () => {
  const lf = updateSitemap(readFileSync(join(PUBLIC, "sitemap.xml"), "utf8").replace(/\r\n/g, "\n"), []);
  const crlf = lf.replace(/\n/g, "\r\n");
  const posts = loadPosts(FIXTURES);
  const withBlog = updateSitemap(crlf, posts);
  assert.equal(withBlog, updateSitemap(lf, posts).replace(/\n/g, "\r\n"));
  assert.doesNotMatch(withBlog, /\r(?!\n)|(?<!\r)\n/);
  assert.equal(updateSitemap(withBlog, posts), withBlog);
  assert.equal(updateSitemap(withBlog, []), crlf);
});

// One post in its own source folder.
function onePost(body, { title = "T", front = "" } = {}) {
  const src = mkdtempSync(join(tmpdir(), "blog-one-"));
  writeFileSync(join(src, "pic.html"), `---\ntitle: ${title}\ndescription: d\npublished: 2026-02-03\n${front}---\n${body}\n`);
  return src;
}

test("generated pages already carry the versions version-media.mjs writes", () => {
  const pub = tempPublic();
  const { files } = build(FIXTURES, pub);
  const hash = (path) => createHash("sha256").update(readFileSync(join(pub, path.slice(1)))).digest("hex").slice(0, 10);
  for (const [rel, text] of files) if (rel.endsWith(".html")) assert.equal(versionUrls(text, hash), text, rel);
});

test("titles reach JSON-LD JSON-escaped, and the script block cannot be closed", () => {
  const title = `Quotes " and \\ and </script><b>`;
  const { files } = build(onePost("x", { title: `'${title}'` }), tempPublic());
  for (const rel of ["blog/pic/index.html", "blog/index.html"]) {
    const page = files.get(rel);
    const json = between(page, '<script type="application/ld+json">', "</script>");
    assert.ok(!json.includes("<"), rel);
    const headlines = JSON.parse(json)["@graph"].flatMap((n) => [n.headline, ...(n.blogPost ?? []).map((p) => p.headline)]);
    assert.ok(headlines.includes(title), rel);
  }
});

test("draft must be a boolean", () => {
  assert.throws(() => loadPosts(onePost("x", { front: 'draft: "true"\n' })), /draft must be true or false/);
  assert.throws(() => loadPosts(onePost("x", { front: "draft: true # later\n" })), /draft must be true or false/);
  assert.deepEqual(loadPosts(onePost("x", { front: "draft: true\n" })), []);
});

test("a title or description with an XML-forbidden character fails with the file named", () => {
  const dir = mkdtempSync(join(tmpdir(), "blog-ctrl-"));
  writeFileSync(join(dir, "ansi.html"), "---\ntitle: Colors \u001b[31mred\ndescription: d\npublished: 2026-02-03\n---\nx\n");
  assert.throws(() => loadPosts(dir), /ansi\.html: title holds a control character/);
  writeFileSync(join(dir, "ansi.html"), "---\ntitle: T\ndescription: bell \u0007\npublished: 2026-02-03\n---\nx\n");
  assert.throws(() => loadPosts(dir), /ansi\.html: description holds a control character/);
});

test("same-day posts sort by slug the same way in every locale", () => {
  const src = mkdtempSync(join(tmpdir(), "blog-sort-"));
  for (const slug of ["codex", "chrome", "b2"]) {
    writeFileSync(join(src, `${slug}.html`), `---\ntitle: ${slug}\ndescription: d\npublished: 2026-04-01\n---\nx\n`);
  }
  assert.deepEqual(loadPosts(src).map((p) => p.slug), ["b2", "chrome", "codex"]);
  const czech = spawnSync(
    process.execPath,
    ["--input-type=module", "-e", `import { loadPosts } from ${JSON.stringify(SCRIPT)}; console.log(loadPosts(${JSON.stringify(src)}).map((p) => p.slug).join())`],
    { env: { ...process.env, LANG: "cs_CZ.UTF-8", LC_ALL: "cs_CZ.UTF-8" } },
  );
  assert.equal(String(czech.stdout).trim(), "b2,chrome,codex");
});

test("llms.txt link labels escape brackets and backslashes", () => {
  const llms = updateLlms("# x\n\n<!-- blog:start -->\n<!-- blog:end -->\n", [
    { title: "Using the ⌘] shortcut [beta] \\o/", url: "https://agentscreen.app/blog/k/", description: "d" },
  ]);
  assert.ok(llms.includes("- [Using the ⌘\\] shortcut \\[beta\\] \\\\o/](https://agentscreen.app/blog/k/): d"));
});

test("the scripts run their main through a symlinked path", () => {
  const dir = mkdtempSync(join(tmpdir(), "blog-link-"));
  // blog.mjs --check through a symlink still fails on stale output.
  const pub = tempPublic();
  symlinkSync(SCRIPT, join(dir, "blog.mjs"));
  const blog = spawnSync(process.execPath, [join(dir, "blog.mjs"), "--src", FIXTURES, "--public", pub, "--check"]);
  assert.equal(blog.status, 1);
  assert.match(String(blog.stderr), /stale/);
  // version-media.mjs --check through a symlink fails on a stale copy of a site in a temporary folder.
  const root = mkdtempSync(join(tmpdir(), "media-link-"));
  const site = join(root, "apps", "website");
  for (const sub of ["scripts", "public", "src"]) mkdirSync(join(site, sub), { recursive: true });
  mkdirSync(join(root, "skills", "agent-screen"), { recursive: true });
  copyFileSync(join(here, "version-media.mjs"), join(site, "scripts", "version-media.mjs"));
  writeFileSync(join(site, "public", "styles.css"), "body{}");
  writeFileSync(join(site, "public", "index.html"), '<link rel="stylesheet" href="/styles.css?v=old">\n"softwareVersion": "1.0.0"\n');
  writeFileSync(join(site, "src", "index.js"), 'const LATEST = "1.0.0";\n');
  writeFileSync(join(root, "skills", "agent-screen", "SKILL.md"), "skill\n");
  writeFileSync(join(site, "public", "SKILL.md"), "skill\n");
  symlinkSync(join(site, "scripts", "version-media.mjs"), join(dir, "version-media.mjs"));
  const media = spawnSync(process.execPath, [join(dir, "version-media.mjs"), "--check"]);
  assert.equal(media.status, 1);
  assert.match(String(media.stderr), /Stale .* versions in: index\.html/);
  assert.ok(readFileSync(join(site, "public", "index.html"), "utf8").includes("?v=old"));
});

test("updateLlms owns only the lines between its markers, in the file's line endings", () => {
  const post = { title: "P", url: "https://agentscreen.app/blog/p/", description: "d" };
  for (const eol of ["\n", "\r\n"]) {
    const base = ["# x", "", "<!-- blog:start -->", "<!-- blog:end -->", "", "## Notes", "  ## Indented", "## Blog ", ""].join(eol);
    const added = updateLlms(base, [post]);
    assert.equal(
      added,
      ["# x", "", "<!-- blog:start -->", "", "## Blog", "", "- [Blog index](https://agentscreen.app/blog/) and [RSS feed](https://agentscreen.app/blog/rss.xml)", "- [P](https://agentscreen.app/blog/p/): d", "", "<!-- blog:end -->", "", "## Notes", "  ## Indented", "## Blog ", ""].join(eol),
    );
    assert.equal(updateLlms(added, [post]), added);
    assert.equal(updateLlms(added, []), base);
    if (eol === "\r\n") assert.ok(!/[^\r]\n/.test(added));
  }
  // Mixed endings: the bytes outside the markers stay as they were; new lines use the start line's ending.
  const before = "# x\r\nintro\n\r\n<!-- blog:start -->\r\n";
  const after = "<!-- blog:end -->\nnotes\r\nlast";
  const mixed = updateLlms(`${before}old\nlines\r\n${after}`, [post]);
  assert.ok(mixed.startsWith(before) && mixed.endsWith(after));
  assert.equal(mixed.slice(before.length, -after.length), ["", "## Blog", "", "- [Blog index](https://agentscreen.app/blog/) and [RSS feed](https://agentscreen.app/blog/rss.xml)", "- [P](https://agentscreen.app/blog/p/): d", ""].map((l) => `${l}\r\n`).join(""));
  assert.equal(updateLlms(mixed, []), before + after);
  for (const bad of ["# x\n", "<!-- blog:start -->\n", "<!-- blog:end -->\n<!-- blog:start -->\n", "<!-- blog:start -->\n<!-- blog:start -->\n<!-- blog:end -->\n", " <!-- blog:start -->\n<!-- blog:end -->\n"]) {
    assert.throws(() => updateLlms(bad, []), /one <!-- blog:start --> line/, JSON.stringify(bad));
  }
});

test("only a file that starts with the marker line counts as generated", () => {
  const mark = "<!-- Generated by scripts/blog.mjs from apps/website/blog/. Edit the posts there, then run node apps/website/scripts/blog.mjs. -->";
  assert.ok(isGenerated(`${mark}\nx`));
  assert.ok(isGenerated(`<!doctype html>\r\n${mark}\r\nx`));
  assert.ok(isGenerated(`<?xml version="1.0" encoding="UTF-8"?>\n${mark}\n<rss>`));
  for (const text of [`x\n${mark}`, `<!doctype html>\n<html>\n${mark}`, ` ${mark}`, `${mark.slice(0, -4)}\n`]) {
    assert.ok(!isGenerated(text), text);
  }
  const pub = tempPublic();
  const handwritten = `<!doctype html>\n<html><body><textarea>${mark}</textarea></body></html>\n`;
  mkdirSync(join(pub, "blog"), { recursive: true });
  writeFileSync(join(pub, "blog/index.html"), handwritten);
  assert.throws(() => build(FIXTURES, pub), /blog\/index\.html: not written by blog\.mjs/);
  for (const args of [["--check"], []]) {
    const res = spawnSync(process.execPath, [SCRIPT, "--src", FIXTURES, "--public", pub, ...args]);
    assert.equal(res.status, 1);
    assert.match(String(res.stderr), /blog\/index\.html: not written by blog\.mjs/);
  }
  assert.equal(readFileSync(join(pub, "blog/index.html"), "utf8"), handwritten);
});

test("Markdown posts are refused: posts are HTML fragments", () => {
  const src = mkdtempSync(join(tmpdir(), "blog-md-"));
  writeFileSync(join(src, "old.md"), "---\ntitle: T\ndescription: d\npublished: 2026-02-03\n---\nx\n");
  assert.throws(() => loadPosts(src), /old\.md: posts are HTML fragments/);
});

test("a file without the marker is never overwritten or claimed, and --check says so", () => {
  for (const rel of ["blog/index.html", "blog/rss.xml", "blog/placeholder-older/index.html"]) {
    const pub = tempPublic();
    mkdirSync(dirname(join(pub, rel)), { recursive: true });
    writeFileSync(join(pub, rel), "hand-written");
    assert.throws(() => build(FIXTURES, pub), new RegExp(`${rel.replace(/[./]/g, "\\$&")}: not written by blog\\.mjs`));
    for (const args of [["--check"], []]) {
      const res = spawnSync(process.execPath, [SCRIPT, "--src", FIXTURES, "--public", pub, ...args]);
      assert.equal(res.status, 1);
      assert.match(String(res.stderr), /not written by blog\.mjs/);
    }
    assert.equal(readFileSync(join(pub, rel), "utf8"), "hand-written");
  }
});
