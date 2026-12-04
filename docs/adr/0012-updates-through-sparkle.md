# Updates through Sparkle

Agent Screen had no way to update itself: users ran `brew upgrade --cask agent-screen` or downloaded a DMG when they happened to look. Fixes reached few of them.

Release builds embed Sparkle 2, the update framework most Mac apps outside the App Store use. `scripts/sparkle.sh` fetches a pinned version and checks its hash; `bundle.sh` puts `Sparkle.framework` in the release bundle and signs its parts under the hardened runtime. Agent Screen isn't sandboxed, so Sparkle's XPC services stay out. The development bundle carries no Sparkle and never updates.

## The feed

- `SUFeedURL` is `appcast.xml` of the latest GitHub release. `release.sh` writes it beside the DMG, and `release.yml` uploads it with the release. It names the DMG users download, its length, its EdDSA signature and the release's minimum macOS.
- The DMG is signed with an EdDSA key. Its public half is `SUPublicEDKey` in `Info.plist`, and the private half is the `SPARKLE_ED_PRIVATE_KEY` secret. Sparkle refuses an update whose signature doesn't match, and one whose code signature doesn't match the running app's.

## When it installs

Installing replaces the app and restarts it. A restart ends every Agent Display and the agents' work on them (ADR 0004), so an update never installs in the middle of that work without the user's click.

- Sparkle checks at launch and every 4 hours (`agent_screen_model::update::CHECK_EVERY_SECS`), and downloads in the background (`SUAutomaticallyUpdate`). The daily check let a Mac run an old version for a day or more after a fix shipped; a Mac that slept through the scheduled check now hears of it at its next launch. Sparkle allows no interval under an hour, and six checks a day are one small file from GitHub each.
- Agent Screen takes the install from Sparkle. The Update card drops from the menu bar icon, in the Help Card's family, once per version (kept in `update-<instance>.json`): "Agent Screen x.y.z is ready.", with **Restart to Update** and **Later**. It waits while the Help Card, the Resumed card, the Bug Report Card or Peek shows. Until the update installs, the status menu offers **Restart to Update to x.y.z…** and the icon's tooltip names the version.
- Restart to Update, on the card or in the menu, installs at once when no agent uses a display. While agents do, the card says in one line how many displays restarting ends, and **Restart Anyway** installs.
- The update installs by itself once no display has been in use for two checks 30 s apart. A display is in use while an Agent Session uses it (a Takeover too, and a Phone Display), while the user made it from Peek and hasn't closed it, while the Viewer shows it, and while it waits for review: restarting would close a Review Display's windows or hand them back onto the user's screen mid-work, and an app's save prompt could take their focus. A spare holds nothing. A Review Display left open no longer keeps an old version running unnoticed: the Update card, the menu item and the icon's tooltip ask the user to restart, and Restart to Update is their click. Agents' MCP servers reconnect after the restart; since ADR 0021 their pipes reconnect and the new app serves their tools.
- Quitting installs it too.
- **Check for Updates…** in the status menu shows Sparkle's own window. Its Install and Relaunch goes through Restart to Update: it warns on the card while agents use displays.

Only the user's own Agent Screen updates. A test or development instance doesn't, unless a script gives it a test feed with `AGENTSCREEN_DEBUG=1` and `AGENTSCREEN_UPDATE_FEED`.

## Consequences

- Homebrew's cask says `auto_updates true`, so `brew upgrade` leaves the app to update itself.
- 0.1.17 and earlier have no Sparkle: users update to the first version with it by hand, once.
- A release run that has to be finished after the DMG went up keeps the release's own `appcast.xml`, since a rebuilt DMG has another signature.
