# RFC-124: evals on the commit a task would land as

**Status:** The service and its local answer are built. The run still uses `Checker`.
**Crate:** `agenkitty-run` (`src/evals/`)
**Relates to:** RFC-122 (a plan's checks), RFC-123 (a task's goal)

## Summary

An agent finishes a task. The run has the commit it would land and wants to
know whether the task's commands pass on that commit. It can give the agent
its next task while it waits. The agent may have run the same commands during
its turn. Those checks were for the agent.

`Evals` is what the run will ask. A host with no other answer can open
`LocalEvals` on this computer. Where the jobs wait and how they run belong to
the service. What to do with the answer belongs to the run.

## What the run will do

1. Make the candidate on the line the task would land on. Keep the commit
   available to the runner. Give `submit` an `EvalJob` with the full Git ids of
   the commit and tree, the commands in order and whether they need a build
   folder. A host can require a digest or accept the runner's own.
2. Keep the `JobId` with the task and let the agent carry on. Call `outcome`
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
| It needs a build folder, or has no measurements | Slow |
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

Only a pass can stand in for a new eval. It needs the **same tree, same
commands in order and same environment digest**. Two commits with the same
tree can share a pass. The list of files a compiler saw plays no part.
Taking a pass runs no commands and adds no measurement.

The local digest is the Git blob id of the settings encoded as JSON with
environment names in order. Setup, environment values, kept folders, slot
counts and time limits all count. The host should put the toolchain version
in those settings if it can change independently of the source.

## What is left

- Have the run make the candidate, submit the eval and act on its answer.
- A client for a team's queue, supplied outside AGK.
- Known failures per runner.
- A policy for who may write to a shared cache.
- Reuse across a moved tip when the tree differs.
- A size limit on kept folders. A host that needs a hard limit can put the
  slots on a volume with a quota.
