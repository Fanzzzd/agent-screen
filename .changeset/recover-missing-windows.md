---
default: minor
---

Agents no longer ask you to open, show or move a window. Before, when an app's window was closed (as WeChat's main window after you close it), minimized, hidden or on another macOS Space, `place_window` told the agent to ask you to click the app's Dock icon or bring the window up, and agents opened a Help Request for it. Now `place_window` and `launch_app` bring the window onto the agent's display by themselves, in every Autonomy Mode and with no card: a closed window reopens in the background (it can show at its old place for a moment before it moves), a minimized or hidden one comes out without showing on your screen, and one on another Space moves over without switching your Space and goes back to that Space when the agent is done. A Protected App's window, a window you kept and one you took back still ask you first.
