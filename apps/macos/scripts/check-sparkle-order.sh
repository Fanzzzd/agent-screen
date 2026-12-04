#!/usr/bin/env bash
# Checks that Sparkle ranks versions in the order given, each below the
# next, with Sparkle's own SUStandardVersionComparator: the comparison an
# installed app makes against the feed (ADR 0012). The Nightly workflow
# runs it on the version it is about to publish, between the release
# before it and the release it leads to.
#
# Usage: scripts/check-sparkle-order.sh <lower> <higher> [<higher> ...]
#
# Sparkle 2 ignores everything from a '-' on, so the feed and
# CFBundleVersion carry a nightly's version with dots
# (agent_screen_model::update::sparkle_version).
set -euo pipefail

if (($# < 2)); then
  echo "usage: $0 <lower> <higher> [<higher> ...]" >&2
  exit 2
fi
cd "$(dirname "$0")/.."
framework="${SPARKLE_FRAMEWORK:-$(scripts/sparkle.sh)/Sparkle.framework}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cat >"$work/order.swift" <<'SWIFT'
import Foundation
let args = CommandLine.arguments
guard let bundle = Bundle(path: args[1]), bundle.load(),
      let type = NSClassFromString("SUStandardVersionComparator") as? NSObject.Type else {
  FileHandle.standardError.write("cannot load SUStandardVersionComparator from \(args[1])\n".data(using: .utf8)!)
  exit(2)
}
let comparator = type.init()
let selector = NSSelectorFromString("compareVersion:toVersion:")
typealias Compare = @convention(c) (AnyObject, Selector, NSString, NSString) -> Int
let compare = unsafeBitCast(comparator.method(for: selector), to: Compare.self)
var failed = false
let versions = Array(args.dropFirst(2))
for (lower, higher) in zip(versions, versions.dropFirst()) {
  let order = compare(comparator, selector, lower as NSString, higher as NSString)
  if order == -1 {
    print("ok \(lower) < \(higher)")
  } else {
    print("FAIL \(lower) < \(higher): Sparkle says \(order == 0 ? "equal" : "greater")")
    failed = true
  }
}
exit(failed ? 1 : 0)
SWIFT
swiftc -O "$work/order.swift" -o "$work/order" 2>/dev/null
"$work/order" "$framework" "$@"
