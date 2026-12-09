---
default: patch
---

An iPhone connected over USB stayed in Setup needed, and `use_display` with it answered "Connected, but WebDriverAgent isn't answering", while WebDriverAgent 16 (appium-webdriveragent 16.17.7 on iOS 27.2) was running and answering on port 8100. WebDriverAgent 16 keeps its connection open after each response, and Agent Screen waited for it to close until the request timed out. Now Agent Screen reads each response to its declared length: the iPhone shows as ready, `use_display` attaches it with a screenshot, and each request returns as soon as WebDriverAgent has answered.

An `iproxy` that an earlier run left on port 8101 no longer costs a failed tunnel start: Agent Screen skips a port another `iproxy` holds and leaves that `iproxy` running.
