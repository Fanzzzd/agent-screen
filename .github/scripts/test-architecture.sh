#!/usr/bin/env bash
# Self-tests for check-architecture.py on synthetic repositories.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
check="$here/check-architecture.py"
unset GITHUB_ACTIONS

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failed=0

expect() { # <name> <pass|fail> <cmd...>
  local name="$1" want="$2"
  shift 2
  local got=pass
  "$@" >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$want" ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: want $want, got $got"
    failed=1
  fi
}

pkg() { # <name> <dep>...
  local name="$1" deps="" sep=""
  shift
  for d in "$@"; do deps+="$sep{\"name\":\"$d\",\"kind\":null}"; sep=","; done
  printf '{"name":"%s","dependencies":[%s]}' "$name" "$deps"
}

metadata() { # <package json>...
  local IFS=,
  printf '{"packages":[%s]}' "$*" > "$tmp/meta.json"
}

good_crates() {
  metadata "$(pkg agent-screen-model futures-channel serde serde_json thiserror rustc-hash hex smol_str gpui_shared_string)" \
    "$(pkg agent-screen-store agent-screen-model)" \
    "$(pkg agent-screen-mcp agent-screen-model agent-screen-store tokio)" \
    "$(pkg agent-screen agent-screen-model gpui objc2)"
}

src="$tmp/apps/macos/src"
mkdir -p "$src/mac" "$src/ui" "$src/control"
printf 'use crate::model::X;\n// crate::ui::Comment is ignored\n' > "$src/mac/a.rs"
printf 'use crate::{mac, control::server};\n' > "$src/ui/b.rs"
: > "$tmp/r.txt"
run() { "$check" --root "$tmp" --ratchet "$tmp/r.txt" --metadata "$tmp/meta.json" "$@"; }

good_crates
expect "allowed crate and module edges pass; comments ignored" pass run

portal="$src/mac/viewer_input/portal"
mkdir -p "$portal/hid/replay"
printf 'CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaX);\n' > "$portal/hid.rs"
expect "Viewer routing cannot read the Quartz delta directly" fail run
printf 'use objc2_core_graphics::CGEventField::EventUnacceleratedPointerMovementY as dy;\n' > "$portal/hid.rs"
expect "Viewer routing cannot alias unaccelerated counts" fail run
printf 'unsafe { CGEventCopyIOHIDEvent(event) };\n' > "$portal/hid.rs"
expect "Viewer routing cannot decode HID twice" fail run
printf '// MouseEventDeltaX belongs to the motion adapter.\n' > "$portal/hid.rs"
printf 'let dx = F::MouseEventDeltaX;\n' > "$portal/motion.rs"
printf 'let flags = F::EventUnacceleratedPointerMovementX;\n' > "$portal/hid/replay/drag.rs"
expect "Viewer motion adapter and native replay can access pointer fields" pass run
for bypass in 'let input = PortalInput {};' 'let out = MotionDeltas::new(p);' 'read_motion(kind, cg, true);' 'entry_motion(cg);'; do
  printf '%s\n' "$bypass" > "$portal/hid/replay/drag.rs"
  expect "Viewer replay must use the native delivery path ($bypass)" fail run
done
printf 'replay.send(&event, 20, Some(35));\n' > "$portal/hid/replay/drag.rs"
expect "Viewer replay can submit a native event" pass run

for feature in core_device xctest wda; do
  cat > "$tmp/meta.json" <<JSON
{
  "workspace_members": ["app"],
  "packages": [
    {"id": "app", "name": "agent-screen", "dependencies": []},
    {"id": "device", "name": "idevice", "dependencies": []}
  ],
  "resolve": {"nodes": [{"id": "device", "features": ["$feature"]}]}
}
JSON
  want=fail
  if [[ "$feature" == core_device ]]; then want=pass; fi
  expect "resolved idevice feature $feature" "$want" run
done

metadata "$(pkg agent-screen-model agent-screen-store)"
expect "model depending on store fails" fail run
for bad in rusqlite tokio rustix async-fs smol libsqlite3-sys tracing objc \
  memmap2 libloading blocking futures futures-executor which winreg \
  getrandom num_cpus console anstyle-wincon \
  apple-cf apple-metal cgl raw-window-metal; do
  metadata "$(pkg agent-screen-model "$bad")"
  expect "model taking forbidden dep $bad fails" fail run
