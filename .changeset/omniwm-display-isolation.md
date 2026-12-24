---
default: patch
---

With OmniWM on a Mac, one window that OmniWM could not settle stopped agents from getting a new display, and the first display after Agent Screen started could time out while OmniWM was slow. Displays no longer wait for windows, and Agent Screen no longer uses up that time with an empty claim at startup. If OmniWM reports that a window has not settled yet, Agent Screen keeps waiting for it. It still never moves a window without OmniWM's confirmation. A timeout now says which claim OmniWM last confirmed.
