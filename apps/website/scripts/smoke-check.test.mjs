// Runs the post-deploy smoke check from .github/workflows/website.yml against a stub curl,
// so its retry loops are tested without the network.
import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const REPO = join(here, "../../..");
const WORKFLOW = join(REPO, ".github/workflows/website.yml");

// The `run: |` block of the step with this name, with its YAML indent removed.
export function stepScript(yaml, name) {
  const lines = yaml.split("\n");
  const at = lines.findIndex((l) => l.trim() === `- name: ${name}`);
  assert.ok(at >= 0, `no step ${name}`);
  const run = lines.findIndex((l, i) => i > at && /^\s+run: \|\s*$/.test(l));
  const body = [];
  let indent = null;
  for (const line of lines.slice(run + 1)) {
    if (line.trim() === "") {
      body.push("");
      continue;
    }
    const lead = line.length - line.trimStart().length;
    indent ??= lead;
    if (lead < indent) break;
    body.push(line.slice(indent));
  }
  return body.join("\n");
}

// A curl that answers like the live site, except that the first `failFirst` calls to each
// retried URL fail in transport (exit 7, as a refused connection does).
function stubCurl(dir, failFirst) {
  const latest = /const LATEST = "([^"]+)";/.exec(readFileSync(join(REPO, "apps/website/src/index.js"), "utf8"))[1];
  const script = `#!/usr/bin/env bash
url="\${@: -1}"
for a in "$@"; do case "$a" in https://*) url="$a";; esac; done
key="$(printf %s "$url" | tr -c 'a-zA-Z0-9' _)"
n=$(( $(cat "${dir}/$key" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "${dir}/$key"
case "$url" in
  */download|*/blog/|*/blog|*/blog/rss.xml)
    if (( n <= ${failFirst} )); then echo "curl: (7) Failed to connect" >&2; exit 7; fi;;
esac
case "$url" in
  https://agentscreen.app/) printf 'HTTP/2 200\\r\\nstrict-transport-security: max-age=63072000\\r\\n';;
  */404) printf 404;;
  */download) printf 'HTTP/2 302\\r\\nlocation: https://example.invalid/AgentScreen-${latest}.dmg\\r\\n';;
  */blog/) printf 200;;
  */blog) printf '301 https://agentscreen.app/blog/';;
  */blog/rss.xml) printf '200 application/rss+xml; charset=utf-8';;
  */media/*) printf 206;;
  *) echo "unexpected $url" >&2; exit 3;;
esac
`;
  writeFileSync(join(dir, "curl"), script);
  writeFileSync(join(dir, "sleep"), "#!/bin/sh\n");
  chmodSync(join(dir, "curl"), 0o755);
  chmodSync(join(dir, "sleep"), 0o755);
}

export function runSmoke(yaml, failFirst) {
  const dir = mkdtempSync(join(tmpdir(), "smoke-test-"));
  stubCurl(dir, failFirst);
  return spawnSync("bash", ["-c", stepScript(yaml, "Smoke check live endpoints")], {
    cwd: REPO,
    env: { ...process.env, PATH: `${dir}:${process.env.PATH}` },
    encoding: "utf8",
  });
}

const yaml = readFileSync(WORKFLOW, "utf8");

test("the smoke check passes when every endpoint answers", () => {
  const r = runSmoke(yaml, 0);
  assert.equal(r.status, 0, r.stdout + r.stderr);
});

test("the smoke check retries a curl transport failure instead of exiting", () => {
  const r = runSmoke(yaml, 2);
  assert.equal(r.status, 0, r.stdout + r.stderr);
  assert.match(r.stdout, /Waiting for \/download .*\(attempt 2\)/);
  assert.match(r.stdout, /Waiting for the blog routes \(attempt 2\)/);
});

test("the smoke check fails once the retries run out, and names the curl failure", () => {
  const r = runSmoke(yaml, 99);
  assert.equal(r.status, 1);
  assert.match(r.stdout, /::error::\/download did not redirect/);
  assert.match(r.stdout, /curl exited 7/);
});
