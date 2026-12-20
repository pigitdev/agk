# RFC-125: talking to an agent while it works

**Status:** Built for the run that starts empty.
**Crate:** `agenkitty-run`
**Relates to:** RFC-123 (a task's goal), RFC-124 (its eval)

## Summary

An agent is changing how a count is drawn. A person says “Add a test for
zero too.” The agent can read that between two tool calls. If the last
call was already over, those words open its next prompt. Either way the
task has one more item on its list. The agent can ask whether to change
both places where the count is drawn and carry on with the answer.

The run keeps the words, the list and the answers. The host decides what
the person meant for the task. Only the run completes the try, runs the
eval and lands the work.

## What a turn takes

The run calls `AgentHarness::start`. The harness starts the turn, reports
its thread through `started` and gives the run a `LiveTurn`. The run calls
`finish` once to take the future for the reply. The turn stays with the
run so it can call `steer` or `abort` while it waits. A harness that only
implements `run` gets another prompt for words that arrive while it works.
The plan run keeps calling `run`.

Each turn takes a list of tools with their names, descriptions and input
schemas. A harness offers them to its agent and calls `TurnEvents::call`
on that turn. The agent supplies no identity for itself or its task.

## Words addressed to the agent

A person says “Add a test for zero” to the agent itself. The agent
needs to remember that, and the goal needn't change. `RunHandle::deliver`
chooses where the words go in the same step that records them.

On a task they are a `Direct` steer. Reading it adds an item as written.
The watcher hears a receipt through `direct_read`. Nothing waits on a
decision by the host. During landing the run refuses the words before
recording them, so the person can send them again afterwards.

Without a task the words open a turn of their own. Until it ends the
agent takes no assignment. More words steer that turn, and any it
misses open the next. A restart repeats a turn cut short with the same
opening number and conversation. After the turn the agent can take a
task again.

An answer to `Workspaces` can offer `DirectWorkspaces`. A direct attempt
belongs to an agent and takes the number of its first message. The run
saves at tool boundaries and on return. The next task gets the same
folder with its own files. The next direct turn gets the saved work
back. The person can do three things with it.

- Land it at the current tip without an eval. A conflict names the files
  and leaves the work in the person's hands.
- Give it to a task with a goal and eval from the host. Its first try
  starts with that work and the same agent.
- Discard it. The answer keeps the work for collection.

An action names both the attempt and its last turn. The run records
the request before calling the answer, which can hear it again after a
restart. A successful handover owes the log both the task and its
assignment even if the run stops between them.

## When a steer counts

The host calls `RunHandle::steer` with the agent and the words. Each
steer gets a number for the life of the run. The number goes to the
harness, which calls `steered` with it when the agent reads the words or
when delivery fails.

| When the words come | What the run does |
| --- | --- |
| In a turn | Offer them to the live turn. Keep them until read. |
| As the agent stops | Give back the unread words in order in `CarryOn`. |
| Once the turn has ended, including during completion or the eval | Open the next prompt with the unread words. The old result cannot land the work. |
| While stuck or failed | Withdraw the card and give the agent another turn. |
| While landing | Record that the steer came late and tell the host. |
| With no task | Refuse with “idle”. |

A person's words sent for the host to consider get an item number to travel with them. Once read, the
words go on the list as written. The watcher hears `SteerRead` with the
task and steer. It hands that to the host to take in after the callback
returns. The agent can work meanwhile. Its stop waits for the decision.

The host calls `absorb` with one of five answers.

- **Same.** Keep the item on the task.
- **GoalChanged.** Replace the goal and eval, steer the agent with them
  and mark the item absorbed.
- **NewTask.** Give the new task the item, the steer as its origin and
  the same agent to start with. Return the new task's number.
- **Conflict.** Hold the item until the host calls again. The task goes on.
- **Withdrawn.** Drop the item and record why.

A host can steer with words alone or give a basis to make them an item.
It can also put an item straight on a task with `RunHandle::todo`.

## Before the goal check

Each task has its own numbered list. It goes with the task through another
try, another agent and a restart. It opens the task's prompt after any
unread words. On an eval retry the failing command heads the report.
After `compacted` the run steers with the list again.

The agent can call `todo_list`, `todo_add`, `todo_start`, `todo_done` and
`todo_drop`. It owes a reason for dropping an item it was given. A harness
with its own list sends the whole list through `own_steps`. The same words
at the same position keep their number. A step left out is dropped, a
step reworded gets a new number. Only the harness's steps take part.

The harness calls `stopping` before asking a model to check the goal.
Open items and work still under way get a `CarryOn` with the list. Twice
in a row with no file changed and no item moved, the run stops the turn
and puts a stuck card to the person.

Held items and the run's own items let a turn end. The agent cannot tick
the run's items. A passing eval closes the failed commands. A landing
closes the conflicts. When the agent can stop, `Check` gives the harness
the current goal and the whole list, dropped items and reasons included.
The harness passes both to `goal::check` with the conversation. A session
with no list passes the empty string.

## Who answered

A host supplies an `Answerer` through `start_with_answerer`. The agent
calls `ask` with a question, any choices and which it favours and why.
The answerer gets the task, agent and thread too. It can return a choice
counted from zero, words or both. The result says who answered and gives
the basis when there is one.

A rule and a person each have a name. An answer by the host needs a basis
in a person's message, a repository guide, a reversible step or the code.
An answer that adds work names the work and gives a basis for the item.
The run refuses a missing basis, tells the watcher and tells the agent
that no answer came. Tool approvals still go to the person's cards.

## Files others changed

The next turn shows what other agents landed since this agent's last
turn, in log order. Each path names its task. The run marks paths the
current try has changed too. The host's turn context follows.

`changes_others` looks again from the last look in this turn. Each look
also asks `working` for paths other tries have saved that haven't landed.
The agent can call `changes_show` with a task and a path. A listed landing
goes to `show` with the commit the run recorded. A saved path goes to
`show_working` with the other try.

`GitWorktrees` lists landed work only. It takes the files of a landing
from the diff against its parent. For `changed` it includes untracked
files and compares tracked work with the try's base. A try may have
committed some of its changes before an eval sent it back.

## When the run starts again

A line of the log can call for more lines. For instance a person's
`steer_read` calls for `todo_added`. The run syncs each line and finishes
the decision before telling the watcher. Reading the same lines back
leaves just the ones still owed. The run writes those before it resumes.

A steer without a read or a carry still opens a prompt unless it came
late. The watcher hears again of any person's words still to take in.
The answerer gets unanswered questions again with the same card number
and `turn_gone`. The answer then opens the next prompt as a host steer.
An approval card for a tool in a lost turn goes away with that turn.

## When files move under an agent

A host can bring an attempt up to date before a write and block that call
with a reason to read the file again. A direct turn has the same boundary
through `before_direct_tool`. A read needs no refresh. The host can also
save and refresh at `turn_ended`, including when a turn waits for help.

`Workspaces::conflicts` reports the paths still needing a resolution. An
answer of None leaves the existing set-aside rule in charge. An answer
of Some gives the host the check. After a refusal, save or completion the
run puts those paths on the task's list. Only verification by the host
can clear that item. A restart reads it again before the next turn.

## Landing together

An answer to `Workspaces` can offer `Batches`. Without it the run checks
one try and asks to land it as before. With it the run queues frozen
attempts in completion order. The first window takes up to four. A clean
window grows by one. A failed eval halves it, down to one.

The log names each group before `stage` builds a chain. A candidate
names a commit, its tree and any saved receipt. A local slot asks
`evaluator` for the folder only when it has the job. With the candidates
pinned, the agent can take its next task. The run checks candidates
through `Evals` (RFC-124) and records each result through `checked`. Commands of one eval run in
order. A later conflict can shorten the chain. At the head it goes back
to the agent.

`publish` takes the prefix before the first failure. A final timeout
lands unchecked and leaves the window the same size in a batch with
no failures. A moved parent means build again.
The failed command goes to its agent and the remaining work keeps its
place. A task marked by `require_approval` takes a window of one. The
person approves the checked commit, and a new commit needs a new answer.

A repeated group number must recover the same chain and receipts, even
after publication. The host settles its one conditional move from the
line before answering again. The run records the outcome and the next
window together and finishes writing each member's result on replay.
