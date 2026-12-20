# RFC-124: evals on the commit a task would land as

**Status:** Built for runs that land batches.
**Crate:** `agenkitty-run` (`src/evals/`)
**Relates to:** RFC-122 (a plan's checks), RFC-123 (a task's goal)

## Summary

An agent finishes a task. The run has the commit it would land and wants to
know whether the task's commands pass on that commit. The run keeps checks apart from the working folders. The agent may have run the same commands during
its turn. Those checks were for the agent.

`Evals` is what the run asks. A host with no other answer can open
`LocalEvals` on this computer. Where the jobs wait and how they run belong to
the service. What to do with the answer belongs to the run.

## What the run does

1. Make the candidate on the line the task would land on. Keep the commit
   available to the runner. Give `submit` an `EvalJob` with the full Git ids of
   the commit and tree, the commands in order and whether they need a build
   folder. A host can require a digest or accept the runner's own.
2. Keep the `JobId` while the batch waits. Call `receipt`
   once to collect the answer. Dropping a wait leaves the job running.
3. If the task no longer needs the answer, call `cancel`. Collect the answer
   even then. The job may already have finished.

A pass means every command passed. A failure names the first command that
failed, how it ended and where its output is. A timeout names the command,
the time spent on the eval and the log. **The task carries on after a
timeout.** It has no pass. Cancellation has its own answer. Trouble starting
a process, setting up a slot or saving the receipt is an error for the host.

## Which queue

The service keeps times for each ordered list of commands in each
environment. The tree can change between measurements. With twenty tries,
the nineteenth time in order is the 95th percentile. With fewer than twenty,
take the longest.

| When a job comes in | Where it goes |
| --- | --- |
| It needs a build folder | Slow |
| It has no measurements | Fast |
| Otherwise, its 95th percentile is under the fast limit | Fast |
| All other jobs | Slow |

The local answer starts with two fast slots at ten seconds each and one
build slot at thirty minutes. Both counts and both limits are settings.
A small warm Rust test can go fast. A long browser test goes slow.

The clock starts with the commands. They share one budget. A failure ends
the job in either queue. If the fast slot runs out of time, stop the whole
process group, record the timeout and send the job to the slow queue once.
There it starts at the first command with the full slow budget. Each try
counts once in the measurements, including failures and timeouts.

## A slot on this computer

The host gives `LocalEvals::open` the repository, a dedicated folder and
`LocalSettings`. One service holds the folder at a time. Its slots have fixed
paths under `slots/<digest>/`. A slot runs `git clone --shared --no-checkout`
once. It reads objects from the original repository, including commits made
after the clone. Its index and checkout are its own.

To reopen the folder, even with different settings, the host calls
`service.close().await`. Closing cancels queued and running jobs, waits for
them to give up their slots and for any receipt write to finish, and discards
uncollected answers. It releases the writer lock before returning. Dropping
the service alone requests cancellation without waiting for the jobs.

Before looking for a receipt the service checks that the commit has the tree
the run named. On a miss a free slot checks out the commit detached. Git
writes changed files with the current time, even on a move back to an older
commit. Unchanged files keep their modification times. A build can then
keep using what it already built.

A slot cleans up after the last job. The host can name untracked folders at
the root to keep, such as `target` and a package cache. A candidate that
tracks one of those names is refused. The host's optional setup command runs
once per slot, with a separate allowance equal to the slow limit. The slot
restores the candidate after setup and remembers a successful setup across
restarts. A failed setup can be tried again.

The local answer runs trusted code on Unix under Tokio. The host must
authorize the checkout and the commands. They have the user's permissions.
Each command runs in its own `/bin/sh` and process group. The host supplies
the environment explicitly. The shell starts without the host's variables.
Commands should wait for their children. Cancelling a running command stops
its group. A queued job can be cancelled without waiting for a slot.
Both output streams go to the command's file under
`logs/<job>/<queue>/`, with a separate file for setup. Keep secrets out of
the commands and settings.

## When a receipt counts

Each finished try appends one JSON line to `receipts.jsonl`. The service
syncs the line before returning the answer or retrying. A restart reads
the receipts back, leaving out a cut last line and reporting damage to an
earlier line. A cancelled try supplies neither a receipt nor a measurement.

An answer belongs to the **exact commit, eval and runner settings**. The
eval includes the reading and commands in order. A new commit with the
same tree needs its own check. Even a failure or final timeout can be
collected again without running a command. Two concurrent submissions of
the same job share one answer. After a fast timeout a restart owes only
the slow try.

The local digest covers setup, the toolchain, the ordered environment,
kept folders, slots and limits. The receipt gives the platform, toolchain
and limits as values. Shell variables and setup commands stay out of it.
A host supplies only public names for settings that go into a receipt.

## The run

A host with its own service uses `start_with_evals`. A job identifies
objects without prescribing a checkout. A service publishes its settings
digest through `environment` and gives the run its receipt, with log
locations the host can read. A cancellation has no receipt. A host can
use `conformance::same_eval` to check concurrent submissions.

With no service, the run gives the local queue the host's
`Checker::settings`. It leases a slot first. Only then does it call
`Batches::evaluator` to install the pinned commit there. The checker gets
the remaining time in `within` and stops its command on expiry.

Once the host has staged the candidates, `batch_checking` lets each agent
take its next task. One turn owns the agent at a time. A failure goes
back to that agent after any turn already under way. A host keeps the
frozen source even while its folder serves the next task. The log tells
a restart which task has the agent.

The run records `eval_recorded` and gives the receipt to `Batches::checked`
before asking to publish. A published candidate keeps the answer used
for that move even across a change of runner. A failure breaks the prefix
and gives the same agent the output on its next turn. The run cancels
checks further along the chain and collects their answers before letting
another batch use the slots. A cancelled successor has no receipt. The
run builds it again on the tip that actually landed. A final timeout
can land. It writes `eval_timed_out` in place of `eval_passed`, leaves
`TaskStatus::unchecked` set and earns no increase in the window.
A later round owes the task its own eval.

## Before publication

RFC-126 adds a whole-line round. `Evals::round_runner` can supply the
service for these checks. Otherwise the run uses the same service.
The local answer doubles the slow limit, allowing at least thirty
minutes. That gives a timed-out job another budget even if its commit
is still the tip. Repeating the round with the same settings reuses
the receipt, including a timeout.

## What is left

- A client for a team's queue, supplied outside AGK.
- Known failures per runner.
- A policy for who may write to a shared cache.
- Reuse across a moved tip when the tree differs.
- A size limit on kept folders. A host that needs a hard limit can put the
  slots on a volume with a quota.
