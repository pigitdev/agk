# RFC-126: the round before a push

**Status:** Built for runs that land batches.
**Crate:** `agenkitty-run` (`src/run/rounds.rs`)
**Relates to:** RFC-124 (evals on an exact commit)

## What the run checks

The host gives `RunHandle::check_round` a key, the commit it means to
publish and the repository's suite. The run holds landing and checks
that the line still ends there. One round covers that commit, however
many intermediate commits the host means to publish.

`round_started` keeps the tip, the runner, the suite and the tasks in
landing order. Each unchecked task owes its own eval too. The run asks
the slow queue for each check on the tip. Each answer, including each
probe of an earlier commit, earns a `round_checked` with its receipt.
When an owed eval passes, `Batches::checked_landing` removes the mark
on the original commit and `round_settled` removes it from the task.
The host may hear that request twice. A timeout leaves a debt.

## Finding the break

For the suite, start with the last passing round or the original base.
For an owed eval, start with the commit of the task that owes it. The
task may have added the test itself. If the eval fails there, name that
task. If it passes, search only the tasks that landed after it.

From a passing start, try unchecked tasks first, then
divide the remaining interval in two. `Batches::revision` names a
commit, its tree, first parent and changed paths. Its evaluator can
install those commits as well as frozen candidates.

The search assumes one change from passing to failing in the interval.
For a later break it names a task only if the same command fails there and the parent
passes. A timeout, another failure or a failing base can leave the
cause unknown. `round_finished` keeps the result. A restart asking for
the same key follows the same path using the answers already on file.

## Asking about one fix

The host can give a new agent the failing command as a task and call
`require_approval` before assigning it. A `batch_proposed` keeps the
question, the candidate, its parent, the files and the receipt.
The task waits while other tasks may land. The proposed change stays
frozen for steers. A refusal returns the work to the agent. A host can
use `return_proposal` to send an instruction with that refusal. A yes resumes that batch. A different parent or receipt
needs another question. The final move is still conditional.

## What leaves

`RunHandle::push` hands the latest passing round to `Push::publish`
while holding the line. A changed tip or runner stops the handoff.
Only the host knows its destination. It can use `record_host` and
`host_records` to keep its intents and results with the run. After an
interruption it reads the destination before it writes. A receipt for
a local check says nothing about whether a remote write took effect.

## Part of the line on a branch of its own

A line can hold work that ships apart: two milestones whose tasks landed in
turn. `RunHandle::compose` puts chosen landed commits on another commit, by
`Batches::compose`, and leaves the line where it is. It answers with the end
of that branch, or with the first commit that doesn't apply and the files it
conflicts in. The same request gives the same commits, so a host that was
interrupted asks again rather than keeping a plan of its own.

The round says the line is good and nothing about such a branch, which may
lack what another task did. `RunHandle::check_beside` runs the round's suite
on it. Only `Push::publish` may ask, while the line is held for the push, so
nothing lands between the checks and what leaves. Its receipts are kept with
the round's. A failure there names no task: the line passed, so the branch
lacks something. The host decides what it goes on instead.

A run on hold starts no check. One that was to start waits until the run
goes on.
