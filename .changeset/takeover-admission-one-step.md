---
default: patch
---

An agent could end your Takeover right after you pressed, scrolled or typed in the Viewer: your input reached the display, but Agent Screen had not counted it yet when the agent asked to resume. It now counts every input the Viewer forwarded before it decides, so the agent waits as it does for any recent input. Input you made before answering Keep Control no longer undoes the Keep, and a press still on its way when you chose Let It Continue no longer takes the display back.
