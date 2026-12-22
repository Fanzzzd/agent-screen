#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
if [[ -f "$here/agent-screen.desktop" ]]; then
  binary=${1:-"$here/agent-screen-linux"}
  icon="$here/agent-screen.png"
  desktop="$here/agent-screen.desktop"
else
  root=$(cd "$here/../../.." && pwd)
  binary=${1:-"${CARGO_TARGET_DIR:-$root/target}/release/agent-screen-linux"}
  icon="$root/crates/ui/assets/app-icon.png"
  desktop="$root/apps/linux/resources/agent-screen.desktop"
fi
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
dest="$HOME/.local/bin/agent-screen-linux"

command -v python3 >/dev/null
install -Dm755 "$binary" "$dest"
install -Dm644 "$icon" "$data/icons/hicolor/256x256/apps/agent-screen.png"
entry="$data/applications/agent-screen.desktop"
install -Dm644 "$desktop" "$entry"

# Desktop launchers may omit ~/.local/bin from PATH. Exec has its own escaping rules.
python3 - "$entry" "$dest" <<'PY'
from pathlib import Path
import sys

entry = Path(sys.argv[1])
path = sys.argv[2].replace('%', '%%')
for char in ('\\', '"', '`', '$'):
    path = path.replace(char, '\\' + char)
path = path.replace('\\', '\\\\')
entry.write_text(entry.read_text().replace('Exec=agent-screen-linux ', f'Exec="{path}" '))
PY
