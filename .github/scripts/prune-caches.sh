#!/usr/bin/env bash
# Deletes Actions caches nothing restores any more, so the repository stays
# under GitHub's 10 GB and main's caches aren't evicted:
#   - rust-cache's older keys on main. A key is <name>-<toolchain and
#     environment hash>-<Cargo.lock hash>. A miss falls back to the newest
#     key with everything before the last hash the same, so the older ones
#     are spare. GitHub evicts a retired toolchain's, the least used, itself.
#   - a pull request's cache main keeps a copy of, which it would restore.
# Every other cache is kept. Prints each cache with its verdict first.
#
# Usage: prune-caches.sh
# Env: GH_TOKEN, GITHUB_REPOSITORY; DRY_RUN=1 deletes nothing
set -euo pipefail

repo="${GITHUB_REPOSITORY:?}"
list="$(gh api --paginate "repos/$repo/actions/caches?per_page=100" | jq -s '[.[].actions_caches[]]')"
verdicts="$(jq -r '
  def name: sub("-[0-9a-f]{8}$"; "");
  (map(select(.ref == "refs/heads/main"))) as $main
  | ($main | map(select(.key | startswith("v0-rust-"))) | group_by([(.key | name), .version])
      | map(max_by(.created_at).id)) as $newest
  | ($main | map(select((.key | startswith("v0-rust-") | not) or (.id | IN($newest[]))) | [.key, .version])) as $kept
  | .[]
  | (if .ref == "refs/heads/main" and (.key | startswith("v0-rust-")) and (.id | IN($newest[]) | not) then "old"
     elif (.ref | startswith("refs/pull/")) and ([.key, .version] | IN($kept[])) then "duplicate"
     else "keep" end) as $verdict
  | [$verdict, .id, (.size_in_bytes / 1e6 | floor), .ref, .key] | @tsv' <<<"$list")"

kept=0
while IFS=$'\t' read -r verdict id mb ref key; do
  [[ -z "$verdict" ]] && continue
  echo "$verdict: $key ($mb MB, $ref, $id)"
  if [[ "$verdict" == keep ]]; then
    kept=$((kept + mb))
  elif [[ "${DRY_RUN:-0}" != 1 ]]; then
    # Another run may have deleted it already.
    gh api -X DELETE "repos/$repo/actions/caches/$id" >/dev/null || echo "::warning::could not delete cache $id"
  fi
done <<<"$verdicts"
echo "Kept $kept MB."
if ((kept > 9500)); then
  echo "::warning::The caches worth keeping hold $kept MB; GitHub evicts past 10 GB."
fi
