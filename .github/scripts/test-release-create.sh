#!/usr/bin/env bash
# Exercise the publisher against a directory of assets instead of GitHub.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export PATH="$tmp:$PATH" GITHUB_OUTPUT="$tmp/output"
export REMOTE="$tmp/remote" LOG="$tmp/log" MODE=ok
cat > "$tmp/gh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> "$LOG"
if [[ $1 == api ]]; then
  [[ "$1 $2 $3" == 'api --method DELETE' && $# == 4 ]]
  if [[ $4 == https://api.example.org/draft ]]; then
    [[ -f "$REMOTE.draft" ]]
    rm -r "$REMOTE" "$REMOTE.draft"
  else
    file="$REMOTE/${4#https://api.example.org/assets/}"
    [[ -f "$file" && ! -s "$file" ]]
    rm "$file"
  fi
  exit
fi
[[ $1 == release ]]
op=$2
shift 3
case $op in
  view)
    if [[ $MODE == unavailable || ($MODE == after502 && -f "$REMOTE.attempt") ]]; then
      echo "HTTP 502: Bad Gateway" >&2
      exit 1
    fi
    if [[ ! -d "$REMOTE" ]]; then
      if [[ $MODE == http404 ]]; then echo 'HTTP 404' >&2; else echo 'release not found' >&2; fi
      exit 1
    fi
    for file in "$REMOTE"/*; do
      [[ -e "$file" ]] || continue
      if [[ -s "$file" ]]; then echo "uploaded ${file##*/}"; else echo "starter ${file##*/}"; fi
    done | jq -Rn --arg draft "$(cat "$REMOTE.draft" 2>/dev/null || true)" \
      '[inputs | split(" ") | {state: .[0], name: .[1], apiUrl: "https://api.example.org/assets/\(.[1])"}] | {apiUrl: "https://api.example.org/draft", assets: ., isDraft: ($draft != ""), targetCommitish: $draft}'
    ;;
  create)
    touch "$REMOTE.attempt"
    case $MODE in
      after403) mkdir "$REMOTE"; echo 'HTTP 403' >&2; exit 1 ;;
      always403|after502) echo 'HTTP 403' >&2; exit 1 ;;
      fallback|http404)
        if [[ "$*" == *--discussion-category* ]]; then
          echo 'Resource not accessible by integration' >&2
          exit 1
        fi ;;
      invalid) echo 'HTTP 422' >&2; exit 1 ;;
      filename) echo 'cannot open 0.403.0.dmg' >&2; exit 1 ;;
    esac
    mkdir "$REMOTE"
    while [[ $1 != --* ]]; do cp "$1" "$REMOTE/"; shift; done
    if [[ "$MODE" == corrupt ]]; then echo corrupt >> "$REMOTE/"*.zip; fi
    ;;
  upload)
    for file in "$@"; do
      [[ $file != --clobber ]] || continue
      [[ ! -e "$REMOTE/${file##*/}" || "$*" == *--clobber* ]]
      cp "$file" "$REMOTE/"
    done ;;
  download)
    [[ $1 == --dir ]]
    dir=$2
    mkdir -p "$dir"
    shift 2
    while (($#)); do
      [[ $1 == --pattern ]]
      cp "$REMOTE/$2" "$dir/"
      shift 2
    done ;;
  edit) ;;
  *) exit 99 ;;
esac
SH
chmod +x "$tmp/gh"
echo notes > "$tmp/notes"
dir="$tmp/assets"
mkdir "$dir"
fixtures() {
  version=$1
  dmg="AgentScreen-$version.dmg"
  zip="AgentScreen-$version-windows-x86_64-beta.zip"
  tar="AgentScreen-$version-linux-x86_64.tar.gz"
  deb="AgentScreen-$version-linux-x86_64.deb"
  for name in "$dmg" "$zip" "$tar" "$deb"; do
    echo "$name" > "$dir/$name"
    (cd "$dir" && sha256sum "$name" > "$name.sha256")
  done
  echo "<enclosure url=\"https://example.org/$dmg\" />" > "$dir/appcast.xml"
}
run() {
  : > "$LOG"
  local result=ok
  "$here/release-create.sh" "$version" "$dir" deadbeef "$tmp/notes" > "$tmp/out" 2>&1 || result=fail
  if [[ "$result" != "$1" ]]; then cat "$tmp/out" "$LOG"; exit 1; fi
  echo "ok   $2"
}
no_writes() {
  if grep -Eq '^(release (create|upload|edit)|api)' "$LOG"; then cat "$LOG"; exit 1; fi
}

fixtures 0.1.60
for MODE in fallback http404 always403 after403 after502 invalid filename unavailable corrupt; do
  REMOTE="$tmp/$MODE"
  case "$MODE" in
    fallback|http404) run ok "$MODE"; grep -q '::warning::' "$tmp/out" ;;
    *) run fail "$MODE" ;;
  esac
  count=$(grep -c '^release create' "$LOG" || true)
  case "$MODE" in
    fallback|http404|always403) [[ $count == 2 ]] ;;
    unavailable) [[ $count == 0 ]] ;;
    *) [[ $count == 1 ]] ;;
  esac
done
MODE=ok
REMOTE="$tmp/stable"
for name in "$dmg" "$zip" "$tar" "$deb"; do
  mv "$dir/$name" "$tmp/hold"
  run fail "reject missing $name"
  [[ ! -s "$LOG" ]]
  mv "$tmp/hold" "$dir/$name"
  echo bad >> "$dir/$name.sha256"
  run fail "reject bad $name.sha256"
  [[ ! -s "$LOG" ]]
  fixtures 0.1.60
