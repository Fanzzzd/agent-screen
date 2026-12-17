#!/usr/bin/env bash
# Checks .github/labels.json for schema and uniqueness, checks that every
# issue form only references allowed labels, valid Issue Types, and at most
# one triage state label, and optionally compares the manifest against a
# repository's live GitHub labels.
#
# Usage:
#   check-labels.sh
#   check-labels.sh --live owner/repo
#   check-labels.sh --labels-file path --templates-dir dir [--live-json file]
set -euo pipefail

labels_file=".github/labels.json"
templates_dir=".github/ISSUE_TEMPLATE"
live_repo=""
live_json=""

while (($# > 0)); do
  case "$1" in
    --labels-file)
      [[ $# -ge 2 ]] || { echo "Missing value for --labels-file" >&2; exit 2; }
      labels_file="$2"
      shift 2
      ;;
    --templates-dir)
      [[ $# -ge 2 ]] || { echo "Missing value for --templates-dir" >&2; exit 2; }
      templates_dir="$2"
      shift 2
      ;;
    --live)
      [[ $# -ge 2 ]] || { echo "Missing value for --live" >&2; exit 2; }
      live_repo="$2"
      shift 2
      ;;
    --live-json)
      [[ $# -ge 2 ]] || { echo "Missing value for --live-json" >&2; exit 2; }
      live_json="$2"
      shift 2
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if [[ -n "$live_repo" && -n "$live_json" ]]; then
  echo "Pass at most one of --live and --live-json." >&2
  exit 2
fi

if [[ ! -f "$labels_file" ]]; then
  echo "Label manifest not found: $labels_file" >&2
  exit 1
fi

errors=0

if ! manifest_errors="$(jq -rs '
  if length != 1 then
    "manifest must contain exactly one JSON array"
  else
    .[0] |
    if type != "array" then
      "manifest root must be a JSON array"
    elif length == 0 then
      "manifest must list at least one label"
    else
      (
        to_entries[] |
        .key as $i | .value as $v |
        if ($v | type) != "object" then
          "entry \($i) must be an object"
        else
          (if (($v | keys | sort) != ["color", "description", "name"]) then
            "entry \($i) must have exactly keys name, color, description"
          else empty end),
          (if ($v.name | type) != "string" or ($v.name | length) == 0 or ($v.name | test("^\\s|\\s$")) then
            "entry \($i) name must be a non-empty trimmed string"
          else empty end),
          (if ($v.description | type) != "string" or ($v.description | length) == 0 or ($v.description | length) > 100 then
            "entry \($i) (\($v.name // "?")) description must be 1 to 100 characters"
          else empty end),
          (if ($v.color | type) != "string" or ($v.color | test("^[0-9a-f]{6}$") | not) then
            "entry \($i) (\($v.name // "?")) color must be 6 lowercase hex digits"
          else empty end)
        end
      ),
      (
        map(select(type == "object" and (.name | type) == "string") | .name)
        | group_by(ascii_downcase)[]
        | select(length > 1)
        | "duplicate label name (case-insensitive): \(join(", "))"
      )
    end
  end
' "$labels_file" 2>&1)"; then
  echo "Invalid JSON in $labels_file: $manifest_errors" >&2
  exit 1
fi

if [[ -n "$manifest_errors" ]]; then
  while IFS= read -r line; do
    echo "Manifest error ($labels_file): $line" >&2
  done <<< "$manifest_errors"
  exit 1
fi

# Parse an issue form YAML file with Ruby's YAML parser so quoted keys,
# comments, comma-separated label strings, and block/flow arrays work.
parse_issue_form() {
  ruby -ryaml -rjson -e '
    path = ARGV[0]
    begin
      doc = YAML.safe_load(File.read(path), aliases: true)
    rescue StandardError => e
      warn "Template error (#{path}): invalid YAML: #{e.message}"
      exit 1
    end
    unless doc.is_a?(Hash)
      warn "Template error (#{path}): YAML root must be a mapping"
      exit 1
    end

    issue_type = doc["type"]
    if !issue_type.nil? && !issue_type.is_a?(String)
      warn "Template error (#{path}): type must be a string"
      exit 1
    end

    raw_labels = doc["labels"]
    labels =
      case raw_labels
      when nil
        []
      when String
        raw_labels.split(",").map(&:strip).reject(&:empty?)
      when Array
        unless raw_labels.all? { |x| x.is_a?(String) && !x.strip.empty? }
          warn "Template error (#{path}): labels entries must be non-empty strings"
          exit 1
        end
        raw_labels.map(&:strip)
      else
        warn "Template error (#{path}): labels must be a string or array"
        exit 1
      end

    puts JSON.generate({ "type" => issue_type, "labels" => labels })
  ' "$1"
}

if [[ -d "$templates_dir" ]]; then
  shopt -s nullglob
  for form in "$templates_dir"/*.yml "$templates_dir"/*.yaml; do
    base="$(basename "$form")"
    [[ "$base" == "config.yml" || "$base" == "config.yaml" ]] && continue

    if ! parsed="$(parse_issue_form "$form")"; then
      errors=1
      continue
    fi

    form_errors="$(jq -r --arg form "$form" --slurpfile manifest "$labels_file" '
      ($manifest[0] | map(.name)) as $allowed |
      ["needs-triage", "needs-info", "ready-for-agent"] as $triage |
      .type as $issue_type |
      (
        if $issue_type != null and (["Bug", "Feature", "Task"] | index($issue_type) == null) then
          "Template error (\($form)): unknown Issue Type '\''\($issue_type)'\'' (expected Bug, Feature, or Task)"
        else empty end
      ),
      (
        .labels[] |
        select(. as $l | $allowed | index($l) == null) |
        "Template error (\($form)): label '\''\(.)'\'' is not listed in .github/labels.json"
      ),
      (
        ([.labels[] | select(. as $l | $triage | index($l) != null)] | unique) as $active |
        if ($active | length) > 1 then
          "Template error (\($form)): conflicting mutually exclusive triage labels: \($active | join(", "))"
        else empty end
      )
    ' <<< "$parsed")"

    if [[ -n "$form_errors" ]]; then
      echo "$form_errors" >&2
      errors=1
    fi
  done
  shopt -u nullglob
fi

if ((errors != 0)); then
  exit 1
fi

if [[ -z "$live_repo" && -z "$live_json" ]]; then
  count="$(jq 'length' "$labels_file")"
  echo "Labels manifest OK ($count allowed labels; templates verified)."
  exit 0
fi

tmp_live=""
if [[ -n "$live_repo" ]]; then
  tmp_live="$(mktemp)"
  trap 'rm -f "$tmp_live"' EXIT
  gh api --paginate "repos/${live_repo}/labels?per_page=100" | jq -s 'add // []' > "$tmp_live"
  live_source="$tmp_live"
else
  live_source="$live_json"
fi

if ! jq -es 'length == 1 and (.[0] | type == "array")' "$live_source" >/dev/null 2>&1; then
  echo "Expected one JSON array of live GitHub labels." >&2
  exit 1
fi

drift="$(jq -r --slurpfile manifest "$labels_file" '
  ($manifest[0] | map({key: (.name | ascii_downcase), value: .}) | from_entries) as $want |
  (map({
    key: (.name | ascii_downcase),
    value: {
      name: .name,
      color: ((.color // "") | ascii_downcase),
      description: (.description // "")
    }
  }) | from_entries) as $have |

  (
    ($have | keys_unsorted) - ($want | keys_unsorted) | sort[] |
    "EXTRA: \"\($have[.].name)\" exists on GitHub but is not in .github/labels.json"
  ),
  (
    ($want | keys_unsorted) - ($have | keys_unsorted) | sort[] |
    "MISSING: \"\($want[.].name)\" is in .github/labels.json but missing on GitHub"
  ),
  (
    ($want | keys_unsorted)[] | select($have[.] != null) |
    . as $k |
    $want[$k] as $w | $have[$k] as $h |
    (
      if $w.name != $h.name then
        "DRIFT (name): GitHub has \"\($h.name)\", manifest wants \"\($w.name)\""
      else empty end
    ),
    (
      if $w.color != $h.color then
        "DRIFT (color): \"\($w.name)\" has #\($h.color), manifest wants #\($w.color)"
      else empty end
    ),
    (
      if $w.description != $h.description then
        "DRIFT (description): \"\($w.name)\" has \"\($h.description)\", manifest wants \"\($w.description)\""
      else empty end
    )
  )
' "$live_source")"

if [[ -n "$drift" ]]; then
  echo "GitHub label drift detected:" >&2
  echo "$drift" >&2
  exit 1
fi

count="$(jq 'length' "$labels_file")"
echo "GitHub labels match $labels_file ($count labels)."
