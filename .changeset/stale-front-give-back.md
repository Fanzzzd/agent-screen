---
default: patch
---

An app an agent works in no longer stays the active app behind your window. Before, under load, Finder could stay the active app for minutes while the window you clicked showed in front, so your keys went to Finder. Three causes are fixed. Agent Screen sent Finder the "application activated" record on each agent action when Finder was too busy to name its key window; now it sends none until Finder answers. And a give-back of the front, after an app on an agent's display made itself active, could run seconds late and reactivate the app you had left; now it is dropped after 2 s, or as soon as another app, such as the one you clicked, comes to the front. Nor does Agent Screen hand the front from one agent's app to another agent's app any more.
