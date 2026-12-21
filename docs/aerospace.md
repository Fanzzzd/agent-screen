# Agent Screen with AeroSpace

Only for AeroSpace users. Without a window manager, nothing here applies. If you prefer OmniWM, see [docs/omniwm.md](omniwm.md).

Stock AeroSpace treats agent displays as monitors. It shows one of your workspaces on each new agent display, and it files an agent's new window in your focused workspace, so the window can pass over your screen for a frame or two before Agent Screen moves it. Agent Screen moves your workspaces back to the monitors they were on.

To stop this at the source, AeroSpace needs an `ignored-monitors` option, [proposed upstream](https://github.com/nikitabobko/AeroSpace/pull/2306). Until it lands, install our build of AeroSpace, which is AeroSpace plus that patch and the claim file.

```sh
brew tap fanzzzd/agent-screen
brew trust fanzzzd/agent-screen
brew uninstall --cask aerospace
brew install --cask aerospace-agent-screen
tccutil reset Accessibility bobko.aerospace
open -a AeroSpace
```

Your config stays as it is. Settings > Displays > AeroSpace shows **On** once this build runs: it carries the `aerospace-claims-v1` marker and reads Agent Screen's claim file, `~/Library/Application Support/AeroSpace/claims/<pid>.json`. The file names the displays Agent Screen made and the agents' windows on them, and AeroSpace leaves those alone. Agent Screen writes it again when you bring one of those apps to the front, so AeroSpace refreshes from the claims first.

An AeroSpace build that has `ignored-monitors` but no claim file shows **Set Up…** on that row instead. Press it, or add this line to your AeroSpace config yourself:

```toml
ignored-monitors = ['^Agent Screen']
```

macOS keeps Accessibility permission per app signature, so the old AeroSpace's entry doesn't work for this build. `tccutil reset` clears it, and macOS asks again when AeroSpace starts.

## What you install

The build follows AeroSpace's releases. Each one is built, tested and signed in [CI](https://github.com/Fanzzzd/AeroSpace/actions/workflows/agent-screen-release.yml). [Compare it with upstream](https://github.com/Fanzzzd/AeroSpace/compare/v0.21.3-Beta...agent-screen) to see the patch: 168 lines added and 20 removed across 26 files, most of them tests and docs.

## Going back

If you added the `ignored-monitors` line, remove it from your config first: stock AeroSpace doesn't know the option and refuses the config. Then:

```sh
brew uninstall --cask aerospace-agent-screen
brew install --cask nikitabobko/tap/aerospace
tccutil reset Accessibility bobko.aerospace
open -a AeroSpace
```
