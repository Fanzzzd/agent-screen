# Resume YOLO after Agent Screen's own update restart

Accepted, 2026-12-08. Amends [ADR 0025](0025-autonomy-modes.md); builds on [ADR 0012](0012-updates-through-sparkle.md), [ADR 0035](0035-one-sqlite-store-for-app-state.md) and [ADR 0036](0036-seal-autonomy-settings.md).

YOLO lives in memory and ends when Agent Screen restarts (ADR 0025), so an update or a reinstall never brings the Mac back in YOLO with nobody having chosen it. That rule also ends YOLO when Agent Screen restarts to install an update the user just accepted, or when `scripts/install.sh` replaces the app. The user chose YOLO minutes earlier and is still at the Mac. Their agents stop mid-task and ask again, and the user has to find Settings and confirm YOLO a second time.

## The ticket

Just before a restart Agent Screen makes to update itself, it writes a sealed ticket, the record `yolo-resume` in the instance's store, sealed as the Autonomy setting is (ADR 0036). The ticket holds the wall clock, `kern.bootsessionuuid`, CoreGraphics' login session id, the version that wrote it, and why: `update` or `install`.

Two paths write it:

- Sparkle's `updaterWillRelaunchApplication:`, which Sparkle calls on the main thread right before it quits the app to install and relaunch. It reads the mode other threads read, so it never borrows `Core` from inside AppKit.
- The control method `quitForInstall`, behind `AgentScreen quit --for-install`, which `scripts/install.sh` runs before it replaces the installed app. The method answers `{"quitting": true, "resumingYolo": bool}` and quits as the menu does once that reply is written. Asked again while quitting, it answers the same and writes no second ticket.

Either writes nothing unless YOLO is on now, the screen is unlocked, this login session is on the console (`kCGSSessionOnConsoleKey`), and both ids are known. `quitForInstall` is an ordinary control method, in release builds too: any local process can already quit the app, and the ticket only carries over a YOLO the user confirmed in this sitting. It never turns YOLO on.

Whenever YOLO ends in that process, by Stop, a change of mode, a lock, sleep or a user switch, the ticket's row is deleted and its seal domain retired in one `BEGIN IMMEDIATE` transaction (`Store::retire_sealed`). A copy of the row put back never checks again. Stop retires off the main thread with its save, which never waits on the store. A retirement skips a ticket written after YOLO came back on, and one that failed or hasn't run is done again as the app quits, on SIGTERM too.

## At launch

The app always takes the ticket with `take_sealed`, once, whatever the Autonomy setting's seal says, so a stale or orphaned ticket is consumed and its domain retired at once. YOLO comes back only when all of these hold (`agent_screen_model::yolo_resume::admit`):

- the Autonomy setting's seal is good, and it says `yoloEnded: "restarted"`, which only a record written while YOLO was on says, so a ticket that outlived a Stop never passes;
- the screen is unlocked and this session is on the console;
- the boot and login session ids match the ticket's, and neither side is empty;
- the wall clock is between the ticket's and 120 s after it.

Any other answer leaves the stored mode, as before. The Autonomy record never says YOLO. While YOLO is on it says `yoloEnded: "restarted"`, which the resumed YOLO keeps, so a plain quit afterwards still reads as YOLO ending on a restart. Resuming saves nothing.

## The card

When YOLO came back, the YOLO Resumed card drops from the menu bar icon, in the Help Card's family: "YOLO is back on after the update", with Stop, which switches to Ask as the Stop chord does, and OK. It stays until answered and goes when YOLO ends another way. `debugAutonomy` reports `resumed`, `resumeOutcome`, `resumeReason` and `resumeTicket`; `debugCard` reports `yoloResumed`.

## Considered options

- Storing YOLO in the Autonomy record across every restart. ADR 0025 rejected it: a crash, a reboot or a restart the next morning would bring YOLO back with nobody having chosen it that day.
- An unsealed marker file. Any process running as the user could write one and turn YOLO on at the next launch.
- A longer window. An update relaunch takes seconds; two minutes covers a slow install without letting a later launch pass for it.
- Resuming without a card. The user would not know their agents kept their hands.

## Consequences

- An update the user accepts, or a reinstall from `scripts/install.sh`, keeps YOLO on; the card says so once, with Stop.
- A crash, a plain quit, a reboot, a logout, a user switch, a locked screen or a relaunch more than 120 s later ends YOLO as before.
- Sparkle calls `updaterWillRelaunchApplication:` before its installer finishes, so an update abandoned after that call and relaunched within 120 s in the same unlocked session still turns that session's YOLO back on once, with the YOLO Resumed card and its Stop up.
- A debug or unsigned build keeps its seal key in a file the user's processes can read (ADR 0036), so a process that reads it can forge a ticket there; a team-signed release keeps the key in the login keychain.
