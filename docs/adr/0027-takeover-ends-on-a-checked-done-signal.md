# A Takeover can end when the agent checks the user is done

Accepted, 2026-12-02. Amends ADR 0004.

ADR 0004 let only the user end a Takeover: Let … Continue, or their words relayed through the Agent Session. Users often finished the step, collapsed the Viewer and walked away without either. The agent's `request_help` then waited until it timed out, and the agent sat idle while the user thought it was working (#350). The old rule, where collapsing the Viewer handed the display back, is still wrong: an agent resumed while the user had only glanced away.

So Agent Screen tells the agent when the user may be done, and the agent decides after it looks. A Done Signal wakes the agent; the agent's own check of its step, under a guard against a user who is still there, ends the Takeover.

## Done Signals

During a Takeover, `agent_screen_model::takeover_end` watches for:

- the user collapsing the Viewer, or switching it to another display, after their last input on this display. The app moving the Viewer on its own, as when a display ends or a window asks to save, signals nothing;
- the user giving the display input, then none for 20 s (`IDLE_DONE`), with no button held.

Every event the Viewer forwards counts as input: a press, each step of a drag, a release, a scroll, a key, and pointer motion over the picture, even motion AppKit also gets. A release the Viewer recovers after missing it ends the held press too. A Takeover the user started with Take Over and never touched is never idle. Reopening the Viewer on the display, or any input on it, withdraws every signal and starts the 20 s over, so an old input can't signal the moment the user is back to watch. Each signal has an id, new with every change, and wakes the agent's wait once, and only after the guard below has passed, so a wait that follows doesn't return at once with the same news, and a signal heard too early isn't lost. The user's Keep Control to a Control Request withdraws every signal: none stands, the Viewer leaving included, until they give the display input again. After its screenshot the MCP server checks the signal still stands; if the user came back, handed back, or the display ended meanwhile, the wait goes on and answers that instead, within the agent's timeout; once that has passed, the MCP server reads the state as it stands without another wait.

We left out signals tied to what is on screen, such as a login sheet closing. They need the app to say what the step was, and the agent can already see it in the screenshot.

A Done Signal is never a hand-back by itself. A wait for control that hears one returns `state: "user_may_be_done"` with the reason and a screenshot. The user still has control, and the agent's input is still refused. Looking (screenshots, `get_window_state`) works during a Takeover as before.

## The agent's resume

When the agent sees its step done, it calls `request_control` with `resume`, what it saw, and the `signal_id` it heard. That ends the Takeover through the hand-back's transition: a Help Request ends as tookOver, a Control Request as handedBack, and a paused Window Authorization resumes. Agent Screen refuses it:

- with no current Done Signal: the call then asks the user with a Control Request, as `reason` does;
- when the current signal isn't the one the agent heard: the user came back since, and the agent waits again;
- while the user holds a press, or touched the display in the last 5 s (`RESUME_GUARD`).

The app logs each resume and refusal, and a recording's timeline marks the resume.

## The notice

When the agent resumes, the Resumed card drops from the menu bar icon, in the Help Card's family: the agent's name, its reason, Take Over and OK. Take Over opens the display and takes it over again, as the Help Card's Take Over does. Each display has its own notice. They queue and show one at a time, each for its whole 15 s (`RESUMED_NOTICE`) with Take Over for its display; one that would show under the Help Card or Peek waits for them and then gets its whole time. A notice leaves after its time, on OK, or when the user takes its display over another way or the display ends. Any input in the Viewer still takes the display over at once, as it always did.

## What stays from ADR 0004

Silence, a timeout or an agent's request still ends nothing. Without a Done Signal only the user ends a Takeover. No Autonomy Mode changes any of this (ADR 0025). An MCP server built before this ADR doesn't ask for Done Signals, so its agent waits for the hand-back as before.
