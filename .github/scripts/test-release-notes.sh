#!/usr/bin/env bash
# Tests release-notes.sh on sample changelogs and the real CHANGELOG.md.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
script="$here/release-notes.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failed=0
pass() { echo "ok   $1"; }
fail() { echo "FAIL $1: $2"; failed=1; }

cat > "$tmp/CHANGELOG.md" << 'EOF'
# Changelog

## 0.1.61 (2026-12-22)

### Notes

```markdown
## 0.1.60 (example inside a fenced block)
```

## 0.1.60 (2026-12-21)

### Features

- Added linked Announcements discussions.

### Fixes

- Kept fenced headings intact:

```markdown
## Not a release boundary
### Not a release heading
```

~~~markdown
## Also not a release boundary
### Also not promoted
~~~

#### Nested detail

- Details here.

## 0.1.6 (2026-12-01)

### Fixes

- Prefix version must not collide with 0.1.60.

## 0.1.5 (2026-12-01)

EOF

cat > "$tmp/footer.md" << 'EOF'
Install via Homebrew.

Watch -> Releases.
EOF

got="$("$script" 0.1.60 "$tmp/CHANGELOG.md" "$tmp/footer.md")"
want="$(cat << 'EOF'
## Features

- Added linked Announcements discussions.

## Fixes

- Kept fenced headings intact:

```markdown
## Not a release boundary
### Not a release heading
```

~~~markdown
## Also not a release boundary
### Also not promoted
~~~

### Nested detail

- Details here.

Install via Homebrew.

Watch -> Releases.
EOF
)"

if [[ "$got" == "$want" ]]; then
  pass "extracts section, promotes non-fenced headings, appends footer"
else
  fail "extracts section, promotes non-fenced headings, appends footer" "$(diff -u <(printf '%s\n' "$want") <(printf '%s\n' "$got") || true)"
fi

got_prefix="$("$script" 0.1.6 "$tmp/CHANGELOG.md" /dev/null)"
want_prefix="$(printf '## Fixes\n\n- Prefix version must not collide with 0.1.60.')"
if [[ "$got_prefix" == "$want_prefix" ]]; then
  pass "matches exact version without colliding with 0.1.60"
else
  fail "matches exact version without colliding with 0.1.60" "got: $got_prefix"
fi

if "$script" 0.1.5 "$tmp/CHANGELOG.md" "$tmp/footer.md" > /dev/null 2>&1; then
  fail "rejects empty release section" "expected non-zero exit"
else
  pass "rejects empty release section"
fi

if "$script" 9.9.9 "$tmp/CHANGELOG.md" "$tmp/footer.md" > /dev/null 2>&1; then
  fail "rejects missing version" "expected non-zero exit"
else
  pass "rejects missing version"
fi

real_got="$("$script" 0.1.59 "$root/CHANGELOG.md" "$root/.github/release-footer.md")"
if [[ "$real_got" == *"## Fixes"* ]] && [[ "$real_got" == *"Watch -> Custom -> Releases"* ]]; then
  pass "renders real CHANGELOG.md 0.1.59 with footer"
else
  fail "renders real CHANGELOG.md 0.1.59 with footer" "unexpected output"
fi

exit "$failed"
