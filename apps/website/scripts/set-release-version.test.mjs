import test from "node:test";
import assert from "node:assert/strict";
import {
  updateWorkerSource,
  updateIndexHtml,
  updateLlmsTxt,
  updateSitemap,
  updateServerJson,
} from "./set-release-version.mjs";

test("updateWorkerSource replaces pinned LATEST version", () => {
  const input = 'const LATEST = "0.1.50";\nconst LATEST_DMG = `...`;\n';
  assert.equal(
    updateWorkerSource(input, "0.1.51"),
    'const LATEST = "0.1.51";\nconst LATEST_DMG = `...`;\n',
  );
  // Idempotent when already updated
  assert.equal(
    updateWorkerSource('const LATEST = "0.1.51";\n', "0.1.51"),
    'const LATEST = "0.1.51";\n',
  );
});

test("updateIndexHtml updates softwareVersion and DMG notice without touching unrelated text", () => {
  const input = [
    '  "softwareVersion": "0.1.50",',
    '  <p><strong>Downloading AgentScreen-0.1.50.dmg.</strong> Drag it.</p>',
    '  <p>Since 0.1.50 this stays untouched.</p>',
  ].join("\n");
  const out = updateIndexHtml(input, "0.1.52");
  assert.match(out, /"softwareVersion": "0.1.52"/);
  assert.match(out, /Downloading AgentScreen-0\.1\.52\.dmg\./);
  assert.match(out, /Since 0\.1\.50 this stays untouched\./);
});

test("updateLlmsTxt updates both llms.txt and llms-full.txt release lines", () => {
  assert.equal(
    updateLlmsTxt("Current release: 0.1.50 (2026-12-08).", "0.1.51", "2026-12-10"),
    "Current release: 0.1.51 (2026-12-10).",
  );
  assert.equal(
    updateLlmsTxt("This file describes release 0.1.50 (2026-12-08).", "0.1.51", "2026-12-10"),
    "This file describes release 0.1.51 (2026-12-10).",
  );
});

test("updateSitemap dates only the named pages", () => {
  const input = [
    "<url>\n    <loc>https://agentscreen.app/</loc>\n    <lastmod>2026-12-10</lastmod>\n  </url>",
    "<url>\n    <loc>https://agentscreen.app/codex/</loc>\n    <lastmod>2026-12-10</lastmod>\n  </url>",
  ].join("\n");
  const out = updateSitemap(input, ["https://agentscreen.app/"], "2026-12-14");
  assert.match(out, /app\/<\/loc>\n    <lastmod>2026-12-14</);
  assert.match(out, /codex\/<\/loc>\n    <lastmod>2026-12-10</);
  assert.throws(() => updateSitemap(input, ["https://agentscreen.app/nope/"], "2026-12-14"));
});

test("updateServerJson sets the top-level version only", () => {
  const input = `${JSON.stringify({ name: "io.github.x/y", version: "0.1.50", _meta: { version: "keep" } }, null, 2)}\n`;
  const out = JSON.parse(updateServerJson(input, "0.1.53"));
  assert.equal(out.version, "0.1.53");
  assert.equal(out._meta.version, "keep");
  assert.equal(updateServerJson(updateServerJson(input, "0.1.53"), "0.1.53"), updateServerJson(input, "0.1.53"));
});

test("applyReleaseVersion writes nothing when one file fails to match", async (t) => {
  const { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const { pathToFileURL } = await import("node:url");
  const { applyReleaseVersion } = await import("./set-release-version.mjs");
  const root = mkdtempSync(join(tmpdir(), "relver-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const site = join(root, "apps", "website");
  mkdirSync(join(site, "src"), { recursive: true });
  mkdirSync(join(site, "public"), { recursive: true });
  const html = '"softwareVersion": "0.1.50"\n';
  writeFileSync(join(site, "src/index.js"), 'const LATEST = "0.1.50";\n');
  writeFileSync(join(site, "public/index.html"), html);
  writeFileSync(join(site, "public/llms.txt"), "Current release: 0.1.50 (2026-12-08).\n");
  writeFileSync(join(site, "public/llms-full.txt"), "Current release: 0.1.50 (2026-12-08).\n");
  writeFileSync(join(site, "public/sitemap.xml"), "<urlset></urlset>\n");
  writeFileSync(join(root, "server.json"), '{\n  "version": "0.1.50"\n}\n');
  const dir = pathToFileURL(`${site}/`);
  assert.throws(() => applyReleaseVersion(dir, "0.1.51", "2026-12-14"), /sitemap/);
  assert.equal(readFileSync(join(site, "public/index.html"), "utf8"), html);
  assert.match(readFileSync(join(root, "server.json"), "utf8"), /0\.1\.50/);
});
