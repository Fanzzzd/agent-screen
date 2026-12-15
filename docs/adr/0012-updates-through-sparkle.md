# Updates through Sparkle

Agent Screen had no way to update itself: users ran `brew upgrade --cask agent-screen` or downloaded a DMG when they happened to look. Fixes reached few of them.

Release builds embed Sparkle 2, the update framework most Mac apps outside the App Store use. `apps/macos/scripts/sparkle.sh` fetches a pinned version and checks its hash; `apps/macos/scripts/bundle.sh` puts `Sparkle.framework` in the release bundle and signs its parts under the hardened runtime. Agent Screen isn't sandboxed, so Sparkle's XPC services stay out. The development bundle carries no Sparkle and never updates.

## The feed

- `SUFeedURL` is `appcast.xml` of the latest GitHub release. `apps/macos/scripts/release.sh` writes it beside the DMG, and `release.yml` uploads it with the release. It names the DMG users download, its length, its EdDSA signature and the release's minimum macOS.
- The DMG is signed with an EdDSA key. Its public half is `SUPublicEDKey` in `Info.plist`, and the private half is the `SPARKLE_ED_PRIVATE_KEY` secret. Sparkle refuses an update whose signature doesn't match, and one whose code signature doesn't match the running app's.

## Channels

Settings' Updates row picks the feed: **Stable**, the default, or **Nightly**, builds of `main` that releases are promoted from (`agent_screen_model::update::Channel`). The choice is the `update-channel` record of the instance's store (ADR 0035), so the e2e instance never changes the user's. Sparkle asks the delegate for the feed before every check (`feedURLStringForUpdater:`): a script's test feed first, then the channel's. Switching to Nightly checks at once.

- Stable reads `appcast.xml` of the latest GitHub release, as `SUFeedURL` says.
- Nightly reads `appcast.xml` of the rolling pre-release tagged `nightly`, which `nightly.yml` rebuilds from `main` after CI passes on it, at least 3 hours after the last nightly. Sparkle checks every 4 hours, so a closer nightly would reach no one sooner. An hourly schedule builds a commit that fell inside the gap once the gap has passed, if CI passed on it. GitHub's latest release never points at a pre-release, so Stable users never see a nightly. That feed names the nightly and the latest release.
- A nightly is the next patch, the date and the run: `0.1.50-nightly.20261204.17` is what users see, and diagnostics, crash reports and `report_issue` name it with the channel. Sparkle 2 ignores everything from a `-` on, so `CFBundleVersion` and `sparkle:version` carry it as `0.1.50.nightly.20261204.17`, which Sparkle ranks above `0.1.49`, above earlier nightlies and below `0.1.50`. A Nightly install therefore moves to `0.1.50` the day it ships.
- A nightly has the release's bundle id, Developer ID and EdDSA key, so it updates in place and keeps the privacy grants. Going back to Stable keeps the installed nightly until a release ranks above it; Sparkle never downgrades.

## Promotion

A release ships only code that ran as a nightly for at least 2 hours. Seven releases shipped in ten days of December 2026, and nothing stood between a merge and users: 0.1.53 moved idle detection off the main thread, and 0.1.54 had to fix it 15 hours later, since the new thread asked WindowServer four times a second. Now the owner's Macs run Nightly, and a regression meets them first.

