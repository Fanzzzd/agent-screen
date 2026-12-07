#!/usr/bin/env bash
# Prints the Markdown on stdin as GitHub shows it to a reader: code blocks
# and HTML comments become blank lines, so a table or a checkbox inside
# one doesn't count.
# - Fences follow GFM: up to 3 spaces, then 3 or more backticks or tildes,
#   closed only by the same character at least as many times with nothing
#   but spaces after.
# - An indented code block starts with 4 spaces or a tab after a blank
#   line outside a list, or 4 columns past the item's content inside one
#   (a less indented line continues the item), and runs until a line
#   that isn't indented and isn't blank.
# - Comments are cut only outside code, a <!-- inside an inline code span
#   opens none, and an unclosed <!-- hides the rest, as GitHub renders it.
# Usage: visible-markdown.sh < body.md
set -euo pipefail

tr -d '\r' | awk '
BEGIN { blank = 1 }
function lead(s, c,   n) {
  n = 0
  while (n < length(s) && substr(s, n + 1, 1) == c) n++
  return n
}
# Cuts comments from s, leaving inline code spans as they are.
function uncomment(s,   out, i, c, n, rest, k) {
  out = ""
  i = 1
  while (i <= length(s)) {
    c = substr(s, i, 1)
    if (c == "`") {
      n = lead(substr(s, i), "`")
      rest = substr(s, i + n)
      k = closer(rest, n)
      if (k > 0) {
        out = out substr(s, i, n + k - 1 + n)
        i += n + k - 1 + n
      } else {
        out = out substr(s, i, n)
        i += n
      }
      continue
    }
    if (substr(s, i, 4) == "<!--") {
      rest = substr(s, i + 4)
      k = index(rest, "-->")
      if (k == 0) { comment = 1; return out }
      i += 4 + k + 2
      continue
    }
    out = out c
    i++
  }
  return out
}
# Position in s of a run of exactly n backticks, or 0.
function closer(s, n,   i, m) {
  i = 1
  while (i <= length(s)) {
    if (substr(s, i, 1) == "`") {
      m = lead(substr(s, i), "`")
      if (m == n) return i
      i += m
    } else i++
  }
  return 0
}
{
  line = $0
  if (comment) {
    j = index(line, "-->")
    if (j == 0) { print ""; next }
    comment = 0
    print uncomment(substr(line, j + 3))
    blank = 0
    next
  }
  spaces = lead(line, " ")
  rest = substr(line, spaces + 1)
  if (fence != "") {
    n = lead(rest, fence)
    if (spaces <= 3 && n >= fencelen && substr(rest, n + 1) ~ /^[ \t]*$/) { fence = ""; blank = 1 }
    print ""
    next
  }
  isblank = line ~ /^[ \t]*$/
  # No {m,n} intervals: the mawk on Ubuntu rejects them.
  indented = line ~ /^(    |\t| \t|  \t|   \t)/
  # Leading width, a tab counting to the next multiple of 4.
  w = 0
  for (k = 1; k <= length(line); k++) {
    ch = substr(line, k, 1)
    if (ch == " ") w++
    else if (ch == "\t") w += 4 - w % 4
    else break
  }
  if (!isblank && ((code && w >= codecol) || (blank && (!inlist ? indented : w >= cindent + 4)))) {
    if (!code) codecol = inlist ? cindent + 4 : 4
    code = 1
    print ""
    next
  }
  if (isblank) { blank = 1; print ""; next }
  # A list goes on through lazy and indented lines, and ends at a line
  # after a blank one that is neither indented nor a new item.
  item = rest ~ /^([-*+]|[0-9]+[.)])$/ || rest ~ /^([-*+]|[0-9]+[.)])[ \t]/
  if (!indented) inlist = item || (inlist && !blank)
  # The content of an item starts after its marker and 1 to 4 spaces; with
  # none or more than 4, it starts 1 space after the marker.
  if (item) {
    match(rest, /^([-*+]|[0-9]+[.)])/)
    m = RLENGTH
    sp = lead(substr(rest, m + 1), " ")
    if (sp < 1 || sp > 4 || sp == length(rest) - m) sp = 1
    cindent = w + m + sp
  }
  code = 0
  blank = 0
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
