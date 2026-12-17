# Security policy

## Supported versions

Only the [latest release](https://github.com/Fanzzzd/agent-screen/releases/latest) gets security fixes. A fix ships as a new release, through Sparkle's in-app update (the cask sets `auto_updates true`), the DMG and the Homebrew cask. Install the pending update, or update with `brew upgrade --cask agent-screen` or the latest DMG, before you report.

## Report a vulnerability

Report it privately. Don't open a public issue.

1. Open the repo's [Security tab](https://github.com/Fanzzzd/agent-screen/security).
2. Press **Report a vulnerability**. The report reaches only the maintainer.

Include:

- the Agent Screen version (`"/Applications/Agent Screen.app/Contents/MacOS/AgentScreen" --version`) and the macOS version
- what an attacker can do, and what they need first: a local account, a process running as the user, an agent connected through MCP, or a web page an agent opens
- steps to reproduce, or a proof of concept
- the parts of `~/Library/Logs/Agent Screen/displays.log` or Console output that show it, if any

The maintainer acknowledges a report within 7 days. After that, the maintainer tells you whether the report is accepted and the plan for a fix. Please keep the report private until a fixed release is out.

## Scope

Agent Screen runs with broad macOS grants, so these areas matter most:

- **Screen Recording and Accessibility.** The app holds both grants to show agent displays, capture them and act on their windows. A way to make it capture or act on the user's own screen, or on a window the agent doesn't own, is in scope.
- **The control socket.** `AgentScreen mcp` talks to the app over a Unix socket that only the user's account can open. Another account reaching it, a malformed message crashing the app or taking over its grants, a debug control method answering in a release build started without `AGENTSCREEN_DEBUG=1`, or one that changes state, plays the user's consent or sends input answering in a release build at all is in scope.
- **The Autonomy settings.** A signed release seals them with a key in the login keychain. YOLO is stored there too and stays on across restarts. A way for another process to give the next launch Auto, YOLO, Allow agents on your screens or No restrictions without the user's click in Agent Screen is in scope.
- **The MCP server.** One agent session can see and drive only its own display. A session reaching another session's display, or the user's input outside the Input Queue, Keyboard Borrow, a User Display the user opted in to, and the user's Autonomy Mode, is in scope.
- **Updates.** Sparkle installs only a DMG whose EdDSA signature matches `SUPublicEDKey` in `Info.plist` and whose code signature matches the running app's. A way to make it install anything else, from either feed (Stable or Nightly), is in scope.
- **Web Preview.** The app serves read-only display pictures on `127.0.0.1`, one random token per live display that expires when the display ends. A page reaching it without the token, a token outliving its display, or any input through it is in scope.
- **Phone Screens.** A session reaches a connected phone only after the user allows it on the Help Card. A session reaching a phone the user declined or disconnected, or input to a phone moving the Mac's pointer or focus, is in scope.
- **The state store and bug reports.** The app's state lives in a SQLite store in its state folder. `report_issue` redacts known secret patterns and waits on a card for the user's review before anything is sent. A report leaving the Mac without that review, or carrying what the redaction promises to remove, is in scope.
- **The ColorSync helper.** `agent-screen-colorsync` runs as root through a sudoers entry. Any way to make it do more than its one job is in scope.

Out of scope: what an agent does with the tools it was given on its own display, and macOS behavior that Agent Screen can't change, such as the private APIs it relies on breaking in a new macOS.