- Each nightly pushes an annotated tag `nightly-build/<version>` at the commit it built. The tagger date is when it published. Git can't keep `refs/tags/nightly` and `refs/tags/nightly/...` at once, hence the name. knope and `release-decision.sh` read only `v<version>` tags.
- `.github/scripts/check-promoted.sh` passes a release commit when some `nightly-build/*` commit differs from it only in what knope's release pull request writes: the `version` lines of `apps/macos/Cargo.toml`, `crates/*/Cargo.toml` and `Cargo.lock`, `CHANGELOG.md` and `.changeset/`. That nightly must have published at least 2 hours earlier.
- A release ships a nightly's commit, not `main`'s head. `main` moves several times a day, so a release pull request built on `main`'s head almost never matched a nightly that had run 2 hours, and stable could not ship. `prepare-release.yml` runs knope on the newest nightly of `main` that has soaked, has `main`'s version (no release since) and has changesets (`.github/scripts/release-nightly.sh`). The `release` branch is that nightly plus knope's release commit. It runs on every push to `main` and hourly, since a nightly soaks with no push to say so, and it leaves the branch alone while the nightly is the same and an open pull request has the branch's head. It reads `main` from origin, a dispatch runs only on `main`, a rebuild keeps a newer nightly the branch already carries, and a `pre-push` hook re-reads `main`'s version just before knope pushes, so no run moves the branch back to an older nightly or an old release.
- The pull request squashes onto `main` as usual: GitHub applies the branch's changes since its merge base, the nightly, so `main` gets the version, the changelog section and the deletion of the nightly's changesets, and keeps everything it gained since, including changesets added after the nightly. They wait for the next release. No ruleset change is needed: the main ruleset does not require a branch to be up to date.
- `release.yml` builds and tags the pull request's head, not the squash on `main`. `.github/scripts/release-commit.sh` walks `main` back to the commit that set the version, asks GitHub for the pull request merged as it and fetches `refs/pull/<n>/head`. knope tags `v<version>` at the checked-out commit, so the tag sits beside `main`, on the nightly's commit plus the release commit. A version set without a pull request releases `main`'s commit, which the check below must still pass. An existing `v<version>` tag is built again only when its manifest has that version, and checked unless its GitHub release exists.
- The release pull request's CI runs `check-promoted.sh` as `Promoted from a nightly`, and `release.yml` runs it again on the commit it builds.
- A security fix can skip the 2 hours: run Prepare release from the Actions tab with "skip_soak", which builds the pull request on the newest nightly at any age, merge it, then run Release with "publish" and "skip_soak". It still needs the nightly. Later runs of Prepare release keep the branch on that newer nightly. The PR check stays out of the required checks so that path stays open.

## When it installs

Installing replaces the app and restarts it. A restart ends every Agent Display and the agents' work on them (ADR 0004), so an update never installs in the middle of that work without the user's click.

- Sparkle checks at launch and every 4 hours (`agent_screen_model::update::CHECK_EVERY_SECS`), and downloads in the background (`SUAutomaticallyUpdate`). The daily check let a Mac run an old version for a day or more after a fix shipped; a Mac that slept through the scheduled check now hears of it at its next launch. Sparkle allows no interval under an hour, and six checks a day are one small file from GitHub each.
- Agent Screen takes the install from Sparkle. The Update card drops from the menu bar icon, in the Help Card's family, once per version (kept in the `update-told` record): "Agent Screen x.y.z is ready.", with **Restart to Update** and **Later**. It waits while the Help Card, the Resumed card, the Bug Report Card or Peek shows. Until the update installs, the status menu offers **Restart to Update to x.y.z…** and the icon's tooltip names the version.
- Restart to Update, on the card or in the menu, installs at once when no agent uses a display. While agents do, the card says in one line how many displays restarting ends, and **Restart Anyway** installs.
- The update installs by itself once no display has been in use for two checks 30 s apart. A display is in use while an Agent Session uses it (a Takeover too, and a Phone Display), while the user made it from Peek and hasn't closed it, while the Viewer shows it, and while it waits for review: restarting would close a Review Display's windows or hand them back onto the user's screen mid-work, and an app's save prompt could take their focus. A spare holds nothing. A Review Display left open no longer keeps an old version running unnoticed: the Update card, the menu item and the icon's tooltip ask the user to restart, and Restart to Update is their click. Agents' MCP servers reconnect after the restart; since ADR 0021 their pipes reconnect and the new app serves their tools.
- Quitting installs it too.
- **Check for Updates…** in the status menu shows Sparkle's own window. Its Install and Relaunch goes through Restart to Update: it warns on the card while agents use displays.

Only the user's own Agent Screen updates. A test or development instance doesn't, unless a script gives it a test feed with `AGENTSCREEN_DEBUG=1` and `AGENTSCREEN_UPDATE_FEED`.

## Consequences

- Homebrew's cask says `auto_updates true`, so `brew upgrade` leaves the app to update itself.
- 0.1.17 and earlier have no Sparkle: users update to the first version with it by hand, once.
- A release run that has to be finished after the DMG went up keeps the release's own `appcast.xml`, since a rebuilt DMG has another signature.
