---
default: patch
---

When an action has already run and the read that follows it fails, such as the screenshot after a click or the window state after pressing an element, the tool now says the action ran instead of returning an error, so agents stop repeating it. A bad `screenshot` argument now fails before the click or keystroke happens. A request that arrives while the Agent Screen app is reconnecting and closes again now gets an answer instead of waiting for the client's timeout.