done
run ok 'create with all four downloads, checksums and signed feed'
grep -q 'release create v0.1.60 .*appcast.xml .*--discussion-category Announcements' "$LOG"
no_uploads=$(grep -c 'release upload' "$LOG" || true)
[[ "$no_uploads" == 0 ]]
diff -r "$dir" "$REMOTE"
run ok 'unchanged retry'
no_writes
for name in "$dmg" "$zip" "$tar" "$deb"; do
  mv "$REMOTE/$name.sha256" "$tmp/hold"
  echo bad > "$REMOTE/$name.sha256"
  run fail "reject published checksum mismatch for $name"
  no_writes
  mv "$tmp/hold" "$REMOTE/$name.sha256"
done
mv "$REMOTE/$tar" "$tmp/hold"
echo rebuilt > "$dir/$tar"
(cd "$dir" && sha256sum "$tar" > "$tar.sha256")
run fail 'reject a rebuild that contradicts the surviving checksum'
no_writes
fixtures 0.1.60
mv "$REMOTE/$deb.sha256" "$tmp/hold2"
run ok 'repair missing package and checksum only'
diff -r "$dir" "$REMOTE"
echo rebuilt > "$dir/$dmg"
(cd "$dir" && sha256sum "$dmg" > "$dmg.sha256")
echo rebuilt >> "$dir/appcast.xml"
run ok 'keep an existing signed pair and use the published DMG hash'
no_writes
[[ "$(tail -1 "$GITHUB_OUTPUT")" == "dmg_sha=$(cut -d' ' -f1 "$REMOTE/$dmg.sha256")" ]]
mv "$REMOTE/$dmg.sha256" "$tmp/original.sha256"
run ok 'recover a missing checksum from the published DMG after a rebuild'
cmp "$tmp/original.sha256" "$REMOTE/$dmg.sha256"
[[ "$(tail -1 "$GITHUB_OUTPUT")" == "dmg_sha=$(cut -d' ' -f1 "$tmp/original.sha256")" ]]
[[ $(grep -c '^release upload' "$LOG") == 1 ]]
mv "$REMOTE/$dmg.sha256" "$tmp/original.sha256"
mv "$REMOTE/appcast.xml" "$tmp/feed"
run fail 'never attach a rebuilt feed to different bytes'
no_writes
fixtures 0.1.60
run ok 'repair a missing appcast with the original build'
diff -r "$dir" "$REMOTE"

for name in "$dmg" "$zip.sha256" appcast.xml; do : > "$REMOTE/$name"; done
run ok 'replace the empty assets of a failed upload'
diff -r "$dir" "$REMOTE"

REMOTE="$tmp/draft"
mkdir "$REMOTE"
cp "$dir/appcast.xml" "$dir/$dmg.sha256" "$REMOTE/"
echo truncated > "$REMOTE/$zip"
echo cafe > "$REMOTE.draft"
run fail 'reject a draft of another commit'
no_writes
echo deadbeef > "$REMOTE.draft"
MACOS_ONLY=true run fail 'never delete a draft for a macOS-only release'
no_writes
run ok 'replace an interrupted draft with this build'
diff -r "$dir" "$REMOTE"
[[ ! -e "$REMOTE.draft" ]]
grep -q 'release create v0.1.60 .*--discussion-category Announcements' "$LOG"

REMOTE="$tmp/legacy"
mkdir "$REMOTE"
cp "$dir/$dmg" "$dir/appcast.xml" "$REMOTE/"
mkdir "$tmp/desktop"
mv "$dir/"*-x86_64* "$tmp/desktop/"
MACOS_ONLY=true run ok 'repair only the DMG checksum on a macOS-only release'
cmp "$dir/$dmg.sha256" "$REMOTE/$dmg.sha256"
legacy_files=("$REMOTE"/*)
[[ ${#legacy_files[@]} == 3 ]]
REMOTE="$tmp/absent"
MACOS_ONLY=true run fail 'never create a macOS-only release'
no_writes

REMOTE="$tmp/rolling"
fixtures 0.1.61-nightly.20261222.1
mkdir "$REMOTE"
echo cafe > "$REMOTE.draft"
echo stale > "$REMOTE/stale"
run ok 'first nightly replaces an interrupted draft of an older commit'
[[ ! -e "$REMOTE/stale" ]]
grep -q 'release create nightly .*--prerelease --latest=false' "$LOG"
fixtures 0.1.61-nightly.20261222.2
run ok 'rolling nightly'
grep -q 'release upload nightly .*appcast.xml --clobber' "$LOG"
[[ $(grep -c -- --clobber "$LOG") == 1 ]]
run ok 'retry nightly without overwriting packages'
[[ $(grep -c 'release upload' "$LOG") == 1 ]]
for name in "$dmg" appcast.xml; do : > "$REMOTE/$name"; done
run ok 'retry nightly over the empty assets of a failed upload'
cmp "$dir/$dmg" "$REMOTE/$dmg"
cmp "$dir/appcast.xml" "$REMOTE/appcast.xml"
rm "$REMOTE/$deb.sha256"
run ok 'retry nightly after a missing checksum'
cmp "$dir/$deb.sha256" "$REMOTE/$deb.sha256"
rm "$REMOTE/$zip.sha256"
echo damaged > "$REMOTE/$zip"
run fail 'never write a checksum for a nightly package this build did not make'
no_writes
