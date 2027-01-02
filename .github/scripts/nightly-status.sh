#!/usr/bin/env bash
# The commit status a nightly run leaves on main, from its jobs' results:
#
#   nightly-status.sh <decide> <build-macos> <build-windows> <build-linux> \
#     <starts-on-macos-15> <publish> <published>
#
# prints success, failure, or none for a run that built but found that
# another nightly had published first. <published> is the publish job's
# output, "true" once the release holds this build.
set -euo pipefail

results=("${@:1:6}")
published="${7:-}"
for result in "${results[@]}"; do
  if [[ "$result" != success ]]; then
    echo failure
    exit 0
  fi
done
if [[ "$published" == true ]]; then echo success; else echo none; fi
