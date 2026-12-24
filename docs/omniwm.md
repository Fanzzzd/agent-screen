# Agent Screen with OmniWM

> [!WARNING]
> **Official OmniWM does not yet support External Claims, and recommendation of the temporary fork preview is paused.**
>
> On 2026-12-22, OmniWM maintainer `@BarutSRB` [commented on `OmniNull/OmniWM#1603`](https://github.com/OmniNull/OmniWM/pull/1603#issuecomment-7935680097) that he noticed issues including a "possibly critical crash" and plans to write the upstream implementation himself. Because [Fanzzzd/OmniWM `v0.9.6-agent-screen-preview.1`](https://github.com/Fanzzzd/OmniWM/releases/tag/v0.9.6-agent-screen-preview.1) is built from the exact same commit (`9e9befa9`) as `#1603`, Agent Screen has paused recommending it.
>
> No reproduction steps, stack trace, or crash details have been published yet, so this pause is precautionary. The maintainer-authored upstream implementation may also differ in protocol details, and Agent Screen will verify compatibility once upstream ships. Until then, use [AeroSpace](aerospace.md) or wait for official OmniWM support.

## Switching back to official OmniWM

If you already installed `v0.9.6-agent-screen-preview.1` and want to return to official OmniWM:

1. Quit OmniWM.
2. Download and install an official build from [OmniNull/OmniWM releases](https://github.com/OmniNull/OmniWM/releases), replacing `/Applications/OmniWM.app`.
3. Open OmniWM and re-grant **Accessibility** in System Settings if prompted.

## Paused temporary preview (not currently recommended)

> [!CAUTION]
> This temporary fork preview (`v0.9.6-agent-screen-preview.1`, macOS 26+ on Apple Silicon, commit `9e9befa9`) is paused following the maintainer's crash warning on [OmniNull/OmniWM#1603](https://github.com/OmniNull/OmniWM/pull/1603#issuecomment-7935680097). Do not install it for daily use; if you install it for testing, you do so at your own risk.

1. Quit OmniWM. Download `OmniWM-0.9.6-agent-screen-preview.1-arm64.zip` and
   `OmniWM-0.9.6-agent-screen-preview.1-arm64.zip.sha256` from the fork release.
2. In the download folder, verify the checksum. Continue only if it reports `OK`.

   ```sh
   shasum -a 256 -c OmniWM-0.9.6-agent-screen-preview.1-arm64.zip.sha256
   ```

3. Install the ad-hoc signed build, clear quarantine and open OmniWM.

   ```sh
   ditto -x -k OmniWM-0.9.6-agent-screen-preview.1-arm64.zip /Applications
   xattr -dr com.apple.quarantine /Applications/OmniWM.app
   open /Applications/OmniWM.app
   ```

4. Grant OmniWM **Accessibility** again in System Settings. In OmniWM, turn on
   **Settings > Advanced > External Claims**.
5. In Agent Screen, verify that **Settings > Agent Displays > Keep OmniWM Off
   Agent Displays** shows **On**.

## How it works

Agent Screen currently checks for the [`omniwm.external-claims` protocol](https://github.com/Fanzzzd/OmniWM/blob/feat/agent-screen-external-claims/docs/external-claims.md)
at `~/Library/Application Support/com.barut.OmniWM/external-claims/capability.json`.
After a rollback or restart, Agent Screen ignores this file if it predates
every running OmniWM instance.
If OmniWM is running and External Claims is enabled, Agent Screen waits for
OmniWM to acknowledge each display reservation before creation and each window
claim before moving the window. It confirms each display by ID and UUID.

Displays and windows go in separate claim files, each with its own producer ID.
A window that OmniWM cannot settle yet therefore never delays a new display.
OmniWM acknowledges no file with a window that Accessibility stops listing, such
as a pop-up its app hid. When the window file goes 500 ms without an
acknowledgement, Agent Screen keeps only the window or reservation it needs
there, and each other window returns when an action needs it. A third file, which
no action waits for, names every window throughout, so all of them stay claimed.
If OmniWM skips a window with `windowNotSettled`, Agent Screen keeps waiting. A
wait that runs out after 5 seconds fails the action and leaves the window where
it is. The error names the generation Agent Screen needed and the last one
OmniWM acknowledged.

OmniWM briefly holds new windows centered on a claimed display while it waits
for an owner reservation or window claim. It resumes normal management when
the hold expires without a claim or reservation, or when Agent Screen releases
a claim. If OmniWM quits or restarts without External Claims while Agent Screen
is waiting for an acknowledgement, the pending action fails. Retry the action.
