# Display identity and window managers

## Which screens belong to the user?

Agent Screen includes Sidecar and other user-facing virtual displays in the
Displays window. When a display reports a known hidden display's hardware
identity, Agent Screen leaves it out of the user's screen list.

| Vendor | Product | Treatment |
| --- | --- | --- |
| `0x5353` | `1` | Agent Display, possibly another instance's |
| `0x5353` | `0` (unknown) | Keep hidden while the model is unavailable |
| `0x4145` | `1` | AeroSpace's hidden display |

If you build a virtual display tool, choose your own vendor and product IDs.
Copying either pair can hide a user's display. The name alone cannot resolve
that collision. The [display inventory](../crates/model/src/inventory.rs)
defines the matching rules. The app tracks its own leased serials separately.

## Which windows should a window manager leave alone?

The hardware IDs cannot say which windows an agent owns. A window can still
be on the user's desktop when Agent Screen claims it for a move.

The [AeroSpace integration](aerospace.md) publishes one file per Agent Screen
process. A display name rule can exclude a screen once its name is available.
The claim file also identifies individual windows before they move.

[OmniWM's proposed External Claims protocol](https://github.com/OmniNull/OmniWM/pull/1603)
uses a separate file for each producer and includes a session ID and generation.
It lets a tool reserve a display before creation. The tool waits for the
matching acknowledgement and checks for skipped resources before proceeding.
The [Agent Screen integration](https://github.com/Fanzzzd/agent-screen/pull/654)
is tracked separately.
