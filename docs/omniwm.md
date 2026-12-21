# Agent Screen with OmniWM

OmniWM can leave Agent Screen's displays and their windows alone through its
External Claims setting. No helper app, AeroSpace installation, or AeroSpace
configuration is needed.

Turn on **External Claims** in OmniWM's **Advanced** settings. In Agent Screen,
Settings > Displays > Keep OmniWM Off Agent Displays shows **On** once OmniWM
advertises the capability. It shows **Off** while the setting is disabled.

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

The protocol and its limits are described in OmniWM's
[external claims document](https://github.com/OmniNull/OmniWM/blob/main/docs/external-claims.md).
Agent Screen checks the capability OmniWM advertises at
`~/Library/Application Support/com.barut.OmniWM/external-claims/capability.json`.
When the capability is absent or disabled, or OmniWM is not running, Agent
Screen skips OmniWM's acknowledgement and keeps its previous behavior. It still
waits when OmniWM was active and disappears during an action.
