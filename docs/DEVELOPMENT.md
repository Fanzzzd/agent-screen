# Developing Agent Screen

## Layout

```
apps/macos/        the app: GPUI UI, control socket and the MCP hosts, `AgentScreen mcp`
apps/website/      agentscreen.app, a Cloudflare Worker with static assets
crates/mcp/        the pipe (`AgentScreen mcp`) and the MCP host with the tools (rmcp), built into the app binary (ADR 0021)
                   and `install/`, the client registry behind `mcp status | install | uninstall` and Settings' Connect
crates/model/      domain rules with no OS calls: displays, windows, key chords
crates/colorsync/  the root helper that keeps ColorSync's display registry short (ADR 0009)
tests/e2e/         MCP scripts, user-side e2e tests and the README demo recorder
vendor/            Zed's gpui_apple, patched
docs/              ADRs, the AGENTS.md convention, Linux and Windows feasibility notes
skills/            the agent-screen skill, docs/agents/AGENTS.md with frontmatter
.claude-plugin/    the Claude Code marketplace that serves the skill as a plugin
```

The root holds the Cargo workspace (`target/` builds there) and a pnpm workspace run by Turborepo:

```sh
pnpm install
pnpm check                  # what CI runs: cargo fmt, clippy and tests
pnpm dev --filter website   # wrangler dev
pnpm run deploy --filter website
```

The promo video and the website films are made in a private repo.

Agent Screen started as a Swift app; the Rust app replaced it ([ADR 0005](adr/0005-rust-app-and-mcp.md)), and the Swift code lives on in the history.

## Build

```sh
apps/macos/scripts/bundle.sh [release]   # build target/Agent Screen Dev.app (release: Agent Screen.app)
apps/macos/scripts/release.sh            # the DMG and Homebrew cask for a release
```

A debug bundle is a separate app, "Agent Screen Dev" (`app.agentscreen.AgentScreen.dev`), so it runs beside an installed Agent Screen without touching it: its own privacy grants, its own control socket (instance `dev` unless `AGENTSCREEN_INSTANCE` says otherwise), and its own agent registration (`agent-screen-dev`). Its menu bar icon is purple.

The Rust toolchain is pinned in `rust-toolchain.toml`. The bundle script signs with your first Apple Development identity. macOS ties the Screen Recording and Accessibility grants to that signature, so the grants survive rebuilds. An ad-hoc signature would lose them every build.

Development switches for the Rust app:

- `AGENTSCREEN_DEBUG=1` enables the debug control methods in a release build, for measuring.
- `AGENTSCREEN_APPEARANCE=light` or `dark` forces the app's appearance in debug builds, for screenshots.
- `AGENTSCREEN_TEST_PARK_REFUSED=1`, only in a debug build with `AGENTSCREEN_INSTANCE=e2e`, refuses parking verification after applying the real configuration. `parksafe` uses it to test failed creation without deliberately leaving a display beside the user's. Release builds ignore it.
- `AGENTSCREEN_GITHUB_API=<url>` and `AGENTSCREEN_REPORT_OPENS=<file>`, only in a debug build with `AGENTSCREEN_INSTANCE=e2e`: `report_issue` reads GitHub's issues and releases from that URL instead of api.github.com, and Open on GitHub on the Bug Report Card appends the form's URL to that file instead of opening a browser. `reportissue` uses them. Release builds ignore them.
- `AGENTSCREEN_TEST_LANDED_ON_USER=1`, only in a debug build with `AGENTSCREEN_INSTANCE=e2e`, reports every new display as landed on the user's screen, as a display macOS mirrors with the main display does, and skips unmirroring, as if it failed. `mirrorsafe` uses it to test the release and the refusal that follows without resizing the user's screen. The bad unit it records stays in that instance, out of `bad-units.json`. Release builds ignore it.
- `AGENTSCREEN_TIDY_SECS=N`, only in a debug build with `AGENTSCREEN_INSTANCE=e2e`, runs the idle tidy that makes and releases spares every N seconds instead of 15. `sparewindow` uses 30, so a spare's regather settles before the next spare comes.
- `AGENTSCREEN_TEST_UNIT_TWIN=1`, only in a debug build with `AGENTSCREEN_INSTANCE=e2e`, counts the first display of every creation as a unit twin, so the app makes another and releases or keeps the first, as when a new display gets a unit number already online. `sparewindow` uses it to take that path without a taken unit number. Release builds ignore it.
- `AGENTSCREEN_KEEP_CONNECT_POLICY=1` leaves WindowServer's TV-connect policy as it is while the app makes a display (ADR 0023), so a Mac that mirrors new displays mirrors them and `unmirror` tests the unmirror.

For build identities, stale MCP clients and evidence to attach to a bug, follow [Reporting bugs](REPORTING_BUGS.md). The build embeds a full source revision when git is available, dirty state, Cargo profile and target. Cargo watches the worktree gitfile, git HEAD/index/refs, tracked files and source directories. Source archives have unknown git metadata. A dirty build never counts as a verified metadata match.
## Viewer click diagnostics

`AGENTSCREEN_VIEWER_CLICK_DIAGNOSTICS=1` enables metadata for mouse down/up
through the Viewer. It is off by default, including in debug builds. The
first stderr line says that it is enabled. The release Logger allows only
this diagnostic target at Info; other release log levels stay unchanged.
The switch is read once at startup. Setting it in a shell cannot enable it
in an app that is already running.

Each JSON record has a `click` id, `phase` (`down` or `up`) and `unix_ms`.
The id follows the click from the Viewer to its input worker. It is unique
within that app run. Stages record these fields:

- `mapping`: the Viewer window frame, content-view height, aspect-fit image
  rect, frame size in pixels, display bounds, event point and mapped global
  point. `window_frame` and `point` use AppKit's bottom-left coordinates;
  `content` uses top-left window points. Display bounds and `global` use
  top-left global CG points. A point outside the image still records
  `accepted=false`, with `global=null` and `display_bounds=null`. Rejection
  keeps the existing behavior and does not query display bounds.
- `hit`: the chosen CG target and host PID/window id, layer and bounds.
  A left press can have two hit records: the title-bar grab check and the
  actual press each use their existing fresh query. No extra query is added.
- `focus`: the result of the existing `AXFocusedWindow` query as a window id.
  `null` means the query or window-id lookup was unavailable. It accepts
  sheets as well as windows. `focus_record` records whether SkyLight accepted
  the existing focus handshake.
- `grab`: whether the press held a window by its title bar.
- `stamp`: the down/up event type, target, global point, target bounds and
  window-local point written into the event. Wake clicks generated during
  the job also appear. `phase` identifies the Viewer job, while `event_type`
  identifies the generated event. Missing bounds retain the existing
  zero-origin fallback.

These records contain no text, AX values, titles, key contents or screenshots.
There is no new tap or global input monitor. Moves, drags, scrolls and keys
have no diagnostic scope. With the switch off, the diagnostic closures do
not run and add no AX or CG queries. Enabled logging adds stderr I/O and
can affect timing. A stamp records preparation for posting; it does not
prove that the target app received the event or executed a button action.
This diagnostic does not fix or reproduce a button action failure.

To retain stderr, start a build containing this change directly from a
terminal. Finder launches normally discard stderr. For a release build
beside the installed app, use a separate instance:

```sh
# Build only. This does not install or start the app.
apps/macos/scripts/bundle.sh release
mkdir -p "$HOME/Library/Logs/Agent Screen"
umask 077
AGENTSCREEN_INSTANCE=e2e AGENTSCREEN_VIEWER_CLICK_DIAGNOSTICS=1 \
  "target/Agent Screen.app/Contents/MacOS/AgentScreen" \
  2> "$HOME/Library/Logs/Agent Screen/viewer-click-diagnostics.log"
```

Do not run a second process for an instance that is already running. The
second process exits without enabling diagnostics in the first one. For a
production capture, first ask the user before quitting the installed app
and starting the new build with the switch and stderr redirection. Quitting
ends its existing Agent Displays. Replacing or restarting the installed app
requires separate user confirmation. Remove the switch at the next launch
to disable diagnostics. stderr also contains ordinary warnings, so review
the file before sharing it. The log file has no automatic rotation.

The offline checks do not create displays, post events or read live AX:

```sh
cargo test -p agent-screen --bin AgentScreen click_diagnostics
cargo test -p agent-screen --bin AgentScreen logger_tests
```

They exercise the real mapping arithmetic, window-local coordinate helper,
hit observer, scoped emission and Logger filter with metadata fixtures.
They do not exercise Xcode or prove that an app runs a button's action.

### Remote-panel coordinate replay

A visible app window can host a panel drawn by another process. Input goes
to the remote window. macOS can omit that off-screen remote window from
`OptionIncludingWindow` while `OptionAll` still reports its geometry. The
input stamper first uses the targeted query. When it misses, it reads the
full list and matches both the target PID and window id. It uses the
current remote frame, never the host frame or a cached frame. Ordinary
`window_bounds` callers retain their targeted-only lookup.

Each stamp with a missing targeted result adds one full-list query. The
fallback filters descriptions to the target process. Runtime cost has not
been measured. If both queries miss, the stamper still has its old
zero-origin behavior. This change does not make that vanished-target path
safe; refusing such input needs a separate change that handles held-button
release too.

The metadata fixture in `apps/macos/tests/fixtures/remote-panel-click.json`
replays a captured Viewer hit and stamp without reading live windows or
posting input:

```sh
cargo test -p agent-screen --bin AgentScreen captured_remote_panel_keeps_window_local_coordinates
cargo test -p agent-screen --bin AgentScreen routing_bounds
```

The first test went red with missing bounds before the fallback, then green
with window-local coordinates. The tests use the actual hit-list matcher,
lookup resolver and stamping writer seam. Other cases cover current frames
after movement, PID mismatch, disappearance and unchanged ordinary routes.
They do not verify private CGEvent setters or an AppKit button action.

Live validation needs an owned Host/Remote fixture with a verified canonical
hardware claim before the Host's first show. Creating a window at virtual
display coordinates alone does not prevent AeroSpace reclaiming it. No live
fixture is included or run until that pre-show containment is available.

## How it works

