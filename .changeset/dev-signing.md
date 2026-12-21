---
default: patch
---

Local rebuilds of Agent Screen Dev could switch signing identities and make macOS ask for permissions again. Debug builds now reuse the installed Dev identity. Run `apps/macos/scripts/install.sh debug` to upgrade Dev. The installer leaves the existing app in place if the new signature is incompatible.
