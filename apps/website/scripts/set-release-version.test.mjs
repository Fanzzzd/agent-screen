import test from "node:test";
import assert from "node:assert/strict";
import {
  updateWorkerSource,
  updateIndexHtml,
  updateLlmsTxt,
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
