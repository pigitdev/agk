# RFC-128: holding a run, and a task that waits for another

**Status:** Proposed.
**Crate:** `agenkitty-run` (`src/run/`)
**Relates to:** RFC-125 (talking to a run), RFC-127 (when a try stops)

## Summary

People change a plan while it runs: they add a task, reword one, drop one.
To do that without guessing which words an agent follows, they need to
hold the run, change it, and let it go on. They also write tasks that make
sense only after another: photograph the page once the page is right.

A run had neither. `RunHandle::pause` ends the run's loop once the turns
under way end, for a host that goes away, and a task could not name another.

## Holding a run

| Call | What it does |
| --- | --- |
| `hold(by)` | No turn, eval or landing starts. Each agent stops after the call it is in, with its session open. |
| `halt(by)` | Holds the run and ends the turns under way now. Their work stays in their folders. |
| `go_on(by)` | The run goes on from where it stands. |

The loop stays, so nothing is recovered and no conversation starts again.
A hold is a line of the log (`held`, `went_on`), and a restart finds the
run held as its people left it. `Status::held` says who holds it and
whether its turns were stopped; its state then reads `paused` or `stopped`.

**How an agent stops between two calls.** A harness that asks before each
call waits in `TurnEvents::before_tool`, which resolves once the run goes
on. One whose agent runs calls it never asks about reads
`TurnEvents::hold`, stops its agent after the call under way and keeps the
session. When the hold ends it sends the words of `TurnEvents::carry_on`,
which hold the task again when it changed meanwhile, so the agent hears
the change in the turn it is in rather than after it.

**What a hold leaves alone.** Time on hold is not the try's time
(RFC-127). An eval that is running finishes and its receipt is kept; the
batch lands once the run goes on, without another check. Words to an agent
are taken and read then. A round before a push that is under way finishes;
a new one is refused until the run goes on.

**After a halt** each turn that was cut starts again with the words a
restart gives it, as its work is still in its folder.

## A task that waits

`NewTask::after` names one task. The task is not started before that one is
over: landed, or dropped, which lets go of what waited for it. An agent
whose next task waits takes the one behind it. Refused: a task that isn't
there or was dropped, the task itself, and a circle. A task that has
started waits for nothing.

One task, not a list, keeps a plan's order readable. A task that needs two
others names the later one, which can name the earlier.

`NewTask::milestone` is the host's own number for what ships together. The
run keeps it and never reads it.

`TaskChange::after` and `TaskChange::milestone` tell a field left out from
one that was cleared: `null` clears it.
