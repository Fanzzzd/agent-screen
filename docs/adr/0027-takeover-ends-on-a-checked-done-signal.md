# Leaving the Viewer asks the user, and a Done Signal lets the agent check

Accepted, 2026-12-02. Amends ADR 0004.

ADR 0004 let only the user end a Takeover: Let … Continue, or their words relayed through the Agent Session. Users often finished the step, collapsed the Viewer and walked away without either. The agent's `request_help` then waited until it timed out, and the agent sat idle while the user thought it was working (#350). The old rule, where collapsing the Viewer handed the display back, is still wrong: an agent resumed while the user had only glanced away.

So Agent Screen asks the user the moment they leave the Viewer, and tells the agent when they may be done. The user's answer, or the agent's own check of its step under a guard against a user who is still there, ends the Takeover.

An earlier version of this ADR had every Done Signal go through the agent: it heard the collapse, took a screenshot and decided. The owner found that too slow for the common case, where the user collapses the Viewer because they are done. It also needed a relay that carried a Keep no wait heard to the agent's next call. Asking the user directly removed both.

## Leaving the Viewer asks the user

When the user collapses the Viewer, or switches it to another display, during a Takeover of a display whose Agent Session is live, Agent Screen opens a Control Request of its own (`Ask::Control { left: true }`). The Control Request card shows at once, with no call to the agent: "Let {agent} continue?", "You left the Viewer. If your step is done, let it continue.", with Let It Continue and Keep Control. It sends no notification: the user was just there.

- Let It Continue hands the display back, as for any Control Request. The agent's waits hear the hand-back.
- Keep Control keeps the Takeover. Leaving the Viewer asks nothing again, and no Done Signal stands, until the user gives the display input again. A waiting agent hears the Keep, as for any Control Request.
- Reopening the Viewer on that display withdraws the card. The agent's wait goes on.
- If the agent asks for control itself while the card is up, its request takes the card's place, with its reason, and reopening the Viewer leaves it.

Only the user's own collapse or switch asks. The app moving the Viewer itself, as when a display ends or a window asks to save, asks nothing.

## Done Signals

One state machine owns a Takeover's signals: `agent_screen_model::takeover_end::Watch`. The app reports what happened (input, a press, the Viewer leaving or coming back, Keep), and the wait asks it what to do next. During a Takeover it watches for:

- the user collapsing the Viewer, or switching it to another display, after their last input on this display;
- the user giving the display input, then none for 20 s (`IDLE_DONE`), with no button held.

Every event the Viewer forwards counts as input: a press, each step of a drag, a release, a scroll, a key, and pointer motion over the picture. All of it reaches the watch through one function, `viewer_input::report_input`. A Takeover the user started with Take Over and never touched is never idle. Reopening the Viewer on the display, or any input on it, withdraws every signal and starts the 20 s over. Each signal has an id, new with every change.

The Viewer leaving a display ends a press held there, whoever moved it, because no release can reach the display any more. That end counts as the user's input at that moment. Until the Viewer is back, a press reported for that display holds nothing.

A Done Signal is never a hand-back by itself. A wait for control that hears one returns `state: "user_may_be_done"` with the reason and a screenshot. The user still has control, and the agent's input is still refused. While the card from a collapse is up and unanswered, the agent hears the collapse this way too and may resume by its own check. Whichever comes first, the user's answer or the agent's resume, decides; the other then finds the Takeover over or kept.

## The wait

A wait for control is one call to the app with one deadline, set when it starts. When a signal stands and the guard below has passed, the wait takes a screenshot of the display with its waiter still in place. An answer that comes meanwhile, a hand-back, a Keep or the display's end, is the wait's answer. After the screenshot the wait tells its agent only if that signal still stands, and marks it heard only then. If the user withdrew it, the wait goes on for what is left of its time, however short.

## The agent's resume

When the agent sees its step done, it calls `request_control` with `resume`, what it saw, and the `signal_id` it heard. That ends the Takeover through the hand-back's transition: a Help Request ends as tookOver, a Control Request (the card included) as handedBack, and a paused Window Authorization resumes. Agent Screen refuses it, and asks the user nothing:

- with no current Done Signal;
- after the user's Keep, until they touch the display again;
- when the current signal isn't the one the agent heard: the user came back since;
- while the user holds a press, or touched the display in the last 5 s (`RESUME_GUARD`).

The app logs each resume and refusal, and a recording's timeline marks the resume.

## The notice

When the agent resumes, the Resumed card drops from the menu bar icon, in the Help Card's family: the agent's name, its reason, Take Over and OK. Take Over opens the display and takes it over again. Each display has its own notice. They queue and show one at a time, each for its whole 15 s (`RESUMED_NOTICE`); one that would show under the Help Card or Peek waits for them and then gets its whole time. A notice leaves after its time, on OK, or when the user takes its display over another way or the display ends.

## What stays from ADR 0004

Silence, a timeout or an agent's request still ends nothing. Without the user's answer or a Done Signal the agent checked, a Takeover goes on. No Autonomy Mode changes any of this (ADR 0025). An MCP server built before this ADR doesn't ask for Done Signals, so its agent waits for the hand-back, which the card now asks for. An app built before it reads `resume` as a Control Request with that reason.

## Amended 2026-12-15: input is admitted in order (#580)

The Viewer queues each input it forwards, on the main thread, with the time the user made it (the event's own timestamp) and the display's Takeover epoch, which every start and end bumps. Core admits the queue in order through one entry, `Displays::user_input`. The agent's resume admits what waits first, so a press already sent to the display refuses the resume through the guard. Input forwarded under a Takeover that has ended since counts for no later one and starts none. Keep records its time: input made before it and admitted after it counts for the guard and ends nothing. One `Takeover { on, epoch }` value reaches the Input Queue, the display's Forwarder and the Viewer.

Unchanged: the Viewer tracks one held button, and the Viewer leaving or coming back reaches the watch directly. Input admitted while the Viewer is away counts for the guard only.
