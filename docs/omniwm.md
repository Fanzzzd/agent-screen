# Agent Screen with OmniWM

OmniWM pairs cleanly with Agent Screen through an explicit external-claims
handshake for Agent Displays and their windows. While OmniWM manages your own
displays and workspaces as usual, it leaves Agent Screen's displays and agent
windows alone with no helper app, AeroSpace installation, or custom rules.

## Installing OmniWM (until upstream #1603 merges)

External Claims support is proposed upstream in
[OmniNull/OmniWM#1603](https://github.com/OmniNull/OmniWM/pull/1603). Until
that pull request merges and ships in an official OmniWM release, install the
temporary preview build from
[Fanzzzd/OmniWM v0.9.6-agent-screen-preview.1](https://github.com/Fanzzzd/OmniWM/releases/tag/v0.9.6-agent-screen-preview.1)
(**macOS 26+ on Apple Silicon** required):

1. Quit your current OmniWM instance.
2. Download `OmniWM-0.9.6-agent-screen-preview.1-arm64.zip` and
   `OmniWM-0.9.6-agent-screen-preview.1-arm64.zip.sha256` from the release page
   and verify the checksum before clearing quarantine:

   ```sh
   shasum -a 256 -c OmniWM-0.9.6-agent-screen-preview.1-arm64.zip.sha256
   ```

3. Extract `OmniWM.app` into `/Applications`, remove the Gatekeeper quarantine
   attribute (required because this temporary preview uses ad-hoc signing), and
   launch OmniWM:

   ```sh
   ditto -x -k OmniWM-0.9.6-agent-screen-preview.1-arm64.zip /Applications
   xattr -dr com.apple.quarantine /Applications/OmniWM.app
   open /Applications/OmniWM.app
   ```

4. Because the ad-hoc signing identity differs from official releases,
   re-enable **Accessibility** (and any other granted permissions) for OmniWM
   in System Settings when prompted.
5. In OmniWM, turn on **Settings -> Advanced -> External Claims** (this setting
   **defaults to off**).
6. In Agent Screen, check that **Settings > Agent Displays > Keep OmniWM Off
   Agent Displays** shows **On** (it shows **Off** while the setting is
   disabled).

Once [OmniNull/OmniWM#1603](https://github.com/OmniNull/OmniWM/pull/1603) ships
in an official release, follow the **Install** and **Roll Back to Official
OmniWM** sections on
[v0.9.6-agent-screen-preview.1](https://github.com/Fanzzzd/OmniWM/releases/tag/v0.9.6-agent-screen-preview.1)
to switch back to the signed official release from
[OmniNull/OmniWM Releases](https://github.com/OmniNull/OmniWM/releases), and
keep **External Claims** enabled.

## How it works

Agent Screen reserves each Agent Display before creating it, waits for OmniWM
to apply the reservation, and confirms the display by its ID and UUID. It
claims each window before moving it onto the display and waits for OmniWM's
acknowledgement before the move. The claims are removed when the windows
return to your screen and when an Agent Display ends. OmniWM keeps the
window's normal management after a claim is released.

OmniWM also holds a new window provisionally when its center is on an
effectively claimed display, before the owner PID or window claim arrives.
That hold is bounded; an exact window claim or owner reservation takes it
over. Without either, the window returns to normal management after release.

The integration uses the versioned `omniwm.external-claims` protocol. It does
not use a display name rule or a vendor-ID exception, and OmniWM does not need
an Agent Screen-specific allowlist. AeroSpace's existing support remains
separate.

The protocol and its limits are described in the
[external claims document](https://github.com/Fanzzzd/OmniWM/blob/feat/agent-screen-external-claims/docs/external-claims.md)
(proposed in [OmniNull/OmniWM#1603](https://github.com/OmniNull/OmniWM/pull/1603)).
Agent Screen checks the capability OmniWM advertises at
`~/Library/Application Support/com.barut.OmniWM/external-claims/capability.json`.
When the capability is absent or disabled, or OmniWM is not running, Agent
Screen skips OmniWM's acknowledgement and keeps its previous behavior. It still
waits when OmniWM was active and disappears during an action.
