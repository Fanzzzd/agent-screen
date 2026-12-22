---
default: patch
---

When an agent ended its display while an app you had handed over showed an Open or Save panel, the app's window came back to you and its panel stayed on the hidden display. The app then took no input, and nothing said why. Now the panel comes back with its app, also when you were taking the window back yourself as the display ended. A panel on a document of the agent's stays with that document for you to review. If macOS won't let the panel leave, the Viewer opens on it so you can close it, unless you already have a Viewer open, and `end_display` tells the agent which app waits on which panel. An app with such a panel also comes straight back to your screen instead of waiting on the Transit Display.