done
cat > "$tmp/meta.json" <<'JSON'
{
  "workspace_members": ["agent-screen-model#0.1.0"],
  "packages": [
    {"id": "agent-screen-model#0.1.0", "name": "agent-screen-model", "dependencies": [{"name": "innocent-wrapper", "kind": null}]},
    {"id": "innocent-wrapper#0.1.0", "name": "innocent-wrapper", "dependencies": [{"name": "libc", "kind": null}]},
    {"id": "libc#0.2.0", "name": "libc", "dependencies": []}
  ],
  "resolve": {
    "nodes": [
      {"id": "agent-screen-model#0.1.0", "deps": [{"pkg": "innocent-wrapper#0.1.0", "dep_kinds": [{"kind": null}]}]},
      {"id": "innocent-wrapper#0.1.0", "deps": [{"pkg": "libc#0.2.0", "dep_kinds": [{"kind": null}]}]},
      {"id": "libc#0.2.0", "deps": []}
    ]
  }
}
JSON
expect "model pulling libc transitively through an unlisted crate fails" fail run
cat > "$tmp/meta.json" <<'JSON'
{
  "workspace_members": ["agent-screen-model#0.1.0"],
  "packages": [
    {"id": "agent-screen-model#0.1.0", "name": "agent-screen-model", "dependencies": [{"name": "proptest", "kind": "dev"}]},
    {"id": "proptest#1.0.0", "name": "proptest", "dependencies": [{"name": "libc", "kind": null}]},
    {"id": "libc#0.2.0", "name": "libc", "dependencies": []}
  ],
  "resolve": {
    "nodes": [
      {"id": "agent-screen-model#0.1.0", "deps": [{"pkg": "proptest#1.0.0", "dep_kinds": [{"kind": "dev"}]}]},
      {"id": "proptest#1.0.0", "deps": [{"pkg": "libc#0.2.0", "dep_kinds": [{"kind": null}]}]},
      {"id": "libc#0.2.0", "deps": []}
    ]
  }
}
JSON
expect "model dev-dependency pulling libc transitively still passes" pass run
cat > "$tmp/meta.json" <<'JSON'
{
  "workspace_members": ["agent-screen-model#0.1.0"],
  "packages": [
    {"id": "agent-screen-model#0.0.1-external", "name": "agent-screen-model", "dependencies": []},
    {"id": "agent-screen-model#0.1.0", "name": "agent-screen-model", "dependencies": [{"name": "innocent-wrapper", "kind": null}]},
    {"id": "innocent-wrapper#0.1.0", "name": "innocent-wrapper", "dependencies": [{"name": "libc", "kind": null}]},
    {"id": "libc#0.2.0", "name": "libc", "dependencies": []}
  ],
  "resolve": {
    "nodes": [
      {"id": "agent-screen-model#0.0.1-external", "deps": []},
      {"id": "agent-screen-model#0.1.0", "deps": [{"pkg": "innocent-wrapper#0.1.0", "dep_kinds": [{"kind": null}]}]},
      {"id": "innocent-wrapper#0.1.0", "deps": [{"pkg": "libc#0.2.0", "dep_kinds": [{"kind": null}]}]},
      {"id": "libc#0.2.0", "deps": []}
    ]
  }
}
JSON
expect "external package with same name cannot shadow workspace model in transitive check" fail run
for mac in objc2-app-kit objc apple-cf apple-metal cgl raw-window-metal gpui_renderer_metal gpui_platform_macos; do
  metadata "$(pkg agent-screen-store agent-screen-model "$mac")"
  expect "store depending on macOS binding $mac fails" fail run
done
metadata "$(pkg agent-screen-linux agent-screen-model agent-screen-store agent-screen-mcp agent-screen-ui)"
expect "linux crate depending on portable workspace crates and ui passes" pass run
metadata "$(pkg agent-screen-linux agent-screen-colorsync)"
expect "linux crate depending on macOS colorsync fails" fail run
metadata "$(pkg agent-screen-ui agent-screen-model gpui)"
expect "ui crate depending on model and gpui passes" pass run
for os_dep in objc2-app-kit windows-sys wayland-client gpui_platform_macos; do
  metadata "$(pkg agent-screen-ui agent-screen-model "$os_dep")"
  expect "ui crate depending on OS crate $os_dep fails" fail run
done
metadata "$(pkg agent-screen-new)"
expect "a workspace crate without a rule fails" fail run
good_crates

printf 'use crate::{model, ui::kit};\n' > "$src/mac/c.rs"
expect "mac naming ui inside a group import fails" fail run
expect "--bootstrap records it" pass run --bootstrap
grep -q '^1 mac->ui apps/macos/src/mac/c.rs$' "$tmp/r.txt" || { echo "FAIL bootstrap wrote $(cat "$tmp/r.txt")"; failed=1; }

printf 'fn f() { crate::ui::show(); crate::core::get(); }\n' > "$src/mac/c.rs"
expect "a second forbidden edge in a ratcheted file fails" fail run

