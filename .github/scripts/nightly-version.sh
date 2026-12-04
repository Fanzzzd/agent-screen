#!/usr/bin/env bash
# Prints a Nightly build's version (ADR 0012): the next patch of the
# crate's X.Y.Z, the UTC date and the workflow's run number, as
# X.Y.(Z+1)-nightly.YYYYMMDD.N. The same rule as
# agent_screen_model::update::nightly_version, which tests it.
#
# Usage: .github/scripts/nightly-version.sh <X.Y.Z> <YYYYMMDD> <run number>
#
# With --sparkle it prints the version Sparkle compares, CFBundleVersion
# and the feed's sparkle:version: the same with ".nightly." for
# "-nightly.", since Sparkle 2 ignores everything from a '-' on.
set -euo pipefail

sparkle=0
if [[ "${1:-}" == --sparkle ]]; then
  sparkle=1
  shift
fi
if (($# != 3)); then
  echo "usage: $0 [--sparkle] <X.Y.Z> <YYYYMMDD> <run number>" >&2
  exit 2
fi
current="$1" date="$2" run="$3"

if [[ ! "$current" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
  echo "error: '$current' is not X.Y.Z" >&2
  exit 1
fi
major="${BASH_REMATCH[1]}" minor="${BASH_REMATCH[2]}" patch="${BASH_REMATCH[3]}"
if [[ ! "$date" =~ ^[0-9]{4}(0[1-9]|1[0-2])(0[1-9]|[12][0-9]|3[01])$ ]]; then
  echo "error: '$date' is not a YYYYMMDD date" >&2
  exit 1
fi
if [[ ! "$run" =~ ^[1-9][0-9]*$ ]]; then
  echo "error: '$run' is not a run number from 1" >&2
  exit 1
fi

separator=-
((sparkle)) && separator=.
echo "$major.$minor.$((patch + 1))${separator}nightly.$date.$run"