- **Virtual displays** come from the private `CGVirtualDisplay` API, the same one DeskPad and BetterDisplay use. Each display is 1280 × 800 points by default, at one pixel per point: macOS lists a two-pixel mode, but refuses to switch a virtual display to it (`CGDisplaySetDisplayMode` returns 1001), so the Viewer scales the image up. The app parks its displays in a compact grid off the top-right corner of your rightmost physical screen (`agent_screen_model::arrangement`): the first touches it only at that corner, unparked displays fill rows no wider than your screens, and parked displays stay put. macOS won't leave a display floating, so the grid starts at a corner a screen has, not at the corner of all your screens together, which is empty when their tops don't line up (#155). A display is accepted wherever macOS puts it if it overlaps none of your screens, touches each at most at a corner point and never along an edge, so the real cursor can't slide onto it, and sits right of your screens, no lower than the rightmost one's top; anywhere else, creation fails and the display is released. Your screens stay where you put them, and System Settings shows them at a usable size. Not a bottom corner: AeroSpace hides other workspaces' windows there, hanging off screen, and they would show on the display.
- **Display changes are expensive.** Adding, removing or moving a display is a reconfiguration every app on the Mac handles. Each one also makes WindowServer (SkyLight's `CAWSManager::restore_color_preferences`) ask `colorsync.displayservices` for every online display's profile, and wait 50 ms for the answer. A later answer is dropped, and WindowServer asks again 5 s later, until one comes in time; every display change starts another such loop, and no setting takes a display out of the request. For each online display, the service has colorsyncd read and parse its whole registry of displays, `/Library/Caches/ColorSync/com.apple.colorsync.devices`, five times. The registry keeps a record for every display serial macOS has ever seen, each with the display's name in 39 languages, 97% of what gets parsed. So an answer takes about online displays × records × 0.2 ms: with 84 records and four displays online, 66 to 91 ms, and no loop ever ended; they piled up to hundreds of requests a minute, and apps that ask for display information hung (issue #26). A new virtual display also kept sRGB until an answer came in time. Agent Screen gives each display a serial from 8 per instance, the one last leased for the display's size where it is free, else one never leased, else the one leased longest ago unless a display of that size is held already (`display::Serial`, `model::SerialSizes`, kept in `serials.json`, `serials-<instance>.json` for another instance), so its records stay at 8 per instance, plus any past 8 held at once. ADR 0009's helper, set up once with the user's password and run with `sudo -n`, removes the records of displays not connected that hold only factory data and keeps each record's names in English and the Mac's languages; macOS leaves a trimmed record as it is when its display comes back. The app runs it 3 s after a display is created or released, every 30 minutes and 10 s after launch, and writes its JSON line to `displays.log`. After that, 13 displays online took 19 ms, where 4 took 23 ms with untrimmed records; neither unregistering nor the rewrite starts a request. A late answer still happens under load, at 60 to 130 ms, and its loop ends at the next try. Before a new display, the app estimates the answer's time from the displays online and the records left and refuses `create_display` over 40 ms (`Core::budget_allows`). `AgentScreen colorsync [setup|remove|reclaim]` drives the helper by hand. Agent Screen also keeps its changes few: an ended, empty display stays connected as a spare for the next display of its size, two at most for ten minutes; agents get ten new displays per ten minutes; and a new display is parked once, while a reused one already sits in place. macOS can also put a new display in a mirror set with the main display (#220): the display lands at the main display's origin, and the main display runs at the new display's size until it goes. On 2026-11-18 every display that got unit 9 did, in both instances and across a restart, while unit 9 had landed beside the main display before. WindowServer's log says why: for a set of displays with no stored arrangement that fits (each display's identity at its stored size), it applies its default, and on that Mac the default mirrored the built-in display onto the new one from 2026-11-17 17:05, after a mirror chosen in System Settings. A set with a stored arrangement never mirrored. `landing::landing` sees a new display that overlaps a user display or shares its origin, sits in a mirror set, or made a user display take its size; the app checks every display a creation made, unit-twin retries included, and the display again while parking. Such a display comes out of its mirror set with the user displays that mirrored it, while mirrors the user chose stay; the user's displays get back their origins and modes from before creation, and the display is parked, in one change completed with `kCGConfigurePermanently` (`landing::unmirror_plan`), so WindowServer stores that arrangement for the set, and the app keeps the display. The user's screen flashed once per set and size, for 0.7 to 2.2 s in WindowServer's and loginwindow's logs on 2026-11-18 and 19; the next display of that size in that set lands parked. Since then that is the fallback: while it makes a display, the app sets WindowServer's TV-connect policy, its default for a set with no stored arrangement, from mirror (1) to extend (0) and sets it back right after (ADR 0023, `connect_policy::PolicyHold`, `connect-policy.json` shared by all instances), so the display comes up extended and the user's screen keeps its mode; a spare's resize and a release while another Agent Display stays hold it too. The record is stored before the policy is set, and holders are pid, start time and login session, so a dead holder's value comes back at the next display or start. WindowServer keeps one arrangement per set of display identities, the last stored, whatever the sizes (`/Library/Preferences/com.apple.windowserver.displays.plist` had 851 arrangements of 851 sets): a set stored at another size since mirrors again, and is unmirrored and stored again. That is why each size gets its own serial, so its own set; two unmirrors of one set within 30 minutes, at any sizes, release the next landing of that set (`landing::UNMIRRORS_PER_SET`), and an instance's third display on the user's screen within 30 minutes, at any sets, is released (`landing::RecentMirrors`, in `mirrors.json`, `mirrors-<instance>.json` for another instance; Allow New Displays clears it): at most three flashes per 30 minutes. `~/Library/Application Support/Agent Screen/arrangements.json`, shared by all instances, records the arrangement the app stored for each set (`landing::StoredSets`, keyed by `landing::display_set`). When WindowServer refuses that change, unmirroring doesn't hold within 8 s, the arrangement the app stored less than 30 minutes ago mirrors again, or its set was unmirrored twice in 30 minutes (its entry is then dropped), the app releases the displays right away and puts back the displays macOS moved once the user's display has its size again. WindowServer gives a new virtual display the unit 5 plus the virtual displays online (`landing::next_unit`). After such a release the app records the unit and the number of displays online in `~/Library/Application Support/Agent Screen/bad-units.json` (`bad-units-<instance>.json` for another instance, so a test's refusal doesn't refuse the user's agents), tagged with the login session's id, and read and written under `flock` at every decision. `landing::CreationGuard` refuses any display while either repeats in that session, for 30 minutes from the last landing (`landing::BAD_UNIT_SECS`): a restart of the app doesn't clear it, displays online that change both the next unit and the count do. The menu then shows the pause and Allow New Displays, which clears the file, and "+" says why it made no display. Two parking failures in a row with the same displays online pause new displays for 10 minutes; a change in the displays online or a reused spare ends the pause. Mode changes and parking skip a display in a mirror set and apply for the session only: made permanent, macOS would store the whole arrangement, a mirror included, past logout and restart. Only the unmirroring change is permanent, once the mirror is off in it. `~/Library/Logs/Agent Screen/displays.log` (`displays-e2e.log` for the test instance) records each display created, kept, reused and released, with its unit number, frame and serial, so a slow Mac can be checked against it. It also has one `ended display=N reason=end_display|disconnected|closed_by_user session=<kind>:<hash>` line for each Agent Display that ends, logged at info on the `AgentScreen::displays` target, which release builds keep; `get_diagnostics` lists the last 8 ends with the same fields.
- **Live frames** come from ScreenCaptureKit as 420f pixel buffers that GPUI draws without a copy. One stream per display runs at the highest frame rate and size any view asks for: 60 fps at full size for the Viewer, 12 fps at 416 px wide for thumbnails. ScreenCaptureKit tells displays apart by unit number, and WindowServer gives a new virtual display the unit 5 plus the number of virtual displays already there, without checking that no display has it. Once virtual displays come and go out of order, a new one can get the unit of AeroSpace's closet, and every stream and screenshot of it then shows the closet, the user's hidden windows. `VirtualDisplay::create` keeps such a display until another one comes, so that one gets the next unit, then lets it go. `screenshot::filter` refuses a display that still shares its unit (`cg::unit_twin`), so neither the Viewer nor an agent gets a picture of it, and each streamed frame's screen rect is checked against the display's bounds: frames of another screen are dropped.
- **Android frames and input** go through scrcpy-server v5.0.1 (`apps/macos/scripts/scrcpy.sh` fetches it into `target/` against a pinned hash; `bundle.sh` copies it into the app's Resources). `phone::scrcpy` pushes it, starts it over `adb forward`, reads the H.264 stream and decodes it with VideoToolbox (`native/VideoDecoder.m`) into the same IOSurface 420f buffers ScreenCaptureKit gives. Touches, keys, wheel and ASCII text go over its control socket while the session runs; without one, `adb shell input` and `screencap -p` polling remain. The protocol lives in `crates/model/src/scrcpy.rs`. `AGENTSCREEN_SCRCPY_SERIALS=<serial,…> cargo test -p agent-screen scrcpy::tests::live -- --ignored --nocapture` measures frame rate, input latency and teardown on connected phones.
- **Input** in the panel goes to the target process through SkyLight's `SLEventPostToPid`, stamped with window-routing fields, plus a focus record that tells the target window it has focus without raising it. The recipe is ported from [trycua/cua](https://github.com/trycua/cua) (MIT), minus its defocus record to the front app: that one ends the user's input method session. Your cursor stays put, and your front app keeps its place and its key window. Each event carries the time it is sent and its point in the target window, as hardware input does: with no time, Chromium kills a page whose click changes its URL, and AppKit reads the window point only from an event that has a time. A drag's first move goes in steps of a point, then waits 100 ms, since AppKit starts a resize or drag only after a few points and loses a move that jumps past that.

## Test

The frame-placement regression injects the actual AX writer callback to check reserved-strip constraints without touching a window. The scroll regression constructs synthetic CGEvents through the production constructor and reads their fields. It does not post them or inspect a browser. These tests do not verify Dia's real zoom, focus or virtualized-list behavior.

`start_test_app` starts the test app with `AGENTSCREEN_IDLE_SECS=1000000`, so the idle tidy never makes a Spare that moves displays mid-script. A script that tests the tidy passes its own value (`sparewindow`, `warmspare`); a running instance started with another value is restarted.

```sh
cargo test                    # unit and isolated integration tests
cargo test -p agent-screen-mcp --test diagnostics # CLI/MCP over an isolated endpoint; no app, display or input
cargo test -p agent-screen-mcp --test element_steps # step actions and subtree schema, socket forwarding, validation and scoped changes; no app or input
cargo test -p agent-screen-mcp --test queue_adapter # actual app coordinator, compiled without GPUI; no app or input
cargo test -p agent-screen-mcp --test input_queue_protocol # queue/drag MCP statuses and no fallback after input_pending; mock socket only
cargo test -p agent-screen-mcp --test pipe # the pipe's hello carries the client's session to an MCP host, and the pipe ends with its parent; no app
cargo test -p agent-screen-mcp --test clients # the pipe driven as Claude Code, Codex, Gemini CLI and bare clients: each gets its own session by the rules in docs/clients.md, and each MCP version from 2024-11-05 to 2026-07-28 its own wire shape; no app
cargo test -p agent-screen-mcp --lib install # the client registry: every client's config in a temporary home, JSONC, YAML and TOML edits, skills, the mcp status | install | uninstall output; never your own configs
cargo test -p agent-screen --bin AgentScreen control::server # the app's socket side with macOS faked: a pipe gets a host whose connections close with it, adoption skips a reused pid, the orphan sweep ends only an MCP peer launchd adopted that is still the same process, and another user is refused; no app
cargo test -p agent-screen-model input_queue # lifecycle, FIFO, withdrawal, approval generations and expiry
cargo test -p agent-screen-model substitute # slider direction inference and numeric guards
cargo test -p agent-screen-model tree # production traversal: shallow discovery beyond a long list, subtree budgets and ancestry guards
cargo test -p agent-screen-model numbers # full versus partial reads preserve stable element numbers
cargo test -p agent-screen-model watch # wait_for_change: conditions, counting appearances by content, timeout default and cap, poll gap
cargo test -p agent-screen-model screen_edge # the Input Grant edge's outline: smoothed corners, notch, panels with measured shapes, and the outline against points of Apple's bezel art (crates/model/testdata)
```

`mcp install` and Settings' Connect write the real clients' configs in your home folder. To try a change by hand, run the CLI with a temporary home, which keeps every config path inside it: `env -i HOME=$(mktemp -d) PATH=/usr/bin:/bin target/debug/AgentScreen mcp install --client cursor,goose`. No e2e script runs either.

End-to-end scripts drive the real app. Each is one file in `tests/e2e/src/bin`, run with `cargo e2e NAME`. `tests/e2e/src/manifest.rs` lists them all: the areas each covers, its tier, how it drives the app, whether you must keep your hands off the Mac while it runs, and the most displays it makes. A unit test fails when a script has no entry there, or when its line below sits under another area than its first.

### Run the scripts that cover a change

```sh
AGENTSCREEN_INSTANCE=e2e cargo suite --changed            # the scripts that cover what differs from origin/main; --base REF names another commit
AGENTSCREEN_INSTANCE=e2e cargo suite --area viewer-input  # one area's scripts, or several: --area peek,takeover
AGENTSCREEN_INSTANCE=e2e cargo suite --tier core          # 17 scripts that reach every area
AGENTSCREEN_INSTANCE=e2e cargo suite --tier full          # every script the suite runs
cargo suite --list [--area A] [--tier T]                  # the scripts with their tier, drive, displays and last run; runs nothing
cargo suite --changed --dry-run                           # the plan and its estimated time; runs nothing
```

`suite` maps the changed files to areas (`PATHS` in `tests/e2e/src/select.rs`) and runs the scripts the manifest lists under those areas. A file that cuts across areas, such as `ui/shell.rs` or `control/agent.rs`, or one the map doesn't list, adds the core tier, and `suite` says so. A change outside the app and the test code runs nothing, and `suite` says that too. `--changed`, `--area` and `--tier` narrow each other: `--changed --tier core` runs the core scripts of the changed areas.

`suite` prints the plan and an estimate, then runs the scripts one at a time: the ones that leave you alone first, then the hands-off ones together, so you step away once. A failing script doesn't stop the rest. The run ends with a table of each script's result (pass, fail, skip or not run) and seconds, and exits non-zero when a script failed or was left out. Each script's output goes to `target/e2e/suite/NAME.log`. `target/e2e/suite/durations.json` keeps how long each script took, for the next estimate; a script never timed counts as 60 s.

A script has one of three tiers. `core` scripts are the small set that reaches every area. `full` is every script `suite` runs, the core ones included. `manual` scripts are never run by `suite`: tools, measurements that check nothing, and scripts with needs of their own, such as `run`, which quits the installed Agent Screen and moves your pointer. `suite` names the manual scripts that cover the chosen areas, and `--list` says why each is manual.

The manifest also says how a script drives the path it checks:

- `real`: real HID events, or a real input method. This is what the user's hands and the system do.
- `hook`: a debug control method plays the user's part. The code between the user's hand and that method never runs, so a pass says nothing about it. `viewerime` passed while the input method was broken for users (#117), because the script made the input method's calls itself.
- `agent`: only what an agent sends, over the control socket or MCP. For an agent's tools this is the real path.

Before each script, `suite` counts the `created display=` lines the test instance wrote to `displays-e2e.log` in the last 10 minutes, whoever ran the scripts. It waits until there is room for the displays the script makes, and says what it waits for. The budget is 12 displays per 10 minutes (`--display-budget`). A run that has made 60 displays stops and lists the scripts it left out (`--display-cap`). A script that makes more displays than the budget is left out.

### Scripts by area

Each script is listed under its first area. The lines with `AGENTSCREEN_INSTANCE=e2e` run beside your own Agent Screen.

```sh
# viewer-input: the user's clicks, keys, drags and scrolls in the Viewer
cargo e2e run                 # the user's side: scrolling, the menu bar strip, focus, permission setup
AGENTSCREEN_INSTANCE=e2e cargo e2e viewerdrag  # a title-bar drag in the Viewer stays on the display for native, tall and sheet-bearing windows, including drags ending outside the Viewer image; the first press on a background resizable window's own drag view reaches it and moves the window without resizing it; and Takeover clicks in the Viewer select and dismiss .appex pop-up menus
AGENTSCREEN_INSTANCE=e2e cargo e2e reviewtyping  # on a Disconnected display, a real click and real keys in the Viewer, and text an input method commits, reach the user's window, and nothing takes the display over
AGENTSCREEN_INSTANCE=e2e cargo e2e viewerkey  # a click that makes the Viewer key again, and a paste after it in a Takeover, keep the app running
AGENTSCREEN_INSTANCE=e2e cargo e2e nativeclick # one click through the Viewer's handler on a field of an inactive native login window focuses it, after a click in another app, in the app's other window, and with the app in front
AGENTSCREEN_INSTANCE=e2e cargo e2e oneclick   # one real click on a field of an Electron login window, through the Viewer, focuses it; its sign shows each of the three steps (needs Electron.app and Field.app)
AGENTSCREEN_INSTANCE=e2e cargo e2e viewerpopup    # one real click in the Viewer on an item of a list that closes on any press in another app, as Qt pop-ups such as WeCom's search results do, picks the item
AGENTSCREEN_INSTANCE=e2e cargo e2e viewerqt       # real clicks in the Viewer on results of a real Qt app (PySide6, downloaded once into target/e2e/qtenv): in Qt's pop-up, a borderless window that takes the keys, as WeCom's, and one that never does, with your app or the list's app in front; each picks the result, not the row under it

# input-method: composing with an input method in the Viewer, and the agent's Keyboard Borrow
AGENTSCREEN_INSTANCE=e2e cargo e2e viewerime  # in a Takeover, the input method composes in the Viewer at Field's caret and Field gets only the finished 你好; keys with a plain layout, keys with no text and Command shortcuts still go to Field as keys; a hand-back on the agent's request card drops a composition, and text the input method commits later never comes back, even after the next click; a click commits one; a letter typed at once after a click waits for the focus lookup, then composes in a text field and goes as a key, never composed, in Field's password field; the password field skips the input method, also when reached by a Tab Field follows 60 ms late, as Chrome does, and typed into at once, and when Field focuses it by itself a composition is dropped and its letters reach the field as keys; the run prints the lookup and wait times; the next word's first letter typed at once after a commit composes without waiting; Return after a Korean syllable sends the syllable then Return; keys it passes through reach a key view as keys; a Return held down as a hand-back drops its repeat comes up in the key view; after a commit Field follows by moving to a password field that turns no secure input on, the next letter goes as a key, never composed; Shift typed at once after a click waits with the letter and arrives in order; a click with a keyboard layout looks up nothing and no key looks anything up on the main thread; with target/e2e/Electron.app, a letter typed into its page's password field before the page is published goes as a key, never composed, and the first word in a field on its page composes; your input source is untouched; 2 displays (needs Field.app from `ime`)
AGENTSCREEN_INSTANCE=e2e cargo e2e viewerwetype # real keys through the pinyin input method you have selected (WeType or Pinyin), after a real click on the Viewer's picture: "nihao" picked with 1 after a click and after a second click, with Space straight after a commit, and with 1 typed at once after a Return; each time the Viewer is the key window, every letter goes to the input method and none to Field as a key, Field gets the candidate's Chinese text and never composes by itself, and the candidate window stays up at the caret the Viewer gives it, on your screen, never on the Agent Display, without jumping; skips with another input source and never changes it; stops and presses Escape when you touch the keyboard or pointer; takes your pointer and keyboard for about 10 s; hands off; 1 display (needs Field.app from `ime`)
AGENTSCREEN_INSTANCE=e2e cargo e2e ime         # type and key through Apple's pinyin give 你好; your front app, input source and workspace stay; waits for you to be idle 3 s; the Red Glow is Live during the borrow and off after, and the Input Bar's Stop ends a longer borrow early

# agent-input: the agent's clicks, keys, typing and scrolls, sent in the background
cargo e2e smoke [app]         # end to end with Calculator
AGENTSCREEN_INSTANCE=e2e cargo e2e robust      # what agents get back, and nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e electron       # an Electron window, from tests/e2e/fixtures/electron: launch with arguments, an accessory app's window that opens on the display, clicks, typing, edge resize, late redraws, a window larger than the display, and one its app grows past the display or moves to the main screen after it shows; needs target/e2e/Electron.app
AGENTSCREEN_INSTANCE=e2e cargo e2e electronfront  # posted input into a background Electron app (#273): with its user window key and a stand-in for your app in front, a click and a key, and a key after another app came and went, reach its agent window, which becomes its key window, and with its user window closed and the agent window key, a click and a key after another app came and went; AppKit notices, NSWorkspace, LaunchServices and WindowServer, sampled every 5 ms (probe frontsources), never name the harness, your app never stops being active or loses its key window, and the harness never logs app active; needs target/e2e/Electron.app; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e shared      # an app you and an agent both use: its keys reach only its window
AGENTSCREEN_INSTANCE=e2e cargo e2e sharedbrowser # one Electron app, two windows (#110): its user window on your screen, key and in front, its agent window on the display; a click, type, Return and a button in the agent's window reach its page through accessibility or fail naming the user's window; in a login form, Tab and shift+Tab move focus between its fields, type goes into the field Tab reached, and Return names the form's submit button, whose click submits it once; a click, act_on_element press and Return on its select open no menu and name set_value, set_value there says nothing was chosen, a click on a link whose page cancels it succeeds with changed false, and clicks with a real effect say changed true; on a page grown to about 5000 elements it prints five clicks' median time with the check and without it (debugPressCheck); with the focused window forced unknown (debugFocusUnknown), a click presses through accessibility, a click on blank page, act_on_element press on the select and show_menu are refused with no menu, and neither window's focus changes; show_menu beside the user's window opens no context menu; File > Close Window pressed from the agent's window state is refused and the user's window stays open; the user's window never loses key focus or sees an event; a plain key there answers input_pending (debugFrontWait shortens the wait), input_queue withdraw cancels it, and the same call again or input_queue wait runs it in the agent's page once your front app comes back, with your app staying in front (probe fronts, every 10 ms) and nothing reaching the user's page, and switching back to the harness lands in its user window, which never rises above your front app (probe above, every 10 ms); a queued double click runs in the agent's page the same way, and one whose control changed while it waited is not sent; with the harness in front again, a real click on the Viewer header's Let the agent continue runs a queued key in the agent's page at once, and the harness is back in front with its user window key; with your front app back, posted keys reach the agent's window as before; needs target/e2e/Electron.app; 1 display
E2E_DIA=1 AGENTSCREEN_INSTANCE=e2e cargo e2e diapress # your own Dia, shared (#222): with your app in front, prints the actions of a button, a link, a div with role=button, a field and a select in an agent's Dia window that launch_app opened on the display, before and after AXEnhancedUserInterface is set (debugEnhancedUi; Dia 1.58 refuses it and lists no AXPress); act_on_element press on the button, the link and the role button fires the page's click handler, through accessibility where AXPress is listed and as a posted click where not; if Dia has a window of yours, with Dia forward and that window focused, a click on the button goes in through accessibility where AXPress is listed or waits in the Input Queue (withdrawn) where not, while your window keeps focus and Dia stays the front app (every 10 ms), and a click and type "abc" in the field print whether Dia's fields take text through AXValue; prints one place_window's time and Dia's CPU over 10 s with the attribute set and unset; your Dia windows' frames and AeroSpace's focused workspace stay as they were; puts the attribute back as it found it and closes only its own window; hands off; 1 display
E2E_DIA=1 AGENTSCREEN_INSTANCE=e2e cargo e2e diaqueue # your own Dia, shared (#219): with Dia in front and your window focused, a plain key in an agent's Dia window that launch_app opened on the display answers input_pending; once your app is back in front the same call runs it in the agent's page, Dia never comes back to the front and its windows never rise above your app (probe fronts and probe above, every 10 ms), your window is Dia's main window again after the key, and switching back to Dia lands in your window; closes only its own window, on the display; hands off; 1 display
E2E_DIA=1 AGENTSCREEN_INSTANCE=e2e cargo e2e diashared # your own Dia, two windows (#110): skips without E2E_DIA=1; you open the loopback /user page it prints in a Dia window of yours and keep typing there; launch_app opens its /agent page in a new Dia window on the display, your focus comes back before that page's slow image lets it finish loading, none of your keys reach that page, and the keys held meanwhile reach your page (debugKeyHold); a click picks the agent's field, type, BackSpace and cmd+a edit it, Tab and shift+Tab move focus, a key with no route names your window, Return in the form names its buttons, a click on submit and on a link either act through accessibility or, where Dia ignores the press, say they can't tell and change nothing; it prints how long your window wasn't key during launch_app; your page sees no blur and never gets the agent's text; it closes only the window it opened; 1 display
E2E_DIA=1 AGENTSCREEN_INSTANCE=e2e cargo e2e diafocused # your own Dia in front, with your window focused, and an agent's Dia still works (#222): skips without E2E_DIA=1; you open the loopback /user page it prints in a Dia window of yours, click its box and keep Dia in front, and /tmp/hidtype/hidtype types there when it exists; launch_app starts the agents' own Dia instance on the display with no URL, then opens /agent in it through its pipe, with the shared fallback off so a refusal fails and opens nothing in your Dia; a click on its field, typed text and a click on its submit are posted and reach its page, while your window keeps its focus and your keys and Dia stays your front app; it quits the agents' Dia before ending the display. E2E_BROWSER="Google Chrome" E2E_CHROME=1 checks the same with your own Chrome in front, the case #222 reported; Dia skips until it is on agent_browser::VERIFIED; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e openpanel   # a file Open panel: keys, clicks, window state, picking a file by path
AGENTSCREEN_INSTANCE=e2e cargo e2e appturn     # two sessions, each with its own window of the Electron harness (App Turn, ADR 0030): A types 3000 characters while B types 200, and each field holds exactly its own text, read once the page has taken every key in; B's call waited, or failed with app_busy naming A and sent nothing; B's launch_app for a third window during A's next long type leaves A's text complete; background input only; 2 displays, one after the other
AGENTSCREEN_INSTANCE=e2e cargo e2e typedrops   # typing into address fields in Chrome on a throwaway profile: a busy page and a controlled field get every character; a page that drops fast keys makes the type action fail and say what the field holds; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e scrolljump  # 3, 60, 200 and 800 wheel clicks move a long virtualized list in Chrome 40 px each, not one page at most (#104); 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e keys        # the key action in Chrome: a page sees ], }, cmd+[ and cmd+] as those characters on any keyboard type, and the brackets land in the field; 1 display

# input-queue: Input Requests, the Input Queue, Input Grants and Input Loans, which use the user's real pointer
AGENTSCREEN_INSTANCE=e2e cargo e2e inputqueue  # the Input Queue's card with a preview intent: it asks, shows the grant, and leaves when the grant idles out; the agent then sees approval_lapsed, and a wait or same-token retry returns at once; the card fits its content; with an action waiting for you to leave an app (`waiting-line`) it adds a row with Let the agent continue, which goes once the action is withdrawn; the Input Bar shows at the bottom, clear of the card, during the grant, and its Stop ends it; a menu item's request (`input-queue-menu`) asks on the same card and names the item, and so does a double click (`input-queue-click`); three preview drags (`input-queue-drags`) ask on one card, and allowed with one shown running (`input-queue-running`) the card fits Stop; captures the cards, the bar, and the Red Glow at the main screen's top-left corner and top middle (a built-in display's corner and notch); no real input; about 45 s; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e glow        # the Red Glow (ADR 0013): `glow-live` shows one click-through window per user screen at level 1000, none on an Agent Display, with the bands rasterized and the alpha contract of `glow.rs` met on each screen; `glow-armed` meets it times 0.55 with no breathing; `glow-off` leaves no window; a screenshot of the display during `glow-live` has no red rim; a preview grant is armed and goes off at Stop; a press at 4 pt from a screen edge reaches the script's own window through the glow; shows the glow on your screens for about half a minute; hands off; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e inputqueue -- --buttons-only # real HID clicks on the painted Allow and Not Now buttons: a preview-only request opens a grant that survives the next queue tick, then a new request is declined; no queued action executes; restores pointer and front app; hands off; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e realdrag    # the Input Queue's executor moves your pointer (ADR 0013): an approved drag on the Electron harness's splitter, opened without a pipe, runs with route real_input and the splitter follows; the Red Glow shows meanwhile; a pointer move of yours ends the approval and leaves the pointer; after done the pointer goes back; needs target/e2e/Electron.app; hands off; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e realclick   # a click with your pointer (ADR 0013, Clicks): the HIDClick fixture's button takes a click only while the HID system reads the button down, so a background click leaves it red; the same click with realInput asks first, names the click and the app, and an actual HID click on the painted Allow button turns it green with route real_input; the reply says how long the request waited; with no other agent using the approval, it ends at once and your pointer and front app come back; an allowed double click arrives as one; a right click, and a Control-held left click, with realInput are refused at once, naming show_menu, and send nothing; a declined click sends nothing; after the fixture repaints while the request waits (SIGUSR1), an allowed click clicks nothing and tells the agent to take a new screenshot; moves your pointer for a second, twice; hands off; 1 display
E2E_DIA=1 AGENTSCREEN_INSTANCE=e2e cargo e2e diarealclick # a click with your pointer in an agent's window of your own Dia (#255): launch_app opens its page, one big button, in a new Dia window on the display; a realInput click, allowed, reaches the page with route real_input once while another app is in front and once while Dia is in front with your window focused; each time the app that was in front comes back, your Dia windows keep their frames, AeroSpace shows the workspaces it showed, and with Dia in front your window is its focused and main window again; closes only its own window, on the display; moves your pointer twice; hands off; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e realfront   # a click with your pointer in an agent's window of an app that takes AXFrontmost and stays behind (#255): the Electron harness's user window on your screen, its agent window on the display; a realInput click on the agent's press button, allowed, reaches its page with route real_input once while another app is in front and once while the harness is in front with its user window key; each time the app that was in front comes back, the user window keeps its frame, AeroSpace shows the workspaces it showed, and with the harness in front its user window is key again; the Red Glow is Live during each loan and off once the session is done; needs target/e2e/Electron.app; moves your pointer twice; hands off; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e filedrag    # a file dragged between two apps' windows on one display (#166, ADR 0013, Drags between windows): FileSource from tools/filedrag.swift starts a system drag session with a file URL, FileDrop takes it; the background drag asks for your pointer instead of reporting route posted, and declined sends nothing; allowed, it runs with route real_input and FileDrop gets the file after at least 3 dragover updates; with E2E_ELECTRON or target/e2e/Electron.app, the same file dropped onto the Electron harness's drop zone reaches the page, which prints its dragover count and time; the app log's `input queue: drag of` line gives the drag's phases in ms; a drop window moved while the request waited gets nothing and nothing is pressed; moves your pointer for a second; hands off; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e realclick -- --allow-only --observer-timeout # disable the real input observer during a preview grant: the grant ends without executing, the observer recovers without restoring approval, and a fresh actual Allow executes one fixture click and restores pointer/front app; hands off; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e loanfocus   # an Input Loan's focus step alone, 20 rounds (E2E_LOOPS) on one display (#121): a fresh background Electron harness, which AeroSpace has never seen in front, handed over and made main and frontmost; AeroSpace never moves it off the Agent Display, nor the user's windows, and nothing shows on your screen; needs target/e2e/Electron.app; hands off; about 2 min; 1 display

# displays: an Agent Display's life, from creation and parking to spares and review
AGENTSCREEN_INSTANCE=e2e cargo e2e restart    # after the app aborts, the agent hears it quit and can place its windows back (needs Field.app from `ime`)
AGENTSCREEN_INSTANCE=e2e cargo e2e restarttakeback # an app the user took back stays theirs across an abort and restart: the session's next display doesn't adopt it, so its window is no stray there (#285); Field's window shows on your screen; 2 displays
AGENTSCREEN_INSTANCE=e2e cargo e2e mcpv1      # an MCP process from before the pipe (`AgentScreen mcp --v1`, control protocol v1) lists the tools, makes a display, takes a screenshot and ends it against this app, beside a pipe's session that can't reach that display (ADR 0021); 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e mcporphan  # a pipe ends within 5 s of its parent with stdin still open, and the app ends and logs a v1 MCP process whose client exited while one whose client runs stays (ADR 0021); no display, up to 35 s
AGENTSCREEN_INSTANCE=e2e cargo e2e mcpclients # real MCP clients installed on this Mac (today Cursor's CLI, `cursor-agent`) list the tools through this build's pipe, from a throwaway project and home; skips a client that isn't installed; no display, no model call
AGENTSCREEN_INSTANCE=e2e cargo e2e lastapp    # the only app on a display quits, and the display stays: a screenshot and the next launch_app on it work (needs Field.app from `ime`)
AGENTSCREEN_INSTANCE=e2e cargo e2e holdmode       # an active or spare display macOS switches to 800×600 by itself is back at the size it was made with, and the display log says so; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e spares         # an ended display comes back as the next one, with no display change, and the display log records the app start and each display released at quit
AGENTSCREEN_INSTANCE=e2e cargo e2e sparerepark # a spare macOS moved against the main screen's right edge, with no Agent Display live, is parked off it again within 5 s (#286); the spare touches your screen meanwhile; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e warmspare      # while you are idle the app makes two spares, and the next two displays take them with no display change; 3 displays
AGENTSCREEN_INSTANCE=e2e cargo e2e sparewindow    # an agent's Field window stays on its display while the idle app makes a spare through a unit twin (AGENTSCREEN_TEST_UNIT_TWIN=1), and, moved onto that spare once its regather settled (`debugRegather`, AGENTSCREEN_TIDY_SECS=30), stays there until the next spare's display change and is back on its display after it (#291); E2E_DIA=1 uses a new window of your Dia; 6 displays made, 3 kept
AGENTSCREEN_INSTANCE=e2e cargo e2e serials        # a new display takes the serial a released one freed
AGENTSCREEN_INSTANCE=e2e cargo e2e arrangement    # with the side on right, the default, new displays park in a grid off the top-right corner of your rightmost screen, beside each other while the row fits, sharing no edge with your screens; nothing already there moves; 2 displays
AGENTSCREEN_INSTANCE=e2e cargo e2e parksafe       # refused parking verification fails create_display and releases the unassigned display; existing display frames stay unchanged; one empty display, no app launches or pointer input; requires a stopped e2e instance
AGENTSCREEN_INSTANCE=e2e cargo e2e parkside       # Settings' side set to left: a new display parks off the top-left corner of your leftmost screen, sharing no edge with your screens and not holding the right outer edge; set back to right while in use it stays, once ended it crosses to the right and the next display parks there; the e2e instance ends on right; 2 displays at most, one at a time
AGENTSCREEN_INSTANCE=e2e cargo e2e displayspanel # the Displays window through debugShow and debugDisplaysState, in English and Chinese: with one e2e display up no tile is an Agent Display or the closet, the hidden count covers them and the e2e display is classed as this instance's; each displays-* surface shows its made-up diagnosis, buttons and lines in the language; the real Universal Control config decodes or the line says SKIP; nothing is pressed and System Settings never opens; 1 display, created once; the window shows on your screen for a few seconds; captures it under target/e2e
AGENTSCREEN_INSTANCE=e2e cargo e2e mirrorsafe     # a new display reported as landed on your screen, with unmirroring skipped, is released at once, create_display tells the agent not to retry, and the retry makes no display; existing display frames stay unchanged; one empty display, no app launches or pointer input; requires a stopped e2e instance
AGENTSCREEN_INSTANCE=e2e cargo e2e unmirror       # a new display doesn't flash your screen, since new displays extend while the app makes one; with AGENTSCREEN_KEEP_CONNECT_POLICY=1, one macOS mirrors onto your screen is unmirrored and kept, flashing your screen once for under 2 s, the same size again, after a restart of the test app, lands parked without a flash, and sizes in turn don't flash again, each with its own serial (1280x800, 1200x800, 1280x800, 1200x800; SIZES= overrides); four empty displays one at a time, no app launches or pointer input; requires a stopped e2e instance
AGENTSCREEN_INSTANCE=e2e cargo e2e sparesize      # a 1280x800 spare grows to 1280x1600, parks again and is reused by the next session; one empty display, no app launches or pointer input; requires a stopped test instance
AGENTSCREEN_INSTANCE=e2e cargo e2e sessiondisplays # one session's two displays (ADR 0016): create_display without new returns the same display, new: true makes a second with its own label, and without new the session gets its latest and both handles; Field launched on the first moves to the second with place_window and no Window Request, keeping its origin; another session's place_window answers window_pending with a `turns` entry naming the holder, and no card asks (ADR 0030); end_display ends the first while the second goes on; a reconnecting client rebinds the second within the 2 s disconnect grace, and closing without reconnect ends it once grace expires; exactly 2 displays, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e endedreason # a display that ended tells the agent why (#326): after end_display, also once the empty display was swept, the session hears it ended it; past the Disconnect Grace a new MCP process of a client with no session ID hears the earlier session disconnected and that a restarted server was its own; displays.log has one `ended display=N reason=… session=…` line per end, and get_diagnostics lists both; 1 display, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e asksave     # closing a display whose app asks whether to save: the question stays on the display, which goes once the window has closed, and stays after Cancel
AGENTSCREEN_INSTANCE=e2e cargo e2e updatecard   # a downloaded update tells you and installs by itself only when no agent uses a display (ADR 0012, #380), through debugUpdateReady's made-up update, which never restarts: with an agent's display up the Update card shows once per version and the icon's tooltip names it, Restart to Update on the card or in the menu warns in one line and installs nothing, the same version again shows no card and the install waits; once the display ends with Calculator left for review, the Review Display still holds the install, and once Calculator quits and the display closes, the update installs by itself; after a restart of the app the version is still told and, with no display, installs by itself; the card shows on your screen for a few seconds; quits Calculator; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e updatewait   # Install and Relaunch in Sparkle's window warns first while an agent uses a display: the count it reads follows each display made and ended, with no update waiting (#284); 1 display

# windows: Placement, launch_app, and whose a new window is
AGENTSCREEN_INSTANCE=e2e cargo e2e launchhere # an app opened from a launcher while the user works in a Viewer opens on that display (needs Field.app from `ime`)
AGENTSCREEN_INSTANCE=e2e cargo e2e slowwindow # launch_app into a running Electron app the user started (HARNESS_IDLE) whose File > New Window keeps its main thread busy 1.5 s after the window shows, so Accessibility can't describe it then (#270): the call answers with that window, it is on the display, and no window of the app is left on your screen; busy 7 s, past the launch's 5 s, the call fails saying the app was too busy, and the window is moved onto the display once the app answers; needs target/e2e/Electron.app; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e latewindow # an app launch_app started opens its main window on your main screen 4 s after the loading window it answered with, once idle, once with its main thread busy for 1.5 s, as WeCom's is, and once busy for 1.5 s after the window shows: the main window lands on the display and in the claim file, not on your screen; then the app, hidden after its window showed, stays hidden; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e launchflash # Field started by launch_app 10 times with its first window made key and 10 times ordered front without being key: no frame of it shows on your screen; then 10 starts of an app that activates itself, measured: it shows before any move can land (#358); skipped while a macOS prompt is the front app unless only the measured mode is picked; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e reopened   # a window an app the agent started opens by itself, long after the agent's last action, while its other windows are on the display: it opens there too; 40 s (needs Field.app from `ime`)
AGENTSCREEN_INSTANCE=e2e cargo e2e placesize  # place_window sets a window's frame on the display and returns the one the app kept, below its minimum and past the display's edge
AGENTSCREEN_INSTANCE=e2e cargo e2e placebrowser  # Chrome on a throwaway profile: place_window returns the frame the window took, and launch_app with a file path in the running browser opens a new window on the display showing the file (#168); skips while Chrome runs; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e placeheld  # Field moves to a user stand-in stage; place_window takes it as a stray, or fails when it keeps moving back, and the regather of the display's creation never puts back the window Field moved away; 2 displays, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e placefront  # place_window puts the placed window in front of its app's other windows on the display, with a frame and with none, and the user's front app stays (#342); a handed-over app's child window opened 2 s after the agent's click comes to the display and, placed, goes in front, though another session's `createDisplay` 2.3 s after the click changes the displays and keeps the main thread busy as the click's 3 s end, which the script checks from the app's log and by timing that thread (the idle tidy makes no spare: AGENTSCREEN_IDLE_SECS); 3 displays, ChildWindow's child shows on your main screen for up to 3 s
AGENTSCREEN_INSTANCE=e2e cargo e2e claims     # the claim file lists the displays and the windows placed on them, drops a window taken back, and is gone after quit; with AeroSpace running, the display gets none of your workspaces or windows (needs Field.app from `ime`)
AGENTSCREEN_INSTANCE=e2e cargo e2e launchagain    # launch_app with arguments on an Electron app that allows one instance and already runs on the display answers with its window, not "did not start"; needs target/e2e/Electron.app
AGENTSCREEN_INSTANCE=e2e cargo e2e secondwindow   # an Electron app on the display that brings itself to the front to show a window, at launch and for a window.open: your front app is back within 300 ms; shows the sign first; needs target/e2e/Electron.app
AGENTSCREEN_INSTANCE=e2e cargo e2e samebundle     # launch_app with arguments takes the instance it started, not a copy of the same Electron.app started from a shell meanwhile; needs target/e2e/Electron.app and a quit e2e app
AGENTSCREEN_INSTANCE=e2e cargo e2e alerts      # a system alert put on an agent display moves to the main display: a UserNotificationCenter alert, then a stand-in for FollowUpUI's Apple Account sign-in alert; counts down on your screen first, where each shows for a moment
AGENTSCREEN_INSTANCE=e2e cargo e2e promptshome # an app's web sign-in consent (ASWebAuthenticationSession) goes home from an agent display and AeroSpace's closet, the agent's click on it is refused, and Let the agent continue runs a key that waits on an app whose focus can't be read; real click on the Viewer, E2E_NO_POINTER=1 skips it (#356); the consent is cancelled at the end, checked gone; skips while a macOS prompt is the front app (#358)
AGENTSCREEN_INSTANCE=e2e cargo e2e coldflash   # Chrome started by launch_app RUNS times (20) on one display, each on a new throwaway profile: its first window never shows on your screen, which the run's screen watch checks at every frame (#123); 1 display

# window-access: Window Requests, Handovers and Window Authorization
AGENTSCREEN_INSTANCE=e2e cargo e2e requestwindow # place_window by app asks for a window started by a separate stage session; Keep leaves it on the stage, Hand Over places it as a Handover; 2 displays, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e awaywindow  # Field started hidden outside launch_app, its window minimized to the Dock: place_window with the user's words brings it to the display as a Handover, the front app unchanged, and puts it back in the Dock at its old frame when the display ends; a hidden app, an app with a second window on screen and a window that won't move are refused or undone and left as they were; a ScreenCaptureKit capture of Field alone sees no frame of it on your screens (#221); 1 display, Field sits in your Dock for a moment
AGENTSCREEN_INSTANCE=e2e cargo e2e windowaccess # Window Authorization on a real Field window on a user stand-in stage: an app grant takes it without a card except during a Takeover, the user's Revoke leaves it, return all sends it home at its frame and leaves the agent's own window, a regrant of its app or all apps still asks with a card, the user's words for that window take it and clear the exclusion, Take Back excludes it again, and a waiting approval badges the menu bar icon with askingCount and highlights the card; captures the Viewer and Peek in each state (AGENTSCREEN_LANG=zh for Chinese); 2 displays, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e windowturn # two sessions take turns at Field with no card (ADR 0030): A reads it and B's place_window answers window_pending with a `turns` entry `st: "wait"`, `pst: "use"`, A's tile line (debugShow turn-line) and next reply name the waiter; A says `free` and B takes it at once (`ev: "got"`, A reads `why: "free"`); B says `done` and it goes back to A by itself; with debugTurn's idle line at 2 s B takes it again and it goes back for idle; B takes it again and dismissing B's display (debugShow dismiss-confirm) sends it back to A, never to your screen, and B's next display inherits no turn; a Protected App's window still asks on a card; exactly 3 displays, one at a time
AGENTSCREEN_INSTANCE=e2e cargo e2e closetwindow # a window of yours in another AeroSpace workspace, on its closet display: place_window by bundle id and by .app path asks for it, Keep leaves it in its workspace, Hand Over by id brings it to the display, where it stays, and a return sends it back to that workspace; a name nothing matches gets a not_found saying what was compared; needs AeroSpace; Field shows on your screen for a moment; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e handoverfront # Login is the user's front app (debugFront) with one window handed over: with its other window focused on the user stand-in stage, a double click on the Handover is not sent, names that window (#110) and waits as an input request (#219, debugFrontWait shortens the wait); once that window is handed over too, the double click and a type reach the Handover (#162); 2 displays, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e handoverpopups # the pop-ups of a handed-over app that draws its own and shows them only while in front (#348), with two Popups fixtures on a user stand-in stage: a background click whose card the app closed at once says to use real_input; a click aimed at a card that closed since the screenshot is refused and nothing reaches the window under it, and so is one whose card closes after the click's first look and before its press (debugPressDelay), a press without coordinates with the Agent Pointer where the card was, and a drag that starts there; a menu that opened at your pointer, off the display, is reported; then in Auto, with keyholder as your front app, a real_input click's card and menu stay open after the call, with the app in front and the grant open, a background click chooses the menu's item, and your pointer and front app come back with that input or once the pop-up closes; HANDOVERPOPUPS_PART=a runs only the background part; 2 displays, part B moves your pointer
AGENTSCREEN_INSTANCE=e2e cargo e2e endhandover # a window the user handed over goes back to the user stand-in stage when the agent ends its display, while the agent's own Login keeps the display in review; the same session's next display takes it again, and place_window for Login says it waits for review and blames no other session (#161); 3 displays, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e transit     # returned windows wait on the Transit Display (ADR 0031), with debugTransit's setting on: a session's Handover goes there as it ends its display, not back to the user stand-in stage, and a second return joins the same display; debugActivated with user true brings it back to its old frame, with user false it stays, and typing in the app (debugUserKey) as it activates itself leaves it too; in Auto another session's place_window takes it as a user window, and window_access return sends it to its frame from before the first Handover; the empty Transit Display closes; turning the setting off sends a waiting window home; a waiting window whose app quits leaves the Transit Display empty, and it closes; 3 displays at most at once, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e transitdock # a real click on Field's Dock icon brings its window home from the Transit Display to its old frame on the stage, and the Transit Display closes (ADR 0031); moves your pointer to the Dock, so run it only when you are away or ask for it; 3 displays at most

# takeover: Takeover, Help Requests, Control Requests and conversation control
cargo e2e control             # Takeover and Help Request, needs a debug build running
AGENTSCREEN_INSTANCE=e2e cargo e2e takeover    # Takeover through the Viewer
AGENTSCREEN_INSTANCE=e2e cargo e2e takeoverend # how a Takeover ends without Let … Continue on the Viewer (ADR 0027), through debugShow viewer and collapse: collapsing shows the Control Request card, whose Let … Continue hands back to the waiting agent; reopening withdraws the card; Keep Control keeps the Takeover and another collapse asks nothing until fresh input; while the card is up the agent hears user_may_be_done with a screenshot, resumes, the card goes and the Resumed card shows (captures takeoverend-ask-*.png and takeoverend-*.png); request_help hears the idle signal with no card; a resume while a press is held is refused and asks nothing; the Viewer and cards show on your screen, hands off
AGENTSCREEN_INSTANCE=e2e cargo e2e requestcontrol # request_control during a Takeover, from an agent with a long name: the card shows with both buttons inside it (debugCard), Keep Control tells the waiting agent and leaves the Takeover, Let … Continue hands the display back, a withdrawal leaves the Takeover, and without a Takeover it answers at once
AGENTSCREEN_INSTANCE=e2e cargo e2e conversation # chat pause and hand-back, session window authorization, Takeover suspension, revocation and cross-session rejection through MCP; one empty display, no app launches or user-window movement
AGENTSCREEN_INSTANCE=e2e cargo e2e helpanswers # each answer to a Help Request, as the agent's request_help hears it: Continue and Reply from the card and the notification, the user's Handover of a Field window from a user stand-in stage, Take Over and its hand-back, a withdrawal, an answer after the call timed out, and Later then a new request with the same reason; also an older agent's Take Over and Later card, a reply as typed and one too long for the notification, the field closing without keeping the keyboard, an answer to a replaced request, a Handover without Give, the orange icon in a Takeover, a Takeover over an unheard answer, and a second request_help hearing it; captures the card, its reply field and a long draft per AGENTSCREEN_LANG; 2 displays, nothing on your screen but the card
AGENTSCREEN_INSTANCE=e2e cargo e2e replykeys # the Help Card's reply field gives the keyboard back, on the real path: Field frontmost on the stage, the Viewer open on the agent's display, a real click on Reply, real keys into the field, a real Escape, then real keys reach Field again, the Viewer stays not key and no Takeover starts; 2 displays, moves your pointer and types for a few seconds
AGENTSCREEN_INSTANCE=e2e cargo e2e helpcard    # the Help Card: shows, Later, comes back, steps aside for the Viewer and Takeover; the Viewer lists the request's steps; captures a Window Request's card for a short and a long app name, per AGENTSCREEN_LANG

# autonomy: Autonomy Modes, In Use, At Rest and Stop
AGENTSCREEN_INSTANCE=e2e cargo e2e autonomysettings # the Autonomy Mode as Settings sets it: each segment, YOLO only after its confirmation and Cancel leaving the mode, the e2e file holding auto and never yolo, autonomy-lock and autonomy-sleep ending YOLO with their line, autonomy-stop giving Ask and unregistering the chord, the icon's red tint in YOLO and the menu's items; Settings shows on your screen, no display
AGENTSCREEN_INSTANCE=e2e cargo e2e userscreens # agents on your screens (ADR 0032) with no input sent: use_display answers disabled while Allow agents on your screens is off and attaches the main screen once it is on, window tools are refused there, No restrictions turns on only after its confirmation, the e2e file stores it on, autonomy-lock, Stop and a restart leave it on, and turning access off detaches the screen; Settings shows on your screen, no virtual display
AGENTSCREEN_INSTANCE=e2e cargo e2e autowindow  # Auto and YOLO take a Field window on a user stand-in stage: with debugActivity naming it active the request waits as a line with no card and moves once the override clears, as a Handover with authority mode; Take Back keeps it and a Protected App asks with a card; YOLO takes a window in use at once; a live holder's window moves by Window Turn, not by the mode (ADR 0030); ending the display returns them, and the turned window to its holder; 2 displays, nothing on your screen
AGENTSCREEN_INSTANCE=e2e cargo e2e autoinput   # Auto opens the Input Grant at rest: a real_input click on HIDClick with no card, the glow armed, live, off, openedBy mode, pointer and keyholder front back; busy hands wait (userActive), a second call's timed-out wait leaves the click's call waiting, and once its last call times out the request says detached even at rest and never runs; a failing armed hold or a down observer is named and the grant opens by itself once it clears, by the mode's own retry with the tick off (#342); a key handed to the armed hold's handler during a mode's drag (never a global key; skipped, and said so, when the hold doesn't own the drag) ends it, reaches keyholder's field and makes the next grant wait; a Protected App's target asks; 1 display, moves your pointer and puts keyholder in front for about three minutes
AGENTSCREEN_INSTANCE=e2e cargo e2e autofront   # an Auto Keyboard Borrow waits for rest and for a composition to end, then pinyin composes in Field; with the Electron harness in front, a front request at rest runs through a hold Agent Screen starts and waits while composing (skipped without Electron.app); 1 display, takes your keyboard for a moment
AGENTSCREEN_INSTANCE=e2e cargo e2e yoloinput   # manual: YOLO's grant opens with the hands busy, the second hold waits 1 s, keys posted during a loan reach keyholder after it in order, posted moves don't move the pointer, ⌃⌥⌘. during a loan ends it and gives Ask, Secure Input makes a request wait; holds your keys for up to 3 s, 1 display

# peek: Peek and the menu bar icon
AGENTSCREEN_INSTANCE=e2e cargo e2e appwhere   # an app brought to the front with its windows only on an Agent Display brings Peek down at that display's tile with its window outlined, once a minute for automatic activation; every explicit Dock click reminds again, including while it is already frontmost, and Peek goes by itself; one with a window on your screen, or one the agent started that brings itself forward, gets none (needs Field.app from `ime`)
AGENTSCREEN_INSTANCE=e2e cargo e2e peekhover   # hover opens a preview; the first icon click pins it, a later click closes it; pointer departure closes only an unpinned preview
AGENTSCREEN_INSTANCE=e2e cargo e2e peekanim       # "+" shows a waiting tile at once and grows it in at the display's rate, the new display made once it has grown; a closed display's tile shrinks out the same way; neither tile's animation starts over when the card stops sliding, and the stage clip of Peek is kept; 2 displays
AGENTSCREEN_INSTANCE=e2e cargo e2e peekmisroute  # a stream that shows another screen after a display change (AGENTSCREEN_TEST_MISROUTE, after a real mode switch) starts again by itself and shows the display within 5 s, no Viewer opened, and the display log notes the misroute (debugStreams); 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e peekrapid      # three + in a row with Peek opened by a click: Peek ends as one card filling its window; GAP_MS (1500) between them; 4 displays
AGENTSCREEN_INSTANCE=e2e cargo e2e statusicon     # the menu bar icon's front screen fills while a display is in use and empties once it ends (debugIcon); the pictures come from `apps/macos/assets/status/make.py`; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e displaychange  # a display comes and goes while Peek is open: Peek draws at its new size at once, with no draw GPUI skipped (AGENTSCREEN_LOG_ALL=1 logs GPUI's own errors), keeps drawing, and the new display gets its wallpaper; 2 displays

# viewer: the Viewer's picture, header and Agent Pointer
AGENTSCREEN_INSTANCE=e2e cargo e2e viewerpicture  # new displays get unit numbers of their own, and the Viewer shows each
AGENTSCREEN_INSTANCE=e2e cargo e2e givesearch  # Field minimized to the Dock outside launch_app: a real click on the Viewer's Give button opens the menu with the keyboard, listing it as minimized; keys posted to the app's process filter by its title, a search with no match shows no row, Escape closes and leaves the keyboard where it was, Return picks it, it lands on the display out of the Dock, and Take Back returns it to the Dock at its old frame; 1 display, clicks Give twice with your pointer, Field sits in your Dock for a moment
AGENTSCREEN_INSTANCE=e2e cargo e2e viewerheader  # the Viewer at its narrowest, on a 640×1600 display: the header's buttons fit for an agent, a Help Request and a Takeover; captures each, per AGENTSCREEN_LANG; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e pointer     # records the Agent Pointer in the Viewer through moves and quick clicks, frames at 60 fps in target/e2e/pointer; needs ffmpeg
AGENTSCREEN_INSTANCE=e2e cargo e2e webpreview  # createDisplay returns a loopback preview_url recorded in web-e2e.json; /d/<token> sends Content-Security-Policy header and localized read-only text; /d/<token>/stream sends at least 3 downscaled JPEG frames, delivers both window moves and small typing changes in Calculator (skips while Calculator runs, quits it after), drops its stream want and stops encoding on disconnect (debugStreams, debugWebPreview), reuses the feed across /frame.jpg polls, closes an open /stream on endDisplay, and returns the same 404 for a wrong token and after endDisplay; 1 display

# elements: get_window_state and act_on_element on menus, selects and controls
AGENTSCREEN_INSTANCE=e2e cargo e2e compactstate # get_window_state with max_depth and act_on_element with result changes or none send a fraction of the tree (skips while Calculator runs, quits it after)
AGENTSCREEN_INSTANCE=e2e cargo e2e waitchange   # wait_for_change on the Watch fixture, whose buttons, pressed through act_on_element, change it seconds later: an idle window times out at timeout_seconds; appears fires on "Delivered" with + Delivered, - Sending… and ~ the status; a subtree wait ignores a change outside its root; a change that landed before the call fires at once against the last tree; disappears fires with the old line; an unmet condition times out; the app hiding ends the wait as window_hidden, list_windows keeps the window with offScreen hidden and get_window_state says the app is hidden, and the window shows again when the app does; the window closing ends the wait; 1 display, no real input, about 30 s
AGENTSCREEN_INSTANCE=e2e cargo e2e subtreestate # native Electron AX: an 800-row earlier branch truncates the default read; shallow reads discover the later pane, root reads reach its card, scoped actions report changes and partial reads preserve unrelated IDs; one display, no private apps or real input
AGENTSCREEN_INSTANCE=e2e cargo e2e cursormenu     # Cursor, a VS Code fork, on a throwaway profile: Edit > Find pressed through accessibility (`realInput: false`) with the terminal focused runs as ⌘F there, and the press answers with a note naming the Command Palette (#39); skips when Cursor runs; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e menupress      # act_on_element press on an Electron menu item: with no field focused, through accessibility as Electron's shortcut with a note; with the field focused after typing, an Input Request that, allowed, chooses it once as a click on the display's menu bar, keeps the field's text and focus, sends the page nothing and puts the pointer and front app back; File > Open Recent > notes.txt, one submenu down, the same; declined, nothing; real_input false, the shortcut again. Moves your pointer for a second; shows the sign; 1 display; needs target/e2e/Electron.app
AGENTSCREEN_INSTANCE=e2e cargo e2e menuchoice  # a native pop-up button chosen by set_value through type-ahead, a repeated key and CJK included, and a combo box set and confirmed, with no menu opened; sheet pop-up set_value, background click on open sheet and .appex pop-up menus, and click-outside menu dismissal (#205, #207); a title with a space, a pop-up that takes no focus and a WKWebView select are refused before any key; focus moving to a text field mid-title stops typing and leaves the field empty; the combo box beside it keeps its value; a title an earlier item starts with, a wrong-case title, a rejected commit and unsafe titles fail and say so; a Takeover stops either choice; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e selectvalue # a closed select in Chrome, or Brave while any Chrome runs, on a throwaway profile, chosen by set_value through its DevTools pipe with one change event per choice and no menu opened; a title it shows sends nothing, and a missing title fails; selects in another site's frame are chosen by type-ahead into the closed select with no menu, a title with a space there is refused before any key, and a change handler that focuses a field stops the keys, which leaves the field empty (#219); any open menu is closed at once (#79); 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e menuclosed  # a select menu in Chrome on a throwaway profile: typing into the open menu chooses its item; once the menu has closed, as at your click or key anywhere, the next click or key fails and says so; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e signupcontrols # a Google-style signup page in Chrome: a custom combobox's option chosen by press, click and arrow keys, and radios by press and click (#79); 1 display

# browser: web pages in Chrome, Safari and Electron, and the DevTools pipe
AGENTSCREEN_INSTANCE=e2e cargo e2e agentbrowser # a Chromium browser you run gets the agents' own instance (#222), Chrome by default with a stand-in for yours (needs Chrome not running): launch_app with no arguments starts a second process on the test instance's agents' profile, with the pipe, its window on the display and none on your screen; your front app stays in front through every launch (sampled every 50 ms); a click, typing and a submit reach its page as posted input; another launch_app opens its page through the pipe in the same instance; with the stand-in only, a link through LaunchServices reaches the stand-in, not the agents' instance; asked without acting (debugAgentsActivated), the agents' instance coming to the front by itself only gets the front given back, and right after a key press to the Dock with the stand-in gone it starts your own browser; with only the agents' instance running, a link through LaunchServices with no input of yours stays in the agents' instance, and one after a key press of yours (debugUserKey) opens in a headless stand-in for your browser (AGENTSCREEN_USERS_BROWSER_ARGS) with no page of it left in the agents' instance; as the test app quits, it closes the agents' windows and quits the instance; it captures the display after each launch (agentbrowser-first.png, agentbrowser-second.png). Only a browser on agent_browser::VERIFIED runs; Dia skips until verified, then E2E_BROWSER=Dia E2E_DIA=1 checks the same beside your running Dia, with no URL in the first launch, no link, and the shared fallback off (AGENTSCREEN_NO_SHARED_FALLBACK), so a refusal fails the test, records nothing and opens nothing in your Dia; your own windows stay as they were; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e agentfront # the agents' own Chrome never takes your front app as it starts (#241): launch_app starts the instance cold E2E_LAUNCHES times (20 by default) on one display, quitting it between launches, and no front app change may go to it, as `probe fronts` records them (notified and polled every 10 ms) and as launchservicesd's SETFRONT lines in the unified log record them; needs Chrome not running; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e handoverclicks # clicks on a React-style page in a Chromium window the user handed over (#219): a Chrome on a throwaway profile, with no pipe of Agent Screen's, opens its window hidden, shows it again without coming to the front, and is handed over with placeWindow and the user's words; a click on a button, on a trigger that opens a portal popover on pointerdown, and on a button that wants trusted pointerdown, pointerup and click each delivers trusted pointer, mouse and click events with pointerType mouse and acts; a click on a field and typing land in the field, not in the page's F shortcut; elementAction press and click act the same, and a press that says it went in as a background click reached the page; a native select opens on a click, its menu's items show in the window state, and a click on an item picks it; set_value, with no pipe, types the title into the closed select and picks it with no menu; focus with type-ahead picks one; with the menu open, typing only moves its highlight and the reply says to press Return, which picks; a click right after each choice goes out, not refused as if the user closed the menu (#276); the user's front app is sampled every 10 ms, the script stops if it was away more than 100 ms before the handover, and the handed-over browser never comes to the front; needs Chrome not running; 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e browsers    # Safari: the first click, URLs in a running browser, a select menu
AGENTSCREEN_INSTANCE=e2e cargo e2e chrome      # Chrome on a throwaway profile while Firefox starts on another display: a click focuses a page's field, typing lands in it, a button runs the page's script
AGENTSCREEN_INSTANCE=e2e cargo e2e chrometakeover # the agents' own Chrome window stays put through a Takeover and the hand-back (#319): a page opened by launch_app in the agents' instance, a Help Request and a Takeover with its hand-back, four times: debugTakeover alone, the Help Card's Take Over, the Viewer's button, and a click on the tab strip in the Viewer, with the Viewer on a stage; its frame, sampled every 50 ms until 4 s after the hand-back, never changes and stays inside the display, and list_windows still lists it there. A last round moves the window through Chrome's own bounds during the Takeover until only its left 20 points show, on the display's right edge (macOS keeps a title bar on some display), and the hand-back puts it back. With your Chrome running it starts beside it and touches none of your windows; without it, a stand-in for yours starts first on a throwaway profile; 2 displays (the stage), hands off
AGENTSCREEN_INSTANCE=e2e cargo e2e firstclick  # a page opened in a running Chrome by launch_app runs its button's script on one click (#79); 1 display
AGENTSCREEN_INSTANCE=e2e cargo e2e webdrag     # drags in web pages go through the DevTools pipe launch_app gives Chromium apps (ADR 0010): the Electron harness's splitter, which follows pointermove only while buttons holds the left button, and an HTML5 drop; the same harness started with open sets its range input through accessibility, and declines a queued drag or press as Not Now does, with nothing sent; Chrome on a throwaway profile (left out while Chrome runs); the session's left button never reads down; needs target/e2e/Electron.app; 1 display

# screenshots: the agent's screenshots
AGENTSCREEN_INSTANCE=e2e cargo e2e agentshots     # a screenshot is the whole display scaled down; a zoom over all of it works
AGENTSCREEN_INSTANCE=e2e cargo e2e barleak        # screenshots right after the Electron harness quits never show your menu bar's status items; needs target/e2e/Electron.app; 1 display

# phones: connected Phone Screens through use_display, their tiles, Viewer and Takeover
AGENTSCREEN_INSTANCE=e2e cargo e2e androidstream # each real Android phone adb lists: the Viewer streams it through scrcpy within 6 s, at 20 fps or more while its Settings list scrolls, and sends pointer input as it happens; an agent's scroll moves the picture and its key answers; closing the Viewer leaves no adb forward or server process on the phone; opens Settings and presses Home on each phone, the Viewer and access card show on your screen for a moment, no virtual display; skips without a phone
AGENTSCREEN_INSTANCE=e2e cargo e2e phonescreen # a synthetic test phone through the one display API (ADR 0033): use_display with phone asks on the Phone Access Request card in Ask and attaches as display kind phone with a screenshot and the phone list; click, double click, right click, drag, scroll, type and key reach it as tap, double tap, long press, swipe, scroll, typing and a phone key; mouseDown, placeWindow, recordStart, Mac shortcuts and triple clicks are refused; listWindows, windowState and elementAction read and press its tree; a Takeover refuses input until the hand-back, which waitForControl hears; endDisplay detaches and the handle then answers ended; the card shows on your screen for a moment, no virtual display
AGENTSCREEN_INSTANCE=e2e cargo e2e phonesetup  # synthetic iPhones (#378): opening a Setup needed USB iPhone in the Viewer, as a click on its Peek tile does, keeps the app running and the Viewer shows it; use_display on it says what is missing; with iPhone Mirroring showing the same iPhone Peek lists it once, through Mirroring while WebDriverAgent is off and over USB once it answers, and agents still see both entries, each naming the other in samePhoneAs; a phone's Peek tile is narrower than a display's; Peek and the Viewer show on your screen for a moment, no virtual display

# recording: a Recording's video, sound and timeline
AGENTSCREEN_INSTANCE=e2e cargo e2e recording   # record_display: the video's length and size, the timeline's actions and offsets, ending the display ends it
AGENTSCREEN_INSTANCE=e2e cargo e2e sound       # a recording has the sound of an app on its display (440 Hz, from the Electron fixture) and not of a process elsewhere (2000 Hz); mutes your output while it runs; needs Electron.app

# settings: the Settings window and permission setup
AGENTSCREEN_INSTANCE=e2e E2E_NOW=1 cargo e2e settings  # the Settings window opens, fits a 13-inch screen and closes with Done; shows on your screen
AGENTSCREEN_INSTANCE=e2e E2E_NOW=1 cargo e2e onboarding  # Settings on a first install: the Move to Applications banner at each step (captures setup-temp-location*.png), and debugMoveApp copying a quarantined copy of the test app into target/e2e/onboarding/Applications: the signature holds, quarantine is cleared on the copy only, the source stays, no hidden half copy is left, an existing copy is replaced only with replace, and the hook refuses Applications; Reset Permissions' link, the stuck row's button and the confirmation (captures setup-still-off.png, setup-reset-*.png); the helper through stand-in tccutil and open scripts (AGENTSCREEN_TCCUTIL, AGENTSCREEN_OPEN) that log their arguments: refused for an empty or foreign id, waits for its process, resets exactly ScreenCapture, Accessibility and ListenEvent for the test id, then opens the bundle with --args --setup; `AgentScreen permissions reset` asks first, and with --yes the test app quits and its own id goes to the stand-in; the real tccutil never runs; the Agents list on a temporary home (AGENTSCREEN_AGENTS_HOME) with Cursor, Codex on an old path and Zed with unreadable settings: Connect writes Cursor's config, Connect All Detected fixes Codex and leaves Zed alone, Disconnect takes Cursor's entry out (captures setup-agents-*.png); the app reads and writes only that home; shows on your screen; no display
AGENTSCREEN_INSTANCE=e2e cargo e2e crashreport # after debugPanic the panic hook leaves a crash record (no home folder or path), the restart shows the crash card once with it, Report… puts the redacted crash on the Bug Report Card and removes the record (declined there, nothing opens), a card left alone is dropped at the next launch, a SIGKILL shows the card too and Dismiss drops it, and a normal quit and restart shows nothing; no display, the cards show on your screen for a few seconds
AGENTSCREEN_INSTANCE=e2e cargo e2e reportissue # report_issue through MCP to the app, with a mock GitHub API and a test opener that writes URLs to a file: a report waits on the Bug Report Card and nothing reads GitHub or opens before the click; Show Report grows the card; one Open on GitHub opens one form; later reports are checked and still wait; an open match is a duplicate; Turn Off reads nothing; fileReport refuses another repository's form; restarts the e2e instance with the mock and again without it; captures the card; no display
AGENTSCREEN_INSTANCE=e2e cargo e2e spacescard  # the Spaces card through debugShow, in English and Chinese: it drops at the Help Card's width, both buttons fit, Not Now hides it and a preview marks nothing as seen; it never opens System Settings; no display, the card shows on your screen for a few seconds; captures it under target/e2e

# release: self-update and the release bundle
SPARKLE_ED_KEY_FILE=<key file> cargo e2e selfupdate   # a release build updates itself through Sparkle (ADR 0012): 0.0.1 under a test bundle id, with a feed on 127.0.0.1 naming a signed 0.0.2 DMG, downloads it, holds it while an Agent Display is open and installs it in place once the display ends; builds the release bundle; 1 display

# performance: what displays, launches and input cost, in numbers
AGENTSCREEN_INSTANCE=e2e cargo e2e timing      # how long create_display and launch_app take
AGENTSCREEN_INSTANCE=e2e cargo e2e load        # with no displays, then LOAD_DISPLAYS (12) showing Chrome pages, or the Electron fixture's when Chrome is yours: CPU of WindowServer, replayd and Agent Screen, how late a plain AppKit app runs, and every agent typing and taking its screenshot at once; LOAD_SECONDS; AGENTSCREEN_DISPLAY_HZ and AGENTSCREEN_DISPLAY_SCALE (1 or 2) set the test build's display mode
AGENTSCREEN_INSTANCE=e2e cargo e2e perf        # what agents and you wait for, over ROUNDS rounds: a new and a reused display, launching Calculator, clicks, screenshots, window states, display changes, the test app's main-thread stalls and how late a plain AppKit app runs meanwhile; JSON in target/e2e/perf. Two agents measuring at once wrap each run in `/usr/bin/lockf /tmp/agent-screen-perf.lock env AGENTSCREEN_INSTANCE=NAME cargo e2e perf`, so runs never overlap
AGENTSCREEN_INSTANCE=e2e cargo e2e changecost     # how long every window on the Mac stops drawing when a display is added and removed, by Core Animation and by a main thread; the test build's AGENTSCREEN_NO_PARK, AGENTSCREEN_MAX_PIXELS=fit, AGENTSCREEN_DISPLAY_SCALE and AGENTSCREEN_DISPLAY_HZ compare choices; 1 display
AGENTSCREEN_INSTANCE=e2e E2E_NOW=1 cargo e2e flash  # TextEdit launched again RUNS times (15): how long each new window shows on your screen before it moves, with the distribution; TextEdit must not be in use
cargo test -p agent-screen --bin AgentScreen scan_bench -- --ignored --nocapture  # read-only: what each window-list scan, put_away and its Accessibility reads cost against the window count on this Mac, p50 and p95 over BENCH_ROUNDS (40); no display, nothing moves

# tools, which cover no area
AGENTSCREEN_INSTANCE=e2e cargo e2e stop        # quit a test instance a stopped script left running
cargo e2e demo        # records the README's demo beside your Agent Screen, as the instance `demo`, and writes docs/media/demo.gif; needs ffmpeg
AGENTSCREEN_INSTANCE=e2e cargo suite --changed  # runs the scripts that cover a change; see above
```

Test scripts count the displays they make in `/tmp/agent-screen-test-displays`. `E2E_DISPLAYS_PER_HOUR=N` makes `createDisplay` fail in the script past N in an hour; there is no limit by default. About 60 displays in 11 minutes froze this Mac once, so compare builds with few rounds rather than loops.

The scripts live in `tests/e2e/src/bin`, one file each, with the helpers they share in `tests/e2e/src/lib.rs`. `cargo e2e` is an alias in `.cargo/config.toml` for `cargo run --quiet --package agent-screen-tests --bin`. The Swift helpers they call (`probe`, `hid`, `flash`, …) are in `tests/e2e/tools` and build into `target/e2e` on first use.

Every script shows a sign (`tests/e2e/tools/overlay.swift`, started by `run` in `lib.rs`). Its badge sits in the bottom-right corner of your screen: the real screen with the front app's window when the script starts, or else the one with the pointer. Agent Displays and AeroSpace's closet never get it. While the script prepares, the badge says "preparing, you can keep working / 准备中，可以继续操作", and you keep using the Mac: the build of the test app and of any Swift helper or fixture app in `tests/e2e/tools` whose source is newer than its binary, the app's start and the script's own setup.

Only two kinds of script count down: those that move your pointer, take your keyboard or input source, mute your sound or put windows, alerts, cards or focus on your screen (`.hands_off()` in `tests/e2e/src/manifest.rs`), and those that need you to act during the run (`.user_acts(text)`). The count shows from 3 in the middle of every real screen with the script's name, in orange, with "don't touch the mouse or keyboard / 请勿操作鼠标和键盘" or the script's own instruction, such as "Keep typing in your Dia window / 请在你的 Dia 窗口里继续打字". It comes right before the script acts: when it calls `countdown()` after its setup, or else at its first real input (`hid`, `own_input_now`), `create_display`, `launch_app` or `debugShow`, whichever comes first, once per script. After a hands-off count the script watches for your mouse and keyboard, and says so if you used them. Every other script stays on Agent Displays and the e2e instance: no count, nothing in the middle of the screen, no wait for you to stop and no watch for your input, only the badge saying "running, you can keep working / 运行中，可以继续操作". A change to what a script does to your screen changes its flag too.

The badge shows the script's name and each `check` label as it passes (✓) or fails (✗), and any step a script names with `sign_step`. At the end it shows the result: green "全部通过 / all passed" with the count of checks, red "N 项失败 / N failed" with the first failing label, or grey "跳过 / skipped" with the reason, and "可以操作了 / you can use the Mac" below. It goes 3 s later, 6 s after a failure. An error, a panic and `skip()` end it the same way. It is a non-activating panel of an accessory process that ignores the mouse, so it never takes focus or a click, and it is one per process however many threads a script runs. `capture` and `hid hover` take it off the screen while they capture, so pictures of any screen never show it. `E2E_NO_SIGN=1` turns it off, for batch runs.

With `E2E_ABORT_ON_INPUT=1`, a run you touch stops acting: once the script sees your mouse or keyboard, each later click, key, launch, new display and real input it sends fails at once, so it ends through its usual cleanup. Use it when a run starts while you seem away.

`run` also watches your screen for the whole script (`tests/e2e/tools/sighting.swift`). Every 10 ms it lists the windows on your displays, every display but Agent Displays and AeroSpace's closet, and keeps those of the test's processes: the script's descendants, anything whose executable or command line is in this checkout (`target/e2e` tools and apps, fixtures, throwaway browser profiles), and any app that started after the script did, outside `/System/Library` and `/usr` and other checkouts. The sign and the test app's own windows (Peek, cards, the Viewer, Settings) don't count. The script ends with the check "nothing the test started showed on your screen", which lists each window with its owner, title, frame, when it showed and for how long, and fails for any of them. `target/e2e/sightings-<script>.jsonl` keeps the list. A script may allow an owner's windows for some milliseconds with `allow_on_your_screen(owner, ms, why)`, only for a window macOS shows before Agent Screen can move it or one the script puts there on purpose, and says why in the call. The time counts by the wall clock, so a window over its allowance while the 1-minute load average is above 4 (`IDLE_LOAD`) is listed as not judged rather than failed; a window with no allowance fails at any load. `E2E_NO_SIGHTING=1` turns the watch off.

`robust`, `timing` and `shared` skip when TextEdit is already open, `openpanel` when Preview is, and `browsers` when Safari is, since it may be yours. `robust` and `timing` launch TextEdit, whose new windows can show on your screen for a frame or two. `robust` starts 3 s after you stop using the mouse and keyboard; `E2E_NOW=1` skips the wait.

`timing` on an M-series MacBook with a second monitor and AeroSpace ignoring agent displays, two debug-build runs on 2026-10-12 at load average 33 to 50. This Mac rarely drops below 20, so the numbers include that contention:

|                                    | median          | p90             |
| ---------------------------------- | --------------- | --------------- |
| `create_display`                   | 884 to 913 ms   | 1040 to 1317 ms |
| `launch_app` TextEdit, not running | 1035 to 1496 ms | 1237 to 1629 ms |
| `launch_app` TextEdit, running     | 585 to 598 ms   | 673 to 1617 ms  |

`create_display` breaks down in the debug log as: macOS creates the virtual display in 330 to 510 ms; WindowServer accepts its position on the first try, in 3 to 88 ms; the AeroSpace check adds 10 to 30 ms. The table's runs also lost 100 to 400 ms to the main thread, busy with what a new display sets off. Since 0.1.12 Agent Screen makes the display on a background thread, so Peek and the Viewer keep drawing, and parks it right after: the next run, at load 27, gave a 771 ms median and 1093 ms p90, with parking done on the first try every time. macOS's creation time is the floor.

`cargo e2e flash` measures how long a running app's new window shows on your screen before it moves: 29 ms median, 55 ms p90 and 138 ms at most over 30 launches of TextEdit. Pressing the app's menu item, a catch on its own thread, and making the app's window on the display its main window first didn't change it; hiding the app made it worse, 341 ms median. A file that opens after the 4 s turn, forced with `FILES=1 AGENTSCREEN_RUNNING_TURN_MS=0` in a debug build, shows longer: 64 to 86 ms median and 189 ms at most over three runs of 15 on 2026-10-12, at load average 15 to 30. A file opened within the turn showed for 0 ms median and 43 ms at most.

Most of a cold launch is TextEdit starting. These are the numbers with AeroSpace ignoring agent displays, which makes Agent Screen skip AeroSpace entirely, as without AeroSpace. Under stock AeroSpace each step also waits for AeroSpace to answer: `create_display` measured 1204 ms median and `launch_app` on a running app 1244 ms before these changes.

With AeroSpace running, a window counts as placed only once AeroSpace files it under the workspace it shows on the display: it can accept a move for a window it hasn't registered yet and then lay the window out in your workspace. `robust` passed 10 of 10 runs in a row after that change. On 2026-10-12, at load 40 to 80, it passed 9 of 10: in the tenth TextEdit took longer than the cold-start wait and the checks after it failed. Loop it to check a fix for flakes:

```sh
for i in $(seq 10); do AGENTSCREEN_INSTANCE=e2e cargo e2e robust | tail -1; done
```

`AGENTSCREEN_INSTANCE=e2e` runs the debug app as a second instance with its own socket (`control-e2e.sock`) and display serials, so your Agent Screen and its displays keep running. Those tests send input to app processes, never to your pointer or keyboard. `takeover` also keeps the Viewer off your screen: `debugShow` with the surface `stage` makes one of the test's displays stand in for your screen, and `debugViewerInput` makes clicks, key presses and drags (`kind` click, key or drag) inside the app, through the Viewer's own handler. A click with `key` 1 takes the keyboard as the user's click does. A key takes `shift` 1 and `command` 1 for those modifiers, `phase` `down` or `up` for one half of the press, and `repeat` 1 for a held key's repeat. `kind` shift with `down` 1 or 0 presses or releases Shift. A key or click takes `source` `layout` or `inputMethod` to stand in for the user's input source. A key takes `characters`, what it types, and `ime`, what the input method does with it: `pass`, `nothing`, `mark:TEXT`, `insert:TEXT` or `insertcommand:TEXT` (inserts, then asks for Return as a command), made through the view's own NSTextInputClient calls; its reply's `route` says what the key came to: the key itself (`raw`), composed text (`text`), composed text then the key (`textThenKey`), nothing yet (`inputMethod`), or waiting for the focus lookup (`held`), and `secrecy` what the Viewer knew of the focus when it routed the key. `kind` mark and commit, with `text`, make the input method's setMarkedText and insertText calls on the Viewer's view. `debugViewer` returns the marked text, the kind of input source the Viewer types with now (`source`: `layout` or `inputMethod`), whether the Viewer's input context is AppKit's current one (`inputContext`), the target's caret in the Viewer, whether a password field has the keyboard (`secure`), what the Viewer knows of the focus (`secrecy`: `unknown` until a lookup answers after the focus may have moved, then `secure` or `open`), how long the latest focus lookups took and how long held keys waited for them, in milliseconds (`lookupMs`, `heldMs`), each key press's final route by key code (`routes`), how many compositions a lookup dropped for a password field (`secureFound`), which a lookup in time leaves at none, the number of focus lookups asked for (`inspections`), and the lookups made on the main thread (`mainThreadLookups`), which should be none. `E2E_LOG=FILE` keeps the debug app's log.

`cargo e2e run` posts real pointer events, so it borrows your cursor. It starts 3 s after you stop using the mouse and keyboard, with no Agent Display open (`E2E_IDLE_SECS` changes the 3 s, `E2E_NOW=1` skips the wait). The sign shows what it waits for from the first moment, so you know it is about to begin. A script that sees your mouse or keyboard while it runs says so on the sign and in its result, since a failure may come from that. It puts the cursor, the front app, the AeroSpace workspace and the installed Agent Screen back. Name cases to run some (`cargo e2e run focus`): `scroll`, `strip`, `focus`, `permissions`. `focus` puts a stand-in app with a text field in front and checks that it stays the key window while an agent types: losing it ends the user's input method session. The permission case runs a copy under the bundle id `app.agentscreen.e2e-ungranted`, so it starts with no grants and never touches yours; what it checks ends where only a person can flip the switch. Captures go to `target/e2e`. `probe tap` (`tests/e2e/tools/probe.swift`) records real trackpad events for `hid replay`, which is how `tests/e2e/fixtures/trackpad.log` was made.

The scripts start `target/Agent Screen Dev.app/Contents/MacOS/AgentScreen mcp`, the pipe, and the test app serves the tools; `AGENTSCREEN_MCP="<binary> [args]"` picks another server, and `McpClient::start_v1` starts `AgentScreen mcp --v1`, which serves them in its own process as before the pipe. Quit Calculator after `smoke`: it marks the window to keep, and quitting the app would hand it back to your screen.

### Recording playback and pointer timelines

The menu bar icon's Recordings… entry opens a normal GPUI window. It lists
local MP4 files in `~/Movies/Agent Screen`; Refresh reloads the list.
Directory discovery and sidecar parsing run off the UI thread. Selection
and refresh generations discard stale asynchronous results. The list is
limited to 2,000 videos. Hidden files, directories and symlinks are excluded.
No sidecar can choose a media URL or execute an action.

`mac::playback::Player` owns one AVPlayer and AVPlayerItemVideoOutput. It
returns IOSurface-backed 420f CVPixelBuffers for GPUI's `surface` element.
AVPlayer supplies the media time for the image and pointer sample. It also
owns audio playback. Pause, forward/backward seek and repeated seeks use
that same player. Seek completions carry a generation; an old completion
cannot release a newer seek. No frame is exposed while a seek is pending.
Show Pointer only changes overlay visibility. It does not recreate the
player, change rate, seek, encode video or send input to any app.

`ui::pointer::playback_layer` reuses the current arrow drawing. Its position,
click press and ripple are pure samples of media time. It has no live
DisplayId, shared live-pointer state or Instant-based animation. This keeps
pause, reverse seeks and toggles deterministic and leaves the style
replaceable. No system cursor replacement is involved.

New recordings keep the MP4 and the same-stem `.timeline.jsonl` file.
The sidecar begins with an `event: recording` header at schema version 1:

- `logicalSize`, `videoSize`, `videoScale` and `shotScale` describe points,
  video pixels and the screenshot-to-points conversion.
- `coordinateSpace: logical` and `pointerClock: recorded_duration` identify
  the pointer units and clock. Resolved points are recorded from the
  existing agent pointer path on that display, before gesture forwarding.
  They annotate the agent's requested point, not proof of input delivery or
  a button action. Their `t` comes from SCRecordingOutput's recorded media
  duration, not the tool call's completion or a playback wall clock.
- Pointer records contain `event`, `actor`, `visible`, `t`, `x`, `y` and
  `click`. `x` and `y` are recording-relative logical points. A current
  display-size change maps through normalized coordinates. The additional
  pointer records contain no text, keys or account fields. Existing action
  records retain their prior fields; they never drive pointer playback.
- `userPointerRecorded: false` means Takeover hides the unknown user pointer.
  A hidden pointer event marks its start. The producer checks the current
  Core display/Takeover state at each point, not a startup snapshot. Handing
  back control does not
  resurrect the previous agent pointer; the next agent point makes it visible.
- `completeAtEnd: true` requires a final `recordingEnd` with
  `pointerTimelineComplete: true`. Missing or failed completion disables the
  pointer, including a truncated file that ends on a valid JSON boundary.

Pointer/action writes use one buffered file per recording. No pointer write
occurs before the recording clock starts, after removal from the active
recordings map, or for an unrecorded display. New sidecars are owner-only and
use a unique recording stem. The reader caps each sidecar at 16 MiB and
100,000 event rows plus its header. Sidecars must be regular files; no-follow,
nonblocking open plus descriptor validation rejects links, FIFOs and devices.
It parses lines independently; any
malformed row, invalid coordinate, incompatible schema or limit violation
makes the pointer unavailable. Video playback remains independent. Old
unversioned JSONL stays readable as legacy data, but lacks reliable pointer
units and timing, so no coordinates are guessed.

The recorder asks ScreenCaptureKit for available codecs and MP4 support.
It requests HEVC when advertised, otherwise H.264 when available. Unsupported
configuration/start failures remain errors; it does not silently restart an
active recording or fall back on a permission/disk error. `recordStart` and
`recordStop` report `selectedCodec` (`hvc1` or `avc1`) and
`hardwareEncoderVerified: false`. The header records the same selection.
This is a requested codec, not proof of the encoder implementation. The
frame interval remains explicitly 1/30. Audio filtering and the passthrough
join remain unchanged. See [the codec research](research/efficient-screen-recording.md)
for hardware API limits and the bounded synthetic capability experiment.
No same-quality space or CPU improvement is claimed for ScreenCaptureKit.

Offline checks use synthetic sidecars and temporary files, not the user's
recordings:

```sh
cargo test -p agent-screen-model recording_playback
cargo test -p agent-screen --bin AgentScreen mac::playback
```

`apps/macos/tests/PlaybackProbe.m` is a headless test of the production
`native/Playback.m` bridge. It creates no NSApplication, window, display,
capture or input event. It checks a paused poster frame, 420f/IOSurface
buffers, native media-time advance, pause, forward/backward and rapid seeks,
end seeking and replay. For a generated silent H.264 fixture, from the repo
root:

```sh
media=$(mktemp -d)
helper=$(mktemp -d)
ffmpeg -hide_banner -loglevel error -f lavfi \
  -i testsrc2=size=640x400:rate=30:duration=2 -an \
  -c:v libx264 -pix_fmt yuv420p -movflags +faststart "$media/synthetic.mp4"
clang -fobjc-arc -framework Foundation -framework AVFoundation \
  -framework CoreMedia -framework CoreVideo \
  apps/macos/native/Playback.m apps/macos/tests/PlaybackProbe.m \
  -o "$helper/playback-probe"
"$helper/playback-probe" "$media/synthetic.mp4" 2
rm -rf "$media" "$helper"
```

The optional final argument is the fixture's expected duration in seconds.
Only use owned, silent synthetic fixtures for this probe. The H.264 and HEVC
10-second fixtures from the codec capability experiment also exercise this
bridge. Their decode/seek results do not prove ScreenCaptureKit encoding,
audio continuity or the GPUI controls' behavior.

GUI acceptance still needs separate permission. Check menu/open/close,
empty and populated lists, asynchronous selection, small/portrait video,
light/dark appearance, play/pause and dragging seek in both directions.
Toggle the pointer during video with sound and confirm no playhead or audio
interruption. Check old, missing, damaged and oversized sidecars, then a new
recording's media alignment and Takeover boundary. No GUI test, capture,
installation or restart is part of the offline commands above.
### Peek intent checks without UI

```sh
CARGO_INCREMENTAL=0 cargo test -p agent-screen-model peek::tests
CARGO_INCREMENTAL=0 cargo test -p agent-screen peek_shell
CARGO_INCREMENTAL=0 cargo test -p agent-screen status_button_down_and_up
```

The model uses a virtual monotonic clock. Native event values drive the same shell policy seams used by the status button, mouse monitor and hover callbacks. These checks do not construct a window or install an input monitor. Left-button down captures the current open/pin/close intent and invalidates hover timers; only a valid up commits it once. Keyboard, accessibility and `debugShow click` use logical activation without synthesizing a press.

The initial dwell and leave constants are 300 ms and 500 ms. The [research notes](research/hover-click-intent.md) distinguish NN/g's web-content recommendations from Apple's APIs and macOS app source. These are candidate values, not Apple thresholds or measured Peek latency. Pointer sampling runs every 100 ms to repair missed exit notifications, so actual dismissal can add detection, scheduling and animation time. Native event ordering, visual transitions and user preference still need separately authorized GUI checks.

### Conversation control and window authorization

```sh
cargo test -p agent-screen-model access
cargo test -p agent-screen-model model
cargo test -p agent-screen-mcp tools::tests
AGENTSCREEN_INSTANCE=e2e cargo e2e conversation
AGENTSCREEN_INSTANCE=e2e cargo e2e windowaccess
```

The offline tests exercise authorization scope, Takeover suspension, explicit
hand-back, revocation, exclusions and MCP argument validation. The `conversation`
script uses one empty Agent Display and separate MCP sessions to check chat
pause/continue, authorization status, direct user revocation and session isolation.
It does not launch apps or move user windows. Run it against this checkout's
build; an already running test instance may be older than the bundle just built.

Those checks do not prove real-window Handover, return-location restoration or
Viewer/Peek layout. `windowaccess` covers them with owned Field windows: a
stage session launches the user's window on a user stand-in stage and gives it up
with `debugUserWindow`, and the target session launches its own. It drives the user's Revoke and Take Back through the
`access-revoke` surface and `debugTakeBack`, and captures the Viewer (`access`)
and pinned Peek under `target/e2e/windowaccess-<lang>-*.png`. Each language is a
separate run with its own two displays; the app picks its language at launch.
Peek's hover hint and the Viewer's hover text with the relayed words need a real
pointer and are not captured. Do not use the user's working windows as fixtures.

### Input Queue control protocol

`inputQueue` is scoped to the connection that created the display lifetime. It takes `displayId` and `action`: `request`, `wait`, `status`, `withdraw` or `done`. `request` needs a stable `operation` token and a `reason`; repeating the token returns the newest request with it, a declined or completed one included. Only a token whose newest request was replaced or withdrawn starts a fresh request, and the old `requestId` keeps its stopped result. A connection holds at most 64 requests across the displays it owns, finished ones included, of the queue's 256; past that `request` fails and asks for `done`. `done` clears one display's requests, so a control connection with several displays calls it on each. An Agent Session has one display, so for it the two are the same. `wait` and `withdraw` need `requestId`; `done` refuses one, since it clears that owner's results. `timeout` is 0 to 60 seconds, default 60 for request/wait; timeout leaves the request queued. Responses expose only that owner's request details, plus the total waiting count. `done` withdraws that owner's pending requests and declares that participant done; it never completes another session's operation.

Complete queued drags have `executorAvailable: true`. A request moves through `queued`, `approved`, `running` and `completed`, or ends `declined` or `stopped`. Only `completed` means its events were sent and the loan released its input. Generic `input_queue request` calls only ask; they have `runnable: false`, even after approval. A split `mouseDown` also only asks: no press is held across calls. A whole drag without a background route waits up to 60 seconds for approval; once running, it waits through cleanup even if that deadline passes. A call that times out detaches its queued drag; `wait` or a same-token drag retry attaches it again. When a grant ends before a request ran, it reports `approval_lapsed` with a `next` hint instead of waiting for a card that will not return. A new request or a revocation asks again. Successful drags report `route`: `devtools`, `accessibility`, `placement`, `posted` or `real_input`. A `click` with `realInput: true` queues the whole click the same way, sends nothing in the background meanwhile, and reports `route: real_input` once it ran; after its call reads the result, the session is done unless it has more waiting, so the grant ends. Background routes remain first; only `realInput: true` bypasses them to ask for a loan.

`apps/macos/src/input_queue.rs` holds admission, scheduling and projection; `queue_adapter` compiles the same coordinator without GPUI. `Core` forwards owner lifetime, Takeover and disconnect changes. The shell shows the click-through Red Glow and the Input Bar (`ui/input_bar.rs`), runs one loan at a time, and acknowledges grant cleanup after restoration. `mac/real_input.rs` posts tagged HID events and observes untagged input through a listen-only HID tap; an unavailable or disabled tap stops execution. Each drag or click rechecks its saved window/display geometry and the window under each point; secure input or a foreground change stops it. Real input and Keyboard Borrow share a session mutex. Per-process gates serialize posted events, DevTools input and AX mutations with a real-input loan; unrelated processes remain independent. Real-keyboard operations are not routed through the queue. Native runtime checks are separate from the offline coordinator tests.

The Red Glow follows the outline of the screen's glass (`crates/model/src/screen_edge.rs`). Its rim and hairline are the outline stroked twice as wide and masked by the glass, so their outer side lies on the glass's edge. Under them, three layers with no content each cast the shadow of the outline stroked at a band's width, in a layer masked by the glass and rasterized once at a pixel a point, so only the bands' inner halves show. Live's breathing animates the opacity of that layer's parent, so Core Animation never draws the bands again. The bands, the rim, the state opacities and the alpha contract they are tuned to are constants in `crates/model/src/glow.rs`; `debugGlow` reads the contract from a capture of each glow window. The rounding of the 14- and 16-inch MacBook Pro panels was fitted to Apple's bezel images from [Apple Design Resources](https://developer.apple.com/design/resources/), whose screen opening is the glass. `tests/e2e/tools/edgefit.swift` checks an outline against one: it reports the largest gap between the line and the glass's edge and any overhang past it, overall and for each top corner and the notch, and the line's width, and writes an 8x overlay of the corners and the notch.

```sh
swiftc -O tests/e2e/tools/edgefit.swift -o target/e2e/edgefit
cargo run -q -p agent-screen-model --example screen_edge -- 3456 2234 1 3456 2234 1542 1912 64 > target/e2e/edge16.txt
target/e2e/edgefit "MacBook Pro 16.png" 402 303 target/e2e/edge16.txt 4 target/e2e/edgefit.png
```

The example's arguments are the screen's size, panel pixels per point, the panel's native size and the notch as NSScreen reports it; here the 16-inch panel at one point per pixel, whose bezel image has the screen opening at (402, 303).

### Debug control methods

The control socket accepts these methods in debug builds. `AGENTSCREEN_DEBUG=1` enables them in release builds too, except for `userStage`. Scripts can drive the UI without a real click.

| Method | Arguments and result |
| --- | --- |
| `debugTakeover` | `displayId` and `active` begin or end a Takeover. |
| `debugDoneSignal` | The user's input on `displayId` during a Takeover, as the Viewer reports it to the Done Signal watch (ADR 0027): `signal` `input` notes input `agoMs` ago, and `press` and `release` note a press going down or up then. Returns the signal that stands now in `current`, its `signalId`, and whether a press is `held`. The Viewer leaving or coming back goes through `debugShow` `viewer` and `collapse`. |
| `debugShow` | `surface` selects an action from the list below. Supply `displayId` where the action needs one. |
| `debugViewerInput` | Makes a click, key press, Shift change or drag through the Viewer's own handler, or an input method's marked or committed text. See the input parameters above. |
| `debugMoveWindow` | Moves the window named by `pid` and `windowId` to global `x`, `y`. |
| `debugHandOver` | Hands `windowId` over to `displayId`, as the Give menu does, which answers an open Help Request. With `gave` false it stands in for a drag, which doesn't. |
| `debugFocusUnknown` | `AGENTSCREEN_INSTANCE=e2e` only. `on` true makes the front app's focused window read as unknown to the input routes, as when the app doesn't answer in time; false ends it. |
| `debugFrontWait` | `AGENTSCREEN_INSTANCE=e2e` only. `ms` sets how long a click, key or type call that the user's front app blocks waits for that app to leave the front before it answers `input_pending`, and how long such an action waits before its display's card says so; 0 restores 30 s for both. |
| `debugPressDelay` | `AGENTSCREEN_INSTANCE=e2e` only. `ms` makes a click aimed at a pop-up wait that long on the input thread before its press, 5 s at most, so a script can close the pop-up after the click's first look; 0 restores none. `handoverpopups` uses it. |
| `debugEnhancedUi` | `AGENTSCREEN_INSTANCE=e2e` only. Answers `manual` and `enhanced`, the AXManualAccessibility and AXEnhancedUserInterface of the app `pid`. With `on`, sets AXEnhancedUserInterface first and says in `answered` whether the app took it. With `windowId`, `elements` lists the role, label and actions of each element in that window's page; `diapress` reads them. |
| `debugKeyHold` | what the last hold of the user's keys during a `launch_app` did: `events`, `keyDowns`, `ms`, why it ended (`end`), whether it went out (`sent`) and how many key downs were dropped (`discarded`), counts only; `diashared` checks it. |
| `debugPressCheck` | `on` false stops checking a press beside the user's window for its effect, true starts again; `sharedbrowser` times a press both ways. |
| `debugTakeBack` | Takes `windowId` back from `displayId`, as from the Viewer's Take Back menu. |
| `debugUserWindow` | Debug builds only. On this session's user stand-in stage (`userStage`), makes `windowId`, a window it launched there, the user's own: the stage forgets it, and the claim keeps AeroSpace off it. |
| `debugAnswerWindow` | Answers the display's Window Request with `give` true or false once it opens. Returns `answered`. |
| `debugAnswerHelp` | Answers the display's Help Request as the Help Card does: `answer` `continue`, `reply` with `text` (typed into the card's field, then Send), `later` or `takeOver`. With `via` `notification`, takes the notification's action path instead: `continue`, `reply`, `takeOver` or `open`, for the request `requestId` when given, as the notification carries it. Returns `answered`. |
| `debugLoanFocus` | Runs only an Input Loan's focus step on `windowId`: the window becomes main and its app frontmost, then the app that was in front comes back. Watches the window for `watchMs` (2000) and returns `before` and `after` frames, `came` (why the step failed, or null), `readyAtMs`, `movedAtMs` and `trips` (when and how often the window left its frame), `movedAfterReadyMs`, and `othersChanged`, the ids of other windows whose frames changed. Takes the front app. |
| `debugFront` | Records that macOS last named `pid` the front app. It does not activate the app. |
| `debugUserKey` | Records a user key press to `pid`, as the global key monitor does. |
| `debugDevtools` | Sends the DevTools command `method` with `params` through Agent Screen's pipe to `pid`, in the page `target` when given, and returns its `result`. |
| `debugAgentsActivated` | Returns what Agent Screen would do if the agents' browser instance `pid` came to the front by another app now, without doing it: `decision` (`Leave`, `GiveBack` or `GiveBackAndStartUsers`) and `agents`, whether `pid` is an agents' instance Agent Screen started. |
| `debugActivated` | Simulates the user bringing `pid` to the front for the window-location reminder. Returns the displays it named as `reminded`. With `user`, the Transit Display's path instead (ADR 0031): true as the user's Dock click, false as Agent Screen's own activation; with `observed`, as the user's presses noted just before read it (typing in an app is no gesture). Returns the windows sent home as `transit` and the reading as `front`. |
| `debugTransit` | `AGENTSCREEN_INSTANCE=e2e` only. The Transit Display (ADR 0031): `on` sets the experimental setting as Settings' row does, and off sends every waiting window home. Returns `on`, `displayId` (null when there is none), its Peek and menu `label`, and `windows`, each with `windowId`, `pid`, `from` (the Display Label it came from) and `home`, the frame it returns to. |
| `debugAgentReady` | Returns the agent the setup window says loaded the tools, as `agent`. |
| `debugCard` | Returns the Help Card's `width`, `highlighted` for whether a pending approval highlights the card, and each button's `[x, y, w, h]` from the card's corner at its last paint, only those the last render drew. `buttons` maps button ids to bounds, and holds the queue card's first request row as `input-request`. `queueHeight` is the queue card's content height at its last paint. `reply` is the reply field's `displayId`, `requestId` and `chars`, or null; `key` says whether the card's window is key, and `cardKeys` whether it may take the keyboard. `report` is the Bug Report Card's: `shown` (the report's id or null), `expanded`, whether Show Report shows the whole report, `pending`, `automatic`, `consent`, `relayConsent`, `reported`, and `free`, whether no Help Card or Peek holds its place. |
| `debugInputObserver` | `AGENTSCREEN_INSTANCE=e2e` only. `action: status` returns `watching` and the actual event tap's `enabled` state. `action: timeout` disables the retained tap and invokes the same handler as a macOS event-tap timeout. It never approves a request. |
| `debugIcon` | Returns the menu bar icon's `state`: idle, working, asking or setup, plus `askingCount` for pending approvals, the Autonomy Mode as `mode`, and `tint`, `red` in YOLO and null otherwise. `update` is the downloaded update its tooltip names, or null. |
| `debugUpdateReady` | A made-up update of `version` (default 0.2.0) is downloaded, as Sparkle hands one over (ADR 0012): the Update card shows once per version and the install watch starts. Its install only counts; the app never restarts. |
| `debugUpdateState` | Returns `available` (this build carries Sparkle), `pending`, the version waiting, `agentDisplays`, the displays agents use that Install and Relaunch reads, `installs`, the made-up installs run, and `card`, the Update card's state. `debugCheckForUpdates` checks the feed now without a window. |
| `debugDisplaysState` | The Displays window's snapshot: every online display's `class` (`user`, `ours`, `other-instance`, `closet`, `mirror-secondary`), vendor, model and bounds, the `tiles` it draws, the `counts` per class, `hidden`, and the `diagnosis` lines get_diagnostics carries, in English with no UUID and no name. While the window is open, `window` has its `preview`, whether How to Fix shows (`fix`), the number of `reads`, its `lines` in the UI language and its `buttons`; while it is closed the snapshot is read fresh and `window.open` is false. |
| `debugAutonomy` | Returns the Autonomy Mode (ADR 0025, ADR 0032): `mode`, `stored`, `allowUserDisplays`, `unrestricted`, `yoloEnded`, `sinceS`, `hotkey` (whether the Stop chord is registered), `kept` (Kept Window ids), `protected` (the resolved Protected Apps), `clients` (the agents' client bundles), `tracker` (each known window's `unusedMs` and `inUse`, and the hands: `idleMs`, `atRest`, `busy`, `yoloMayStart`, `interrupted`, `unrestricted`), `armedHold` (`armed`, `held`, and the `last` hold's counts), `grant` (the mode that opened the grant, or null), `waitingOn` (what the last look found for requests waiting for the mode), `savedFront` (the front app's pid the open grant puts back, or null), `debug` (the switches below) and `menu` (the menu's Autonomy items: `stop`, `title`, `modes`, `ended`, `userDisplays` and `unrestricted`). On the e2e instance only, `allowUserDisplays` (legacy `userDisplays` also accepted) and `unrestricted` booleans toggle the corresponding settings in `autonomy-e2e.json`, `holdFails` true makes the armed hold fail to start and `observerDown` true makes the input observer read as not running, until set false: a mode's grant then waits with `armedHoldUnavailable` or `observerUnavailable` and looks again by itself. `tickOff` true stops the once-a-second tick from driving the mode's attempts, so only its own re-look opens the grant. None of them sends input. `injectKey` (a keycode) with `requestId` hands the armed hold a key press and release as its tap would see the user's, posted nowhere, only while the hold is armed for a grant the mode opened and that request runs in it; `injected` says whether the hold `kept` it, or why it was `refused`. |
| `debugActivity` | `AGENTSCREEN_INSTANCE=e2e` only. Sets fields of the User Activity Monitor's sample, which decisions then read instead of the OS: `idleMs`, `activeWindow`, `pointerWindow`, `buttonDown`, `keyDown`, `composing`, `secureInput`, `locked`, `systemPrompt`, `mediaWindows`. `clear` true ends the override, and a window it stops naming is unused again at once. It sends no input. |
| `debugTurn` | `AGENTSCREEN_INSTANCE=e2e` only. Window Turn (ADR 0030): `idleMs` sets the idle line, 30000 by default, for a script that cannot wait 30 s. Returns `idleMs` and `slots`, each window's `windowId`, `holder` display, `turn`, `from` (the display it goes back to, or null), `waiters` and `moving`. It moves nothing. |
| `debugGlow` | Returns the Red Glow's `state` (`off`, `armed` or `live`) and `preview` (the same or null); `screens`, one per user screen, with `displayId`, `frame`, `visible`, `ignoresMouse`, `level`, `scale` (`u`) and `alpha`, the samples of `crates/model/src/glow.rs`'s `CONTRACT` read from a capture of that window alone, by place (`left`, `right`, `top`, `bottom`, `corner`, `cornerRight`, `notch` on a notched screen) and contract distance at scale 1, plus `centre`; `onAgentDisplays`, the glow windows on an Agent Display, a Spare or the closet, always 0; `rasterized` for the bands' layer and `animations`, the keys on its `pulse` layer. Live is read at the top of its breath: the breath stops for the capture. `alpha` false skips the captures. After `input-bar-stop`, `stopToOffMs` is how long the glow took to go and `restoreMs` how much of that cleanup spent putting the pointer and front back. |
| `debugStreams` | Returns each display's capture stream: `running`, `starting`, `misrouted` and `broken` (it showed another screen or macOS stopped it), `delivered` frames, `hasFrame` for whether Peek and the Viewer have a picture, `breaks` (restarts in a row since its last good frame), `repairs`, `fps` and `wants`. |
| `debugViewer` | Returns `frame` and `image` in screen points, `display` for the shown display, `takeover` for whether the user is in control of it, `ended` for its end reason (`end_display`, `disconnected`, `closed_by_user`, or null while live), `key` for whether the Viewer is the key window, `inputContext` for whether its input context is AppKit's current one, through which the input method composes, `give` and `takeBack` for the header buttons' bounds in points from the Viewer's corner, `letContinue` for the bounds of the header's Let the agent continue button likewise, while a waiting line shows, `giveMenu` for the Give menu (`open`, `display`, `loading` while it reads the minimized windows, `query`, every row with `windowId`, `app`, `title`, `minimized` and `pickable`, the window ids that match the search in `shown`, `selected`, its `frame` in global top-left points and `key`), and `misrouted` for whether its stream showed another screen. |
| `debugWebPreview` | Returns the loopback web server's `port`, `activeClients`, `activeFeeds`, `feedGeneration`, `encodedFrames` and `mainThreadEncodes`. |
| `debugRegather` | Returns the latest display change's regather: its `generation` and whether it is still `running` (#291). |
| `debugPanic` | Panics on the main thread after replying. This aborts the test app, and its next launch shows the crash card. |
| `debugMoveApp` | Move to Applications as the banner's button runs it, from the bundle `from` into the folder `to`, without opening the copy: `{moved}`, `{exists}` when `replace` is false and a copy is there, or `{error}`. `AGENTSCREEN_INSTANCE=e2e` only, and never into an Applications folder. |
| `debugResetHelper` | Starts Reset Permissions' helper for `bundleId` and `bundlePath`, waiting for process `pid`, and replies with its `steps`; the app doesn't quit. Refused unless the e2e instance has stand-ins in `AGENTSCREEN_TCCUTIL` and `AGENTSCREEN_OPEN`, and for any id Reset Permissions refuses. A named instance never runs the real tccutil: without `AGENTSCREEN_TCCUTIL` its Reset Permissions fails. |
| `debugRegisterPhone` | Registers a synthetic test phone (`phoneId`, `name`, `platform`, `width`, `height`, `isPhysical`, `available`, `statusNote`, `osVersion`) and replies with its `displayId`, so scripts can test `use_display` with phone, access cards, the Viewer and Takeover without hardware. Registering an id discovery also finds (`ios-mirror:default`) replaces that entry. |
| `debugPhones` | Every connected phone as agents see it (`phones`, with `samePhoneAs`), the ids Peek shows (`shown`, one per physical phone), the phone the Viewer shows (`viewerPhone`), and Peek's display tile width (`peekTile`) and each phone tile's (`peekPhoneTiles`). |
| `debugRemovePhone` | Removes a synthetic test phone registered by `debugRegisterPhone`. |
| `debugPhoneActions` | Returns the recorded actions executed on a synthetic test phone (`phoneId`). |
| `debugAnswerPhone` | Answers the pending Phone Access Request (`allow` true or false, optional `requestId`). |
| `debugPhoneTakeover` | Begins or ends a Takeover on `phoneId` (`active` true or false). |
| `debugQuit` | Quits the test app after replying. |

`debugShow` accepts these surfaces:

| Surfaces | Action |
| --- | --- |
| `peek`, `click`, `menu`, `hide` | Open Peek held, click the menu bar icon, open its menu, or hide Peek. |
| `icon-hover`, `card-hover` | Simulate pointer entry with `displayId` 1, or exit with 0. |
| `select`, `viewer`, `collapse`, `focus` | Select a display, open or close its Viewer, or take the keyboard. |
| `collapse-card` | Open the Viewer on `displayId`, take the display over and collapse the Viewer, which shows the Control Request card Agent Screen opens when you leave the Viewer during a Takeover (ADR 0027). |
| `marked` | Open the display's Viewer with "nǐ hǎo" marked by the input method, drawn at the target's caret, or at the last press in the Viewer. |
| `create`, `dismiss`, `dismiss-confirm` | Create a display, open Dismissal, or confirm the Dismiss sheet's current plan. |
| `displays-paused`, `allow-displays` | Record a display landing on the user's screen now, in this instance only, and open the menu with the pause and Allow New Displays; or choose Allow New Displays, which clears `bad-units.json` too. `displays-paused` exists only in debug-assertion builds. |
| `primary`, `give`, `take-back`, `help`, `display-menu` | Invoke the display's primary action, open its Give, Take Back or per-display context menu, or open it for help. A menu opens at the pointer, or at `x` and `y` in global top-left points. |
| `answer` | Confirm the Viewer's Dismiss sheet with `displayId` nonzero, or cancel it with 0. |
| `card-open`, `card-later`, `card-take-over` | Open the Help Card's display, put the card off, or take over its display. |
| `card-give`, `card-keep` | Answer a Window Request with Hand Over or Keep. |
| `card-continue`, `card-keep-control` | Answer a Control Request with Let It Continue or Keep Control. |
| `card-help-continue` | Answer the display's Help Request with the card's Continue. |
| `card-reply`, `card-reply-cancel`, `card-reply-long` | Open the Help Card's reply field or close it. Unlike the user's click on Reply, it leaves the keyboard with the user's app. `card-reply-long` opens it with a draft past the 2000-character limit, which shows its length. `debugAnswerHelp` types and sends a reply. |
| `give-search:TEXT`, `give-close` | Type TEXT into the open Give menu's search field, or close the menu as Escape does. |
| `card-give-window` | Open the Give menu from the Help Card's Give a Window button. A window picked there answers the Help Request. |
| `access`, `access-revoke` | Open the display's Viewer to inspect its window authorization, or revoke it through the user's action. Supply `displayId`. |
| `window-request` | Open a Window Request for no real window, with `app` and `title` for its card. `holder`, a Display Label, shows the card for a window another session holds; `place` `review` or `screen` says it is on a Review Display or the user's screen. `card-keep` ends it. |
| `waiting-line` | On this connection's live `displayId`, queue an action that has waited 30 s for the user to leave `app` (default Dia), whose call never waits, so it never runs: the display's card in Peek and the Viewer header say "Waits for you to leave Dia", with Let the agent continue beside it, as on a row of the Input Queue card (`debugCard` button `input-let-continue`) while `input-queue` shows it, and the menu bar count includes it. Its app is none, so the button runs nothing. The display's next click, key or type replaces it. |
| `input-queue`, `input-queue-approved` | On this connection's live `displayId`, enqueue a preview intent, which only asks, and show the queue card, optionally approved as Allow approves it. Only available with `AGENTSCREEN_INSTANCE=e2e`. Approval includes the shared test queue, so run only under the display lock. |
| `input-queue-menu` | As `input-queue`, for a menu item of an Electron app that needs a real click: the card names it, `app` (default Slack) and Go > Back. The request never runs. `AGENTSCREEN_INSTANCE=e2e` only. |
| `input-queue-drags` | On this connection's live `displayId`, enqueue `count` (1 to 3, default 3) preview drags across the display, then a click with `presses` (1 to 3) when given, whose calls never wait, so none runs, and show the card with their paths and the click's point. `AGENTSCREEN_INSTANCE=e2e` only. |
| `input-queue-running` | As `input-queue-drags`, then Allow, and show the second step as the running one on the card and the Input Bar until the grant ends. Nothing runs. `AGENTSCREEN_INSTANCE=e2e` only. |
| `input-queue-click` | On this connection's live `displayId`, enqueue a preview click with `presses` (1 to 3, default 1) in `app`'s window `title` (default WeCom, Chats), whose call never waits, so it never runs, and show the card with its point. `AGENTSCREEN_INSTANCE=e2e` only. |
| `input-queue-allow` | Allow for what waits now, without adding a request, as the user's click does: an approved drag then runs with the real pointer. `AGENTSCREEN_INSTANCE=e2e` only. |
| `input-queue-decline` | Not Now for the current batch, without adding a request. `AGENTSCREEN_INSTANCE=e2e` only. |
| `input-bar-stop` | Press the Input Bar's Stop, which ends the grant as the user's click does, or during a Keyboard Borrow stops its keys. `AGENTSCREEN_INSTANCE=e2e` only. |
| `glow-live`, `glow-armed`, `glow-off` | Preview the Red Glow on every user screen, Live or Armed, with no input armed, or end the preview. A preview ends by itself after 10 s; the real state wins when it is stronger. |
| `setup-autonomy` | Open Settings at the Autonomy row. |
| `setup-displays` | Open Settings, where Agent Displays' row sets the side they park on. `AGENTSCREEN_INSTANCE=e2e` only. |
| `displays-left`, `displays-right` | As a click on that segment of Settings' side row, without opening Settings: displays not in use park on that side at once. Answers `side` and `changed`. `AGENTSCREEN_INSTANCE=e2e` only, which keeps its side in `park-side-e2e.json`. |
| `displays`, `displays-close` | Open the Displays window with the real displays and Universal Control's stored link, without activating the app, or close it. |
| `displays-ok`, `displays-closet-link`, `displays-agent-link`, `displays-offline-link`, `displays-edge-held`, `displays-mirror`, `displays-fix` | Open the Displays window with made-up displays and a made-up stored link: linked to your screen, to AeroSpace's hidden display, to an Agent Display, to a display that isn't connected, no link with an Agent Display holding the right edge (Park on the Left shows), a mirror set as one tile, or How to Fix for the closet link. Nothing reads or writes real settings. No surface presses Open Displays Settings, which opens System Settings on your screen. |
| `autonomy-ask`, `autonomy-auto` | As a click on that segment of the Autonomy row. |
| `autonomy-user-displays-on`, `autonomy-user-displays-off` | Toggle "Allow agents on your screens" on or off (ADR 0032). |
| `autonomy-unrestricted-on`, `autonomy-unrestricted-off` | As a click on No restrictions' button (ADR 0032): on shows its confirmation and changes nothing yet, off turns it off at once. Answers `unrestricted` and `unrestrictedConfirming`, as the next two do. |
| `autonomy-unrestricted-confirm`, `autonomy-unrestricted-cancel` | The confirmation's Turn On and Cancel. Confirm fails while no confirmation shows. |
| `autonomy-yolo` | As a click on YOLO: shows its confirmation. Answers `mode`, `changed` and `confirming`, as the next three do. |
| `autonomy-yolo-confirm`, `autonomy-yolo-cancel` | The confirmation's Turn On YOLO and Cancel. Confirm fails while no confirmation shows. |
| `autonomy-stop` | As the Stop chord, ⌃⌥⌘.: ends what the mode runs and gives Ask. |
| `autonomy-lock`, `autonomy-sleep` | As the screen locking or the Mac sleeping, for the end of YOLO, which No restrictions outlasts. Locks nothing. |
| `window-wait`, `window-wait-give`, `window-wait-keep` | On `displayId`, the waiting Window Request's line in Auto, or a preview for `app` (window 0, which nothing moves) when none waits; then its Hand Over or Keep. Answers the line. |
| `transitTile`, `transitSetting` | Open Peek held, where the Transit Display is the last tile, or Settings, whose Agent Displays section ends with its row (ADR 0031). Both answer what `debugTransit` answers. |
| `turn-line` | Return `displayId`'s Window Turn line on its tile in `line`: who waits for its window, or where its window is for now; null when none. |
| `hands-wait`, `hands-wait-continue` | On `displayId`, preview the "Waiting for your mouse" line, or press its Let the agent continue, which is the user's Allow. |
| `input-bar-keyboard` | Show the Input Bar as during a Keyboard Borrow on `displayId`, naming its agent, with no keys going and no glow. `input-bar-stop` or the bar's Stop ends it. `AGENTSCREEN_INSTANCE=e2e` only. |
| `report-card`, `report-card-open`, `report-card-later`, `report-card-more` | Queue a bug report from no agent and show the Bug Report Card, or press its Open on GitHub, Not Now or Show Report for the report it shows. A previewed report opens nothing and gives no consent; a report an agent filed opens its form, and only that one. `debugCard` returns `report`: the report shown, whether it is expanded, how many wait, the setting and the consents. |
| `crash-card`, `crash-card-report`, `crash-card-dismiss` | Show the crash card with a sample panic, as at the launch after a crash (issue #379), or press its Report… or Dismiss for the crash it shows. Report… puts the crash on the Bug Report Card, redacted, and opens nothing; a preview's crash is on no disk and its report opens nothing. `debugCard` returns `crash`: whether the card shows, whether a crash waits, whether it is a preview, and the record. Its `report` also has the shown report's agent, title and body. |
| `resumed-card`, `resumed-take-over`, `resumed-ok` | Show the Resumed card for `displayId` (ADR 0027), as when its agent ended a Takeover after a Done Signal, with a sample reason, or press its Take Over, which opens the display in the Viewer and takes it over, or OK. `debugCard`'s `resumed` says whether it shows, for which display, and the agent and reason. |
| `update-card`, `update-card-restart`, `update-card-later`, `update-menu-restart` | Show the Update card for a made-up 0.2.0 that never restarts the app (ADR 0012), or press its Restart to Update (Restart Anyway after it warned) or Later, or pick Restart to Update in the menu. While agents use displays, the first Restart to Update warns in one line and the second installs; with none it installs at once. A made-up install only counts. `debugCard`'s and `debugUpdateState`'s `update`/`card` say whether it `shown`, the version `showing`, the version last `told` and whether it `warned`. |
| `spaces-card`, `spaces-card-later` | Show the Spaces card, as when every display first shares one macOS Space ("Displays have separate Spaces" off), and its row in Settings, or press its Not Now. A preview marks nothing as seen, so the real card still shows once. Its Open Desktop & Dock (`debugCard` button `spaces-open`) opens System Settings on your screen, so no surface presses it. |
| `report-card-off`, `report-card-on` | Turn agents' bug reports off, as the card's Turn Off does, or on again. |
| `recordings`, `recordings-close` | Open or close the independent recording library/player. No display is required. A debug build can use `AGENTSCREEN_PLAYBACK_DIR` for owned synthetic MP4/sidecar fixtures instead of the user's recording directory. |
| `setup-reset-confirm`, `setup-reset-failed` | Open Settings with Reset Permissions asking to go ahead in the Permissions section, or after it failed. Reset & Reopen does nothing in a preview. `setup-still-off` shows the stuck row's Reset & Reopen… button. |
| `setup-temp-location`, `setup-temp-location-replace`, `setup-temp-location-copying`, `setup-temp-location-failed` | Open Settings with the Move to Applications banner as from the disk image: idle, asking to replace a copy already in Applications, copying, and failed. Its buttons only change the preview's step; nothing is copied. Done ends the preview. |
| `settings`, `setup`, `setup-close`, `setup-waiting`, `setup-still-off`, `setup-tab` | Open Settings, close it, or preview its waiting state with both permissions missing; `setup-still-off` adds the note for a switch that is on while macOS still says no; `setup-tab` moves the keyboard to the next button, as Tab does. `settings` and `setup` are aliases. |
| `assist-screen`, `assist-ax` | Open the Screen Recording or Accessibility pane and its helper. |
| `grant-screen`, `grant-ax` | Press the setup window's Turn On for Screen Recording or Accessibility: ask macOS, which lists Agent Screen, then open the pane and its helper. |
| `assist-preview`, `assist-preview-unlisted`, `assist-preview-still-off`, `assist-hide` | Show the helper preview, preview an app absent from the permission list or one whose switch is on while macOS still says no, or hide the helper. |
| `pretend-screen-off`, `pretend-ax-off`, `pretend-clear` | Make the UI act as if Screen Recording or Accessibility were off, without changing the grant, or stop pretending. |
| `connect`, `wallpaper`, `quit` | The menu's Connect Agents: open Settings and connect every detected client not connected yet, only in a build with test hooks and with `AGENTSCREEN_AGENTS_HOME` naming a temporary home (refused otherwise, so it never writes your configs); open Settings' wallpaper picker; or quit. |
| `setup-agents-connect:<id>`, `setup-agents-disconnect:<id>`, `setup-agents-connect-all` | A client row's Connect (or Fix Path) and Disconnect, and Connect All Detected, as a click presses them. They need a build with test hooks and `AGENTSCREEN_AGENTS_HOME` naming an absolute folder: Settings then reads and writes the clients' configs under that home instead of yours. Without it they refuse. |
| `setup-agents-mixed`, `setup-agents-prompt`, `setup-agents-prompt-done` | Open Settings with made-up Agents rows: one of each state (live, configured, configured with a restart, old path, unreadable config, not connected; more than five, so the window scrolls), or two configured clients with the test prompt waiting or done. Their buttons write nothing. Done ends the preview. |
| `stage` | Select the test display that stands in for the user's screen. `displayId` 0 clears the selection. |
| `userStage` | Supply the selected stage's user-display role to window ownership rules. Only debug-assertion builds compile this surface. |
| `phone-peek`, `phone-viewer`, `phone-request` | Open Peek with connected phones, open the phone Viewer for `phoneId`, or preview the Phone Access Request card on the Help Card. |
| `phone-card`, `phone-help-take-over`, `phone-help-continue`, `phone-help-later`, `phone-control-continue`, `phone-control-keep` | Show the Help Card for phones as it stands (an access, Control or Help Request), or press a phone Help or Control Request card's button for `phoneId`. |

`userStage` requires a selected, live stage owned by the same connection. Layout, capture and the independent sighting watcher keep the real hardware identity. Ending or releasing the stage, closing its connection, or changing the selected stage clears the role. Release builds contain no role override, even with `AGENTSCREEN_DEBUG=1`.

For click-level UI checks, run `codex exec` with Codex's `computer-use` server on the app `app.agentscreen.AgentScreen`. It clicks through the Viewer without moving your cursor. It cannot reach the menu bar item.

## Agent Pointer geometry preview

`ui/pointer.rs` remains the shared drawing entry for the Viewer and Peek. Its original cubic controls, stroke sizes, hotspot transform and aspect-fit geometry live in `crates/model/src/pointer_geometry.rs`. They add no clock or per-display state. The existing pointer animation remains in the shared drawing entry.

```sh
python3 -I apps/macos/scripts/preview-pointer.py --output /tmp/agent-screen-rounded-pointer-preview
cargo test -p agent-screen-model pointer_geometry::tests
```

The preview generator parses the production Rust control points and stroke constants directly. It writes `index.html` and `preview.svg` locally, records the source hash, and includes 18/24/32 logical-pixel canvases, light/dark content, clipping examples and preview-only hotspot guides. It imports no third-party cursor paths. Its sample accent and SVG paint are not a GPUI screenshot or an anti-aliasing test. Opening it in Orca needs no Agent Display or app replacement.

## Install a local build

`apps/macos/scripts/install.sh` builds a release app, quits any running Agent Screen, installs it as `/Applications/Agent Screen.app` and opens it. Debug builds in `target` don't touch the installed copy. An app started from a terminal borrows the terminal's privacy grants, so a build that works from the shell can still lack its own.

## Release

CI (`.github/workflows/ci.yml`) runs two jobs on every push and pull request. A Linux job checks formatting, the changesets and the website's media versions, and runs clippy and the tests of the model crate. One macOS 26 job runs clippy and the tests of the workspace. Pushes to `main` and `release` also build the release binary there and start it on macOS 15, so a symbol macOS 15 lacks fails before a release. A pull request runs one macOS job because GitHub sometimes assigns no macOS runner and cancels the job after 15 minutes: 8% of macOS jobs in November (`docs/research/ci-reliability.md`). `rerun-unassigned.yml` reruns a CI or Release run up to twice when every failed job carries GitHub's "not acquired by Runner" annotation. It never reruns when a step failed, nor a pull request's run once a newer push has its own run. Only `main` saves the Rust cache; pull requests and Release read it. Actions are pinned to commits.

`LSMinimumSystemVersion` in `apps/macos/resources/Info.plist` (15.0) is the one place the minimum macOS lives. `bundle.sh`, `release.sh` and the macOS jobs of CI and Release export it as `MACOSX_DEPLOYMENT_TARGET`: rustc writes it into the binary's `minos`, and the cc crate compiles `apps/macos/native` for it. Unset, rustc writes 11.0 and the cc crate compiles for the SDK (26.5), so clang links a macOS 26-only API without a warning. rustc doesn't tell cargo about the variable, so the build scripts of both binaries rerun on it, and a cached binary is relinked. `.github/scripts/check-deployment-target.sh`, run by `bundle.sh` and after CI's release build, fails when the variable, the runner of `starts-on-macos-15` or a binary's `minos` differs from the plist. To raise the minimum, change the plist, that job, the cask's `depends_on macos:` in `release.sh` and `actool`'s `--minimum-deployment-target` (`bundle.sh`) together.

Releases follow the changesets model, with [knope](https://knope.tech) (`knope.toml`):

1. With each change users will notice, add a changeset: `knope document-change` asks for the kind (patch, minor or major) and a summary, and writes `.changeset/<name>.md`. The single `[package]` in `knope.toml` uses the changeset key `default`, not the Rust package name `agent-screen`, and CI fails a changeset with any other key, since knope would leave it out of the release silently. Write the summary for users. CI warns when the app changes without one; tests and refactors need none.
2. Every push to `main` with changesets runs `prepare-release.yml`. It keeps one pull request, **chore(release): Agent Screen x.y.z**, open from the `release` branch: the version in the three `Cargo.toml` files and `Cargo.lock`, and a new `CHANGELOG.md` section from the changesets, which it deletes.
3. Merging that pull request runs `release.yml`, on its push to `main`, squashed or as a merge commit. Its first job releases when the push changed the version in `apps/macos/Cargo.toml` to one with no tag (`.github/scripts/release-decision.sh`). When a version on `main` has no tag and its release run has ended, that job fails on every later push until someone runs Release with "publish". The release then checks the Apple credentials first, then runs the checks, builds, signs and notarizes the DMG with `release.sh`, has knope tag `v<version>` and publish the GitHub release with the changelog section and the DMG, uploads `appcast.xml`, the feed installed apps read, with up to five tries, checks the downloaded DMG against the cask's sha256, and pushes the cask to `Fanzzzd/homebrew-agent-screen`. A release without `appcast.xml` fails its run. Re-run only the publish job of that run: its artifact holds the DMG that was released and the appcast signed for it. A run that rebuilt the DMG refuses to upload its own appcast, whose signature covers other bytes. `release.sh` refuses to sign with a Sparkle key whose public key is not `SUPublicEDKey` (`.github/scripts/check-sparkle-key.sh`).

Commits follow Conventional Commits, and pull requests merge by squash with the title as the commit's subject (`CONTRIBUTING.md`, Commits and pull requests). `pr-title.yml` checks the title with `.github/scripts/check-pr-title.sh`. knope reads no commit messages (`ignore_conventional_commits`): versions and the changelog come from changesets only. prepare-release skips a push whose commit starts with `chore(release): Agent Screen `, the squashed release pull request; after a merge commit it runs and finds no changesets.

Running **Release** from the Actions tab is a dry run: checks, signing and the DMG, kept as an artifact, and nothing published.

`release-credentials.yml` runs every Monday on Linux. It checks that every release secret is set, that Apple's Notary API accepts the App Store Connect key, that the Developer ID certificate opens with its password and has not expired (it warns 30 days ahead), that the Sparkle key's public key is `SUPublicEDKey`, and that both deploy keys reach their repositories. Apple refuses the key while an agreement in App Store Connect waits for the Account Holder, and emails only the Account Holder.

Its secrets live in the `release` environment, which the owner limits to `main`. They are the Developer ID certificate (`DEVELOPER_ID_P12_BASE64`, `DEVELOPER_ID_P12_PASSWORD`), an App Store Connect API key of the same team for notarization (`APP_STORE_CONNECT_KEY_P8`, `APP_STORE_CONNECT_KEY_ID`, `APP_STORE_CONNECT_ISSUER_ID`), `TAP_DEPLOY_KEY`, a write deploy key of the tap, `SPARKLE_ED_PRIVATE_KEY`, the EdDSA key that signs the update feed's DMG (ADR 0012; its public half is `SUPublicEDKey` in `Info.plist`), and, as a repository secret outside the environment, `RELEASE_DEPLOY_KEY`, a write deploy key of this repository: prepare-release pushes the `release` branch with it, so CI runs on that branch and its checks show on the pull request. To build a notarized DMG locally, store the key once with `xcrun notarytool store-credentials agent-screen` (see the top of `release.sh`).
