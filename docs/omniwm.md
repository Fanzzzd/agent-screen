# Agent Screen with OmniWM

**Official OmniWM does not yet support External Claims.** Use the temporary fork
[Fanzzzd/OmniWM `v0.9.6-agent-screen-preview.1`](https://github.com/Fanzzzd/OmniWM/releases/tag/v0.9.6-agent-screen-preview.1)
(macOS 26+ on Apple Silicon) until upstream merges and ships
[OmniNull/OmniWM#1603](https://github.com/OmniNull/OmniWM/pull/1603).

## Setup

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

Once #1603 ships, switch back to [official OmniWM](https://github.com/OmniNull/OmniWM/releases)
and keep **External Claims** enabled.

## How it works

Agent Screen checks for the [`omniwm.external-claims` protocol](https://github.com/Fanzzzd/OmniWM/blob/feat/agent-screen-external-claims/docs/external-claims.md)
at `~/Library/Application Support/com.barut.OmniWM/external-claims/capability.json`.
If OmniWM is running and External Claims is enabled, Agent Screen waits for
OmniWM to acknowledge each display reservation before creation and each window
claim before moving the window. It confirms each display by ID and UUID.

OmniWM briefly holds new windows centered on a claimed display while it waits
for an owner reservation or window claim. It resumes normal management when
the hold expires without a claim or reservation, or when Agent Screen releases
a claim. If OmniWM quits mid-action, Agent Screen still waits for acknowledgement.
