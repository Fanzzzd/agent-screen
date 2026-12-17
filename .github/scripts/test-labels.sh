#!/usr/bin/env bash
# Self-tests for check-labels.sh on synthetic manifests, issue templates,
# and live-label snapshots.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
check="$here/check-labels.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failed=0

expect() { # <name> <pass|fail> <cmd...>
  local name="$1" want="$2"
  shift 2
  local got=pass
  "$@" >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$want" ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: want $want, got $got"
    failed=1
  fi
}

cat > "$tmp/labels.json" <<'JSON'
[
  {
    "name": "needs-triage",
    "color": "fbca04",
    "description": "Awaiting maintainer review"
  },
  {
    "name": "ready-for-agent",
    "color": "0e8a16",
    "description": "Scoped and ready for autonomous implementation"
  },
  {
    "name": "good first issue",
    "color": "7057ff",
    "description": "Suitable for a first-time contributor"
  }
]
JSON

mkdir -p "$tmp/templates-ok"
cat > "$tmp/templates-ok/bug.yml" <<'YAML'
name: Bug report
type: Bug
labels: [needs-triage]
YAML
cat > "$tmp/templates-ok/feat.yml" <<'YAML'
name: Feature request
"type": "Feature"
"labels":
  - needs-triage
  - good first issue
YAML
cat > "$tmp/templates-ok/csv.yml" <<'YAML'
name: Comma-separated labels
type: Task
labels: "ready-for-agent, good first issue"
YAML
cat > "$tmp/templates-ok/config.yml" <<'YAML'
blank_issues_enabled: false
YAML

expect "valid manifest and inline/block/quoted/csv templates pass" pass \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-ok"

mkdir -p "$tmp/templates-empty"

cat > "$tmp/labels-dup.json" <<'JSON'
[
  {"name": "Needs-Triage", "color": "fbca04", "description": "A"},
  {"name": "needs-triage", "color": "fbca04", "description": "B"}
]
JSON
expect "case-insensitive duplicate label name fails" fail \
  "$check" --labels-file "$tmp/labels-dup.json" --templates-dir "$tmp/templates-empty"

cat > "$tmp/labels-badcolor.json" <<'JSON'
[
  {"name": "needs-triage", "color": "#FBCA04", "description": "A"}
]
JSON
expect "invalid hex color fails" fail \
  "$check" --labels-file "$tmp/labels-badcolor.json" --templates-dir "$tmp/templates-empty"

cat > "$tmp/labels-longdesc.json" <<'JSON'
[
  {"name": "needs-triage", "color": "fbca04", "description": "01234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890"}
]
JSON
expect "description over 100 characters fails" fail \
  "$check" --labels-file "$tmp/labels-longdesc.json" --templates-dir "$tmp/templates-empty"

cat > "$tmp/labels-concat.json" <<'JSON'
[{"name": "needs-triage", "color": "fbca04", "description": "A"}]
[{"name": "extra", "color": "0e8a16", "description": "B"}]
JSON
expect "concatenated JSON arrays in manifest fail" fail \
  "$check" --labels-file "$tmp/labels-concat.json" --templates-dir "$tmp/templates-empty"

mkdir -p "$tmp/templates-badlabel"
cat > "$tmp/templates-badlabel/bug.yml" <<'YAML'
name: Bug report
type: Bug
labels: [bug, needs-triage]
YAML
expect "template referencing unlisted label fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-badlabel"

mkdir -p "$tmp/templates-quoted-badlabel"
cat > "$tmp/templates-quoted-badlabel/bug.yml" <<'YAML'
name: Bug report
"labels": [rogue]
YAML
expect "quoted YAML labels key with unlisted label fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-quoted-badlabel"

mkdir -p "$tmp/templates-badtype"
cat > "$tmp/templates-badtype/bug.yml" <<'YAML'
name: Bug report
type: Incident
labels: [needs-triage]
YAML
expect "template referencing unknown Issue Type fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-badtype"

mkdir -p "$tmp/templates-quoted-badtype"
cat > "$tmp/templates-quoted-badtype/bug.yml" <<'YAML'
name: Bug report
"type": Incident
labels: [needs-triage]
YAML
expect "quoted YAML type key with unknown Issue Type fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-quoted-badtype"

mkdir -p "$tmp/templates-conflict"
cat > "$tmp/templates-conflict/bug.yml" <<'YAML'
name: Bug report
type: Bug
labels:
  - needs-triage
  - ready-for-agent
YAML
expect "template combining mutually exclusive triage labels fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-conflict"

cat > "$tmp/live-ok.json" <<'JSON'
[
  {"name": "good first issue", "color": "7057ff", "description": "Suitable for a first-time contributor"},
  {"name": "ready-for-agent", "color": "0E8A16", "description": "Scoped and ready for autonomous implementation"},
  {"name": "needs-triage", "color": "fbca04", "description": "Awaiting maintainer review"}
]
JSON
expect "live snapshot matching manifest passes" pass \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-ok" --live-json "$tmp/live-ok.json"

cat > "$tmp/live-extra.json" <<'JSON'
[
  {"name": "good first issue", "color": "7057ff", "description": "Suitable for a first-time contributor"},
  {"name": "needs-triage", "color": "fbca04", "description": "Awaiting maintainer review"},
  {"name": "ready-for-agent", "color": "0e8a16", "description": "Scoped and ready for autonomous implementation"},
  {"name": "rogue", "color": "ffffff", "description": "Unlisted"}
]
JSON
expect "extra live label fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-ok" --live-json "$tmp/live-extra.json"

cat > "$tmp/live-missing.json" <<'JSON'
[
  {"name": "needs-triage", "color": "fbca04", "description": "Awaiting maintainer review"}
]
JSON
expect "missing live label fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-ok" --live-json "$tmp/live-missing.json"

cat > "$tmp/live-drift.json" <<'JSON'
[
  {"name": "good first issue", "color": "7057ff", "description": "Suitable for a first-time contributor"},
  {"name": "needs-triage", "color": "fbca04", "description": "Changed description"},
  {"name": "ready-for-agent", "color": "0e8a16", "description": "Scoped and ready for autonomous implementation"}
]
JSON
expect "live label description drift fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-ok" --live-json "$tmp/live-drift.json"

expect "empty live snapshot fails" fail \
  "$check" --labels-file "$tmp/labels.json" --templates-dir "$tmp/templates-ok" --live-json /dev/null

exit "$failed"
