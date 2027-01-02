<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/logo-dark.svg">
  <img src="docs/media/logo.svg" alt="" width="72">
</picture>

<h1>Agent Screen</h1>

<p><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></p>

<p><strong>Give every AI agent its own screen.</strong><br>
Agents run your real apps on separate virtual displays while you keep using your desktop. Watch from the side, or click straight in to take over.</p>

<p>
<a href="https://agentscreen.app">Website</a> ·
<a href="#install">Install</a> ·
<a href="https://agentscreen.app/download">Download</a> ·
<a href="docs/clients.md">MCP Clients</a> ·
<a href="docs/windows-beta.md">Windows Beta</a> ·
<a href="https://glama.ai/mcp/servers/Fanzzzd/agent-screen">Glama MCP</a> ·
<a href="docs/DEVELOPMENT.md">Develop</a>
</p>

[![Latest release](https://img.shields.io/github/v/release/Fanzzzd/agent-screen?label=release)](https://github.com/Fanzzzd/agent-screen/releases/latest)
[![CI](https://github.com/Fanzzzd/agent-screen/actions/workflows/ci.yml/badge.svg)](https://github.com/Fanzzzd/agent-screen/actions/workflows/ci.yml)
[![MIT license](https://img.shields.io/github/license/Fanzzzd/agent-screen)](LICENSE)

</div>

```sh
brew tap fanzzzd/agent-screen
brew trust fanzzzd/agent-screen
brew install --cask agent-screen
```

Or [download the notarized DMG](https://agentscreen.app/download) · Open Agent Screen and press **Connect All Detected** in Settings (see [Install](#install)).

![You work in your editor and spreadsheet while agents grab your pointer. Agent Screen moves each agent onto a display of its own, and your pointer stays put. One agent asks for help with a sign-in; you take over, sign in and hand it back.](docs/media/demo.gif)

<sub>An animation of Agent Screen's behavior, built from its interface and recordings of the repo's test sessions. More at [agentscreen.app](https://agentscreen.app).</sub>

With foreground computer use, your real mouse and keyboard are driven while an agent clicks. That means you stop working until it finishes. Agent Screen puts each agent session on a virtual display of its own and sends background input through SkyLight and Accessibility. Meanwhile you watch live from the menu bar.

**Early development (`0.1.x`).** Releases come out frequently on GitHub Releases, Homebrew, and Sparkle, and `main` can lead the latest DMG. Also see [CHANGELOG.md](CHANGELOG.md) and [Known limits](#known-limits).

| | Agent Screen | Foreground computer use (e.g. Claude) | Background host drivers (`cua-driver`, Codex App) | VMs (`Cua Spaces`, UTM, Tart) |
| --- | --- | --- | --- | --- |
| Keep your mouse and keyboard | Yes (background first; asks if an app needs the pointer) | No | Yes (supported apps) | Yes |
| Real apps, logins, VPN & local builds | Yes | Yes | Yes | Set up or teleport |
| Dedicated off-screen display per session | Yes (up to 4/session) | No | No (host desktop windows) | One VM each |
| Works with any MCP agent | Yes | Claude only | `cua-driver`: yes; Codex App: Codex only | Depends on runtime |
| Watch and take over | Menu bar Peek, Help Cards, Takeover | Watch your screen | Overlays / CLI | VM window |
| OS-level security sandbox | No (runs as your user) | No | No | Yes |

<sub>The background input recipe was ported from [trycua/cua](https://github.com/trycua/cua) (MIT). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).</sub>

## What it does

- **Virtual display per session.** Run agents across separate apps at the same time, up to four displays per session (sessions sharing one app take turns). Subagents share the display of their parent. On Mac, when an agent ends a display and its app passes to another display of the same session, late windows follow the app. Closing the display yourself stops that watch. Displays park off a top corner, away from your cursor. Google Chrome has a separate agent profile of its own, so your own browser stays untouched.
- **Arrange displays on Mac.** With Screen Recording permission, the Displays window shows a thumbnail of each desktop when you open it, return to it or change displays. The thumbnails stay in memory on your Mac. Drag the Agent Displays marker to the opposite top corner or click that corner to change where new Agent Displays park. To arrange your own screens, select one and click **+** or drag it. The thumbnail follows your pointer while an outline shows where it will snap. **Apply Arrangement** moves your screens and saves the layout. If the same screens return at the same sizes in a different arrangement, **Load Saved Layout** previews the last layout you applied.

- **Peek and Web Preview.** Hover over or click the menu bar icon and Peek shows every display live, or you can open the read-only `127.0.0.1` `preview_url` in a browser. Choosing **Stop Sharing** in the macOS menu bar stops the live picture in Peek and the Viewer and expires that display's Web Preview link. Close the display and create a new one to share again. Agents can record a display to MP4 in `~/Movies/Agent Screen`, with app audio and pointer playback.

- **Resize the Viewer on Mac.** Drag any edge or corner. Width and height change together to match the desktop or phone picture. The header and controls stay the same size. Resizing leaves the display resolution and the agent's control unchanged.

- **Viewer sidebar on Mac.** With two or more Agent Displays open, the Viewer lists them on its right, live, with each task’s name and who controls it. Click one to switch, or click its **×** to close that display. The button beside the collapse arrow folds the list away for a bigger picture and remembers your choice. **Close** then sits in the header and closes the display you are looking at. Browsing the list leaves the agents running. Your own screens never appear there.

- **Takeover and Help Requests.** Click into the Viewer and the agent waits. It resumes when you click **Let … Continue**, when you tell it in chat, or when it sees you finished its step. When an agent runs into trouble or needs confirmation, it drops a Help Request card under the menu bar.

- **Viewer clicks and drags.** Moving the pointer into the Viewer picture transfers the real cursor onto the Agent Display once while drawing a matching live cursor in the Viewer, so clicks, drags, sliders, pop-up menus and hover states work natively. When you pause over a background control that exposes its text field or link role to Accessibility, the Viewer can show the corresponding cursor without activating the app. Small movements within the same field or link keep the cursor shape steady. When you drag a title bar, the pointer keeps its usual speed. The window follows it at the Viewer’s scale and stays inside the Agent Display. Oversized windows can slide far enough to reach their edges. If you move less than three Viewer points while pressing, the button receives the release at the original click point. Left-clicking empty wallpaper in the picture leaves your desktop alone. Moving back out of the picture, crossing onto a covering window, or pressing `Cmd+Tab` or `⌃⌥⌘.` returns your cursor to the matching point on your screen.

- **Accessibility controls.** Agents can press buttons, choose menus and step sliders, and they can set supported closed pop-ups or web selects by name. Controls that are not supported, and drags between apps, fall back to background clicks or to the user-approved Input Queue.

- **Handover and turns.** You can drag windows onto a display, or grant a session authorization that you can revoke later. Windows you hand over come back when the display ends. On Mac, a window its app already closed counts as returned even if the app keeps it in memory. If you unplug the original monitor, the window returns to an available screen of yours. A window on an Agent Display you made in Peek counts as yours. An agent asks for it on a card or takes it as your Autonomy Mode allows. It goes back there only while that same display is open and no session holds it. When sessions share an app or window, they queue through Window Turn and App Turn. If an agent times out waiting to release a mouse button, it can retry `left_mouse_up`. Takeover or a new press also retries the release at the last point the app received.

- **Transit Display.** With the experimental **Returned Windows Wait in Transit** setting on, click an app in the Dock to bring its windows back. If only your returning windows remain on a session's display and no Transit Display exists yet, Agent Screen can reuse that display without moving the windows. The session loses access when it ends.

- **Optional phones.** In Peek, choose **Add Device** to look for phones and simulators. Until you add one, opening Peek does not scan for phones. An agent can request a one-time search with `use_display`. **Add & Allow** remembers the selected phone and grants this request. Future requests follow your Autonomy Mode. Previously detected local phones need adding once after upgrade.

- **Connection methods.** Expand **LAN · Tailscale · EraMesh** for network Android devices. Connect an address, then add the device. Routes with the same Android hardware serial appear together. For iPhone Mirroring, confirm the matching USB iPhone or add the window separately. The link expires with the window. **Manage** lets you switch routes or remove the device. Switching ends agent control. A dropped connection never transfers control to another route.

- **Supported phones.** Attach with `use_display` to an Android device or emulator, a USB iPhone, iPhone Mirroring or a booted iOS Simulator. The app bundles ADB and scrcpy. USB iPhones on iOS 27 or later use CoreDevice without Xcode. On earlier versions, use iPhone Mirroring if available. For iOS, agents use screenshots and coordinates. Android also provides a numbered element tree. Agents can tap screenshot coordinates directly. If an element number is stale, read the tree again before using that control. If the USB connection drops during attachment, the call reports the phone as unavailable. During an active CoreDevice session, plug the same iPhone back in within three minutes to resume. Input and screenshots are unavailable while disconnected. Android and CoreDevice can stream at up to 60 fps. Peek and the Viewer support direct touch and hardware keys.

- **Phone setup.** If a phone needs setup, open its tile in Peek. The Viewer shows the next step. **Copy for agent** puts an English troubleshooting request on the clipboard with the running build, connection method, OS version when available and setup stage. It leaves out device names, serial numbers, addresses and raw errors. Paste it into the agent conversation you choose. **Details > Copy details** includes the displayed instructions and original error, which may contain a network address. Check the text before sharing it.

- **App Notes.** Agents keep short notes on how to operate each app, by bundle id: which controls work in the background, shortcuts and workarounds. The next session gets the note with its first look at the app's window, so it skips the blind clicks. Built-in notes cover WeChat and WeCom. You can read, delete or reset every note in Settings > App Notes, and notes never hold messages, personal data or credentials.

- **Autonomy modes.** Settings has three modes: **Ask** is the default, **Auto** waits until a window has been idle for 2 min and your input for 5 s (showing a 400 ms armed warning where moving or typing cancels before input locks), and **YOLO** acts right away with a red glow on the screen edge. While input is locked during an active loan, pop-up hold, or keyboard borrow, stray mouse and keyboard input is discarded and `⌃⌥⌘.` unlocks immediately and stops back to Ask (with an 8 s automatic timeout). If macOS refuses to lock input or detach your mouse from the cursor, Agent Screen skips the action and tells the agent why. With none of your screens on, as with the lid closed, the glow has nowhere to show, so Agent Screen doesn't use your mouse and tells the agent at once.

- **Pointer return.** If you unplug a monitor while an agent uses your mouse, Agent Screen returns the pointer and any held clicks to the nearest point on a remaining screen.

- **Opt-in switches and keychain seal.** Settings has separate opt-in switches for physical screens and Protected Apps. In signed releases, the SQLite database where autonomy settings are stored is sealed with a key from your login keychain, so a shell script cannot raise them.

## Install

1. **Install.** Requires macOS 15 or later. You can use the Homebrew commands above (`brew trust` authorizes third-party taps), or you can [download the notarized DMG](https://agentscreen.app/download) into `/Applications`. Sparkle updates the app by itself when the app is idle, straight to the newest version. Restart to Update works at any time: Agent Displays and their windows stay as they are, and agents go on with them. If you choose **Nightly** in Settings (Updates), the app gets each build of `main` a few hours after it changes, the builds releases are promoted from; choose **Stable** there to go back at the next release.

2. **Grant permissions.** Open Agent Screen and allow **Accessibility** and **Screen & System Audio Recording**. macOS may separately ask about direct screen and audio access when capture starts. Agent Screen selects the Agent Display automatically, without the system window picker. Review that prompt yourself. If both permissions are on, leave them on.

3. **Connect clients.** In Settings > Agent you can press **Connect All Detected**, or you can run the command below:

   ```sh
   "/Applications/Agent Screen.app/Contents/MacOS/AgentScreen" mcp install
   ```

   This configures the [supported clients](docs/clients.md) it finds, including Claude Code, Codex, Cursor, Claude Desktop, Gemini CLI, OpenCode, VS Code, Zed, Kiro and LM Studio. It also sets up the bundled skill.

4. **Standalone skill (optional).** You can track it from GitHub, with `claude plugin install agent-screen --marketplace Fanzzzd/agent-screen` in Claude Code or `npx skills add Fanzzzd/agent-screen -g`, or you can paste [docs/agents/AGENTS.md](docs/agents/AGENTS.md) into `AGENTS.md` or `CLAUDE.md`.

**Try it.** Start a new session and ask: `"Use Agent Screen to open Calculator on your own display and work out 12 × 34."`

## MCP tools

| Area | Tools | Purpose |
| --- | --- | --- |
| Displays | `create_display`, `use_display`, `end_display` | Create up to 4 displays (`preview_url`), attach physical screen or phone, end |
| Windows | `launch_app`, `place_window`, `list_windows`, `set_disposition`, `window_access` | Launch apps, place or size windows, set Window Turn yields, authorize |
| One call | `operate` | Opens an app, runs the steps and returns the window in front; the tool agents start with |
| Screen & UI | `computer`, `get_window_state`, `act_on_element`, `wait_for_change` | Display actions, numbered accessibility trees, element actions, change waits |
| Control | `request_help`, `wait_for_control`, `request_control`, `input_queue` | Ask for help, coordinate Takeover handback, inspect queued approvals |
| Media & debug | `record_display`, `get_diagnostics`, `report_issue` | Record MP4 with audio, read build info, draft redacted bug reports |
| Memory | `app_notes` | Read and record per-app notes on what works, by bundle id |

Each session only drives its own display. Agents are guided in their use of the tools by the bundled [skill](skills/agent-screen/SKILL.md).

Tree comparisons stay in memory per connection and session. They store no screenshots. App Notes are shared tips saved by the app instance.

`computer` works from screenshots alone, even if the app exposes no controls. `act_on_element` normally returns an image and only the changed rows. It returns the current tree when there is no reliable comparison or the layout changes. On macOS, a newly detected menu can extend beyond the window, so the image shows the whole display. `read_text` leaves pending clicks and popup holds alone. Use `result: "state"` for a full read, `"changes"` for changes and a picture only when a menu opens, or `"none"` to skip both. Add `image: true` to `"none"` for a display screenshot without a tree read.

If the focused window leaves an Agent Display, keyboard input stops until the agent selects a window again. If the window closes, keys can return to another window of the same app on that display. When macOS opens a document as a tab in a window on another display, `launch_app` leaves that window in place and tries to close only the new tab.

## Known limits

- **Third-party virtual displays.** A display that shares Agent Screen's vendor ID but reports a different nonzero product ID stays in your display list. A matching product ID or an unknown one can still hide it. See [display identity and window managers](docs/display-identity.md).

- **Display mirroring.** If macOS mirrors a new Agent Display, Agent Screen releases it when it cannot check the saved arrangement or save the mirror history.

- **Private macOS APIs.** Relies on SkyLight and `CGVirtualDisplay`, so it cannot ship on the Mac App Store and future macOS releases may require patches.

- **Not a security sandbox.** Your real apps and login sessions are what the agents work against, because the agents run as your macOS user account. If you want OS isolation, use a VM, such as UTM or Tart.

- **Copy, paste, and undo.** `⌘Z` works in native Mac apps on an agent display. In web pages and Electron apps `⌘V` and `⌘Z` do nothing there, because their window does not have keyboard focus. `⌘A` selects all in both. Agents can't press `⌘C` or `⌘X`, which would replace what is on your clipboard. Where a field allows it they use `act_on_element` (`read_text`, `insert_text`) to read and insert text.

- **Input and windows.** The first click on an inactive window activates it. Canvas apps and games that filter per-process events may ignore background input. New windows in running apps appear on your screen for about 30 ms before they move. In tests that was 140 ms at most. While the screen is locked, input and screenshots are blocked.

- **Typing while an agent opens a menu.** macOS can send your keys to a menu on another display. Agent Screen briefly holds your input while it closes the menu. If the app stays unresponsive, held keystrokes may be lost to keep them from selecting a menu command.

- **Hover.** On an Agent Display, `mouse_move` triggers hover on web pages connected through DevTools. Moving off a page onto a toolbar or another window does not send a leave event to that page. In native Mac apps it triggers hover when the app started after Agent Screen. The pointer then rests there for up to 30 seconds, so the agent can use what the hover showed. Pages without a DevTools connection and apps that started before Agent Screen may need the system pointer. Tooltips don't open, because macOS would show them beside your pointer; an agent reads a control's tooltip text when the control has no name. Agent Screen leaves it in place.

- **Focus changes.** If an agent's app comes to the front, Agent Screen blocks stray clicks on its new windows and sends held keys only after it can confirm your window has focus again.

- **Context menus.** If a background right click fails on an Agent Display, Auto or YOLO can retry with your pointer and keep the app in front for 5 seconds idle (up to 8 seconds while typing) while the agent chooses an item. While the Red Glow is live, your keyboard and mouse input is locked and discarded (up to an 8-second dead-man timeout) so stray clicks cannot close the menu; press `⌃⌥⌘.` at any time to unlock immediately and stop. Manual Allow does not keep the menu open, so Agent Screen refuses this retry in Ask.

- **Stopped pointer actions.** When Agent Screen stops a click, drag or menu selection, it tells the agent which check failed. If a pop-up closes before the screenshot, Agent Screen still refuses a real click aimed at the reported pop-up so it cannot hit the window underneath. Once the agent receives a new screenshot of the whole display and the pop-up is gone from it, it can click there again, for example to reopen a menu from its button. A click aimed at a pop-up that has moved or changed size since the screenshot is refused too. If another window of the same app covers a click, the agent gets a reminder to dismiss any pop-up and check a fresh screenshot before retrying.
- **Drags and shared browsers.** Drags within one native app run in the background, from one of its windows to another too. Drags from one app to another and unsupported web drags wait in the Input Queue. Non-Chrome browsers that you are typing in defer conflicting clicks and keys until you switch away.

- **Spaces and window managers.** With "Displays have separate Spaces" off, desktop switches move agent windows onto the active Space. For a tiling window manager, use [AeroSpace](docs/aerospace.md), or [OmniWM](docs/omniwm.md) 0.9.7 or later with **External Claims** on (yabai is untested). After a display change you can get stutter, and then you run `AgentScreen colorsync setup`.
- **Permissions after an update.** Keep one copy in Applications and update it in place. A copy launched from another folder can get its own direct access reminder. If a reminder stays after the app quits, save your work and try signing out of macOS and back in. If Agent Screen itself reports a missing permission, open Settings → Permissions and follow the steps for that permission. Reopen the app if asked. Use Reset Permissions only if the app still reports a missing grant after you enable it and reopen.

## Privacy

- No telemetry. The app runs on your Mac, and Sparkle checks GitHub for updates at launch and every 4 hours. While a downloaded update waits, Agent Screen reads the same update feed every 4 hours and again before it installs. USB control on iOS or iPadOS 27 or later reuses a compatible Developer Disk Image already mounted on the device. When a mount is needed, Agent Screen looks for a compatible Xcode image (build `27B52` or later) or verified local files. It automatically downloads missing or damaged files from GitHub (`raw.githubusercontent.com`) or jsDelivr (`cdn.jsdelivr.net`). The full set is about 18 MB. Each file that passes its pinned SHA-384 check stays cached across retries. On each mount, Agent Screen sends the device's chip identifiers (including its unique ECID) and a one-time nonce to Apple's signing service (`gs.apple.com`) to personalize the image for that device.

- Agent Screen saves screen recordings and system audio on your Mac. Only your user account can open the local socket that connects your MCP client to Agent Screen.

- `get_window_state` returns accessibility text to your MCP client and, by default, a window image when available. Depending on its configuration, the client may send tool results to its model provider.

- `report_issue` removes known private patterns from the report. It also waits for you to review the draft, and nothing opens on GitHub until you do.

## Platforms and roadmap

- **macOS (available now).** Available via Homebrew or notarized DMG; see [Install](#install).

- **Linux (Beta).** The optional [desktop launcher](docs/linux.md#add-agent-screen-to-the-applications-menu) uses the Agent Screen name and icon. Runs each agent in a headless Wayland compositor (`sway`) with private D-Bus/AT-SPI2 buses, Web Preview, and a GPUI Desktop Viewer with live Peek thumbnails on GNOME, KDE, Sway, Hyprland, and X11. See [docs/linux.md](docs/linux.md) for setup, architecture, and Beta limits.

- **[Windows (Beta)](docs/windows-beta.md).** Open Agent Screen from the optional Start menu shortcut or the tray. Select a thumbnail in Peek to open the Viewer. Use **Give** and **Take Back** to move windows between desktops. The picture is read-only. **Pause Input** stops agent input while you inspect it.

## Docs and development

[CONTEXT.md](CONTEXT.md) (domain concepts) · [ARCHITECTURE.md](ARCHITECTURE.md) (architecture and trade-offs) · [docs/clients.md](docs/clients.md) (MCP clients) · [docs/linux.md](docs/linux.md) (Linux Beta) · [docs/aerospace.md](docs/aerospace.md) (AeroSpace) · [docs/omniwm.md](docs/omniwm.md) (OmniWM) · [docs/REPORTING_BUGS.md](docs/REPORTING_BUGS.md) (troubleshooting) · [CHANGELOG.md](CHANGELOG.md) (releases) · [llms.txt](https://agentscreen.app/llms.txt) / [llms-full.txt](https://agentscreen.app/llms-full.txt) (LLM reference)

To build from source, install Rust and run `apps/macos/scripts/install.sh`. To install or upgrade Agent Screen Dev separately, run `apps/macos/scripts/install.sh debug`. See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) and [CONTRIBUTING.md](CONTRIBUTING.md).

The project is MIT licensed ([LICENSE](LICENSE)). The background input recipe was ported from [trycua/cua](https://github.com/trycua/cua) (MIT). Android streaming bundles an unmodified copy of `scrcpy-server` (Apache 2.0). [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) has the notices.
