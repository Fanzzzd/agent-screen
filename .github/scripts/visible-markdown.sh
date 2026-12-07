#!/usr/bin/env bash
# Prints the Markdown on stdin as GitHub shows it to a reader: fenced code
# blocks and HTML comments become blank lines, so a table or a checkbox
# inside one doesn't count. Fences follow GFM: up to 3 spaces, then 3 or
# more backticks or tildes, closed only by the same character at least as
# many times with nothing but spaces after. Comments are cut only outside
# fences, and an unclosed <!-- hides the rest, as GitHub renders it.
# Usage: visible-markdown.sh < body.md
set -euo pipefail

tr -d '\r' | awk '
function lead(s, c,   n) {
  n = 0
  while (n < length(s) && substr(s, n + 1, 1) == c) n++
  return n
}
function uncomment(s,   out, i, j) {
  out = ""
  while ((i = index(s, "<!--")) > 0) {
    out = out substr(s, 1, i - 1)
    s = substr(s, i + 4)
    j = index(s, "-->")
    if (j == 0) { comment = 1; return out }
    s = substr(s, j + 3)
  }
  return out s
}
{
  line = $0
  if (comment) {
    j = index(line, "-->")
    if (j == 0) { print ""; next }
    comment = 0
    print uncomment(substr(line, j + 3))
    next
  }
  spaces = lead(line, " ")
  rest = substr(line, spaces + 1)
  if (fence != "") {
    n = lead(rest, fence)
    if (spaces <= 3 && n >= fencelen && substr(rest, n + 1) ~ /^[ \t]*$/) fence = ""
    print ""
    next
  }
  c = substr(rest, 1, 1)
  if (spaces <= 3 && (c == "`" || c == "~")) {
    n = lead(rest, c)
    if (n >= 3 && !(c == "`" && index(substr(rest, n + 1), "`") > 0)) {
      fence = c
      fencelen = n
      print ""
      next
    }
  }
  print uncomment(line)
}'