printf 'use crate::model;\n' > "$src/mac/c.rs"
expect "a removed reference fails until tightened" fail run
expect "--tighten drops it" pass run --tighten

printf '1 mac->ui apps/macos/src/mac/c.rs\n' > "$tmp/base.txt"
printf '1 mac->ui apps/macos/src/mac/c.rs\n1 mac->ui apps/macos/src/mac/d.rs\n' > "$tmp/r.txt"
expect "adding an entry against the base fails" fail run --base-ratchet "$tmp/base.txt"

: > "$tmp/r.txt"
mkdir -p "$src/control/agent" "$src/control/debug"
printf 'fn d() { crate::ui::shell::current(); }\n' > "$src/control/debug/surfaces.rs"
printf 'fn v() { crate::ui::shell::current(); }\n' > "$src/control/debug_visual.rs"
expect "control/debug test harness may reach ui" pass run

printf 'fn a() { crate::ui::shell::current(); }\n' > "$src/control/agent/mod.rs"
expect "production control/agent naming ui fails" fail run

# apps/linux unidirectional layering checks.
rm -f "$src/control/agent/mod.rs"
linux_src="$tmp/apps/linux/src"
mkdir -p "$linux_src/linux" "$linux_src/core" "$linux_src/control"
printf 'use crate::linux::compositor;\n' > "$linux_src/core/mod.rs"
printf 'use crate::core::Core;\n' > "$linux_src/control/mod.rs"
expect "linux core->linux and control->core pass" pass run
printf 'use crate::core::Core;\n' > "$linux_src/linux/bad.rs"
expect "linux bridge reaching up to core fails" fail run
rm -f "$linux_src/linux/bad.rs"
printf 'use crate::control::server;\n' > "$linux_src/core/bad.rs"
expect "linux core reaching up to control fails" fail run
rm -f "$linux_src/core/bad.rs"

# Model no_std facade structural checks.
model_src="$tmp/crates/model/src"
mkdir -p "$model_src"
printf '#![cfg_attr(not(test), no_std)]\nmod host;\n' > "$model_src/lib.rs"
printf 'extern crate std;\n' > "$model_src/host.rs"
expect "model with no_std and private host.rs facade passes" pass run

printf 'mod host;\n' > "$model_src/lib.rs"
expect "model missing no_std attribute fails" fail run

printf '#![cfg_attr(not(test), no_std)]\nmod host;\n' > "$model_src/lib.rs"
printf 'pub extern crate std;\n' > "$model_src/host.rs"
expect "model host.rs with pub extern crate std fails" fail run

printf 'extern crate std;\npub(crate) use std::time::Instant;\n' > "$model_src/host.rs"
expect "model host.rs with allowlisted std re-export passes" pass run

printf 'extern crate std;\npub(crate) use std::fs::File;\n' > "$model_src/host.rs"
expect "model host.rs with disallowed std::fs::File fails" fail run

printf 'extern crate std;\npub(crate) fn leak() { let _ = std::fs::read("/"); }\n' > "$model_src/host.rs"
expect "model host.rs with function body fails" fail run

printf 'extern crate std;\n' > "$model_src/host.rs"
printf 'extern crate std;\n' > "$model_src/leak.rs"
expect "model extern crate std outside host.rs fails" fail run

# Windows app internal layering checks.
rm -f "$model_src/leak.rs"
win_src="$tmp/apps/windows/src"
mkdir -p "$win_src/win" "$win_src/core" "$win_src/control"
printf 'use crate::win::sudovda;\n' > "$win_src/core/mod.rs"
expect "windows core referencing win passes" pass run

printf 'use crate::core::WindowsCore;\n' > "$win_src/win/leak.rs"
expect "windows win referencing core fails" fail run
rm -f "$win_src/win/leak.rs"

printf 'use crate::control::server;\n' > "$win_src/core/leak.rs"
expect "windows core referencing control fails" fail run
rm -f "$win_src/core/leak.rs"

printf 'use crate::ui::WindowsUiState;\n' > "$win_src/core/leak_ui.rs"
expect "windows core referencing ui fails" fail run
rm -f "$win_src/core/leak_ui.rs"

printf 'use crate::ui::WindowsUiState;\n' > "$win_src/control/leak_ui.rs"
expect "windows control referencing ui fails" fail run
rm -f "$win_src/control/leak_ui.rs"

mkdir -p "$win_src/ui"
printf 'use crate::cli;\n' > "$win_src/ui/leak_cli.rs"
expect "windows ui referencing cli fails" fail run
rm -f "$win_src/ui/leak_cli.rs"

exit "$failed"
