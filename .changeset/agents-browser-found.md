---
default: patch
---

An agent's second page in Chrome no longer fails now and then with "Google Chrome quit as it started". Agent Screen sometimes missed that the agents' Chrome was already running and started another one, which quit at once. It now recognizes its own Chrome by its connection to it.
