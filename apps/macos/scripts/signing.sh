#!/usr/bin/env bash

# The 0 or 1 in the variable named $1, or $2 when it is unset or empty.
flag() {
  local value="${!1:-$2}"
  case "$value" in
    0|1) echo "$value" ;;
    *) echo "error: $1 must be 0 or 1, not '$value'" >&2; return 1 ;;
  esac
}

installed_app() {
  local dir
  dir="$(cd "${AGENTSCREEN_INSTALL_DIR:-/Applications}" && pwd -P)" || return 1
  case "${1:-}" in
    debug) echo "$dir/Agent Screen Dev.app" ;;
    release) echo "$dir/Agent Screen.app" ;;
    *) echo "error: expected debug or release, got '${1:-}'" >&2; return 2 ;;
  esac
}

signing_identity() (
  local target="${1:?installed app path}"
  local config="${2:-}"
  if [[ -z "$config" ]]; then
    if [[ "${target##*/}" == "Agent Screen.app" ]]; then
      config=release
    else
      config=debug
    fi
  fi

  if [[ -n "${AGENTSCREEN_SIGN_IDENTITY:-}" ]]; then
    echo "$AGENTSCREEN_SIGN_IDENTITY"
    return
  fi

  identities="$(security find-identity -v -p codesigning)" || return 1
  if [[ -e "$target" || -L "$target" ]]; then
    # Renewed certificates can share a name. codesign accepts the leaf
    # fingerprint printed by security find-identity.
    certs="$(mktemp -d)" || return 1
    trap 'rm -rf "$certs"' EXIT
    if codesign -d --extract-certificates="$certs/cert" "$target" 2>/dev/null && [[ -s "$certs/cert0" ]]; then
      leaf="$(shasum -a 1 < "$certs/cert0")" || return 1
      identity="$(awk -v hash="${leaf%% *}" 'tolower($2) == hash { print $2; exit }' <<<"$identities")"
      if [[ -n "$identity" ]]; then
        echo "$identity"
        return
      fi
    fi
    echo "error: no matching signing identity for $target. Restore its certificate and private key or set AGENTSCREEN_SIGN_IDENTITY to a compatible identity." >&2
    return 1
  fi

  if [[ "$config" == release ]]; then
    search_order=("Developer ID Application" "Apple Development")
  else
    search_order=("Apple Development" "Developer ID Application")
  fi
  for kind in "${search_order[@]}"; do
    identity="$(awk -F'"' -v kind="$kind" 'index($2, kind) == 1 { print $2; exit }' <<<"$identities")"
    if [[ -n "$identity" ]]; then
      echo "$identity"
      return
    fi
  done
  echo -
)
