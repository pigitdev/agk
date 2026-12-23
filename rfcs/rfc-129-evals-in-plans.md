# RFC-129: evals and added tasks in a plan

**Status:** Built, E1 to E4.
**Crates:** `snout-agent` (plan file, run status), `snout-run` (`src/evals/`), `snout-cli` (plan engine), `snout-tui` (plan pane)
**Relates to:** RFC-122 (plans), RFC-123 (goals), RFC-124 (evals)
**Board:** 22 Evals, in the Paper file "Agk Cli"

## Summary

A task in a plan ends when a model says its goal holds. Nothing runs the
task's own tests until the group is taken, and a check that fails there
can't say which task broke it.

This RFC gives a task an **eval**: commands that must pass on the task's own
commit before it counts as finished. A failure goes back to the agent that did
the work. The Run view shows each eval, and its output is one key away.

It also lets the person **add a task** to a plan that is running, without
stopping the agents at work.

## Where things stand

- **Two engines.** RFC-124's evals are used by the run that starts empty
  (`snout-run/src/run/`). A plan runs on its own engine
  (`snout-cli/src/plan/run/engine.rs`), which never calls them.
- **Batches.** `start_with_evals` needs a `Workspaces` that offers `Batches`.
  `GitWorktrees`, which plans use, offers none. A plan can use the service
  itself, `Evals`, without either.
- **No sandbox.** `LocalEvals::open` runs commands with the user's full
  permissions. A plan's checks run in the command sandbox.
- **No progress.** `Evals` says how a job ended, but not whether it is queued or
  running.
- **Adding work.** Only a replan can add a task. It waits for the running agents
  to end and starts every unfinished task again.

## Goal, eval, check

| | Judges | Who judges | When | A failure goes to |
| --- | --- | --- | --- | --- |
| **Goal** | A task's "done when" | A model | Each time the worker would stop | The same turn |
| **Eval** | One task's commit | Commands | Once the goal holds | The task's agent |
| **Check** | The plan's branch | A command | Between groups | The person |

An eval sees one task's work alone. Two tasks can each pass and still break
together, so checks stay as they are.

## The plan file

A line in a task's brief that starts with `Eval:` is one command. Several
lines run in order, and the first failure ends the eval.

```markdown
- [ ] 4 Keep the commit lane
  Read crates/reviews/src/lane.rs first.
  Done when a folded stack keeps its lane in both themes.
  Eval: cargo test -p snout-tui reviews::lane
```

- The coordinator writes the evals with the plan, using the narrowest command
  that covers the task. A task that only reads has none.
- `PlanTask` gains `evals()`. `done_when()` takes everything after "Done when"
  today, so it must leave out `Eval:` lines.
- An empty `Eval:` is a parse error, shown with its line.
- The Doc view shows each task's eval under its title, so the person reads
  every command before Start. The brief is already part of the plan's trust
  fingerprint, so an edited command asks for trust again.

## Running an eval

1. The worker's goal holds and Snout commits its work, as today.
2. The engine submits that commit and the task's commands. The task is
   `Checking`. Its agent no longer counts toward `at_once`, so another task can
   start.
3. The answer decides what happens next:

| Answer | The task |
| --- | --- |
| Passed | Finished. |
| Failed | Failed, with the command, how it ended and the end of its log. |
| Timed out | Finished, marked **unchecked**. Only with a limit the person set. |
| Couldn't run | A card: run it again, take it unchecked, or stop the plan. |

- **A failure** takes RFC-122's path for a failed task. The same thread gets
  another turn, one effort level higher. A second failure goes to the
  coordinator, then to a replan, then to the person. That last card also offers
  **Take it unchecked**.
- **No changes.** A task with an eval but no commit is evaluated on the commit
  its worktree started from.
- **Conflicts.** A task that runs again after a merge conflict has a new
  commit, so its eval runs again.
- **Pause** lets running evals end and submits no more. **Stop** cancels them.
- **Resume.** The log records the eval owed and its answer. The service finds a
  finished answer by its receipt, so nothing that ended runs twice.

### Agents can't weaken an eval

A worker can't edit the plan. When the coordinator changes a failing task with
`retry`, its eval stays as it was. A replan may change or drop an eval, but the
run then **pauses for the person, even with `answers: all`**, and the note names
the old and new commands. Commands added after the old ones ask for more, not
less, so they don't pause it.

A worker can still edit the tests an eval runs. The diff shows that, and the
goal check reads it. This RFC doesn't prevent it.

## The service

One `LocalEvals` per running plan, in `evals/` beside the plan's worktrees. The
folder allows one service at a time, and the plan's run lock already ensures
that. A plan that is done gives back its slots and keeps each eval's output.
Deleting the plan deletes the folder.

Changes to `snout-run`:

1. **A checker for clone slots.** A new constructor takes a `Checker`. Slots
   keep their own clones, and each command goes through `Checker::within`. Snout
   passes `SandboxChecker`, so an eval gets the same sandbox and network rule as
   a check. The slot is the writable root; the repository stays read-only.
   A slot's Git folder is beside the slot, not in it, and Snout always tells its
   own Git where that is. A command can write anywhere in its slot, and Git runs
   programs its configuration names, so a Git folder in the slot would let a
   command run something outside the sandbox.
2. **A complete digest.** It also covers the sandbox settings and the
   workspace's folder inside the repository. Changing either makes old receipts
   miss.
3. **Progress.** `Evals::progress(job)` is a watch on whether the job is queued
   or running, and where its output goes. It defaults to `None`.
4. **An optional limit.** `LocalSettings::slow_limit` becomes an `Option`. A
   plan leaves it out unless the person sets one. The run that starts empty
   bounds its wait by this limit, so it still requires one.

There is no fallback to running unsandboxed. Where Snout has no command sandbox,
the eval couldn't run, and the card says why.

### Settings

```toml
[evals]
fast_slots = 2        # evals that usually end within fast_limit
build_slots = 1       # all the others
fast_limit = "10s"    # past this, an eval moves to a build slot
keep = ["target"]     # untracked folders a slot keeps between evals
# limit = "30m"       # none unless you set it
```

`fast_limit` ends no eval for good: one that overruns starts again in a build
slot. A new `cargo test` command therefore loses up to ten seconds, once per
plan. Each slot keeps its own build folder, so slots cost disk space.

## Adding a task

`a` in the Run view opens one line at the foot of the pane. The person says what
they want in their own words.

1. The coordinator reads the plan and the branch in a read-only turn and drafts
   one task: title, brief, "done when", eval, model, effort and group.
2. Snout checks the draft against the plan's limits, as it does a replan.
3. A card shows it: **1 Add it, 2 Change it, 3 Drop it**. "Change it" takes more
   words and drafts again.
4. Adding writes the plan and the script together, records `TaskAdded`, keeps
   the plan trusted and adds a progress note.

Rules:

- **Placement.** The task joins a group that hasn't started, or a new group at
  the end. It never joins the group at work, whose tasks were checked for
  touching different files.
- **Agents carry on.** Nothing restarts. The engine reads the new steps when the
  current group is taken.
- **The goal stays.** If the words ask for something the plan's goal doesn't
  cover, the coordinator says so and drafts nothing. If a task already covers
  them, it names that task.
- **One at a time.** `a` is off while a draft is open, and while a replan is
  being written.
- **A replan ends it.** A draft still open when the coordinator starts to rewrite
  the plan is let go, with a progress note that keeps the person's words.
- **An edited script.** If the script changed since the run read it, adding is
  refused until the plan is paused and carried on.
- **When.** Running or paused. Adding to a paused plan leaves it paused, and
  carrying it on meanwhile keeps the draft open. A finished plan's goal is met, so new work starts
  with `/goal` or `/plan`.

## What the TUI shows

One line per task, as now. The right-hand end says where it stands:

| Text | Colour | Means |
| --- | --- | --- |
| `eval queued` | muted | Waits for a slot |
| `⣾ eval 12s` | teal | Running |
| `finished ✓` | muted, green mark | Its eval passed |
| `finished` | muted | It has no eval |
| `unchecked` | amber | Finished or taken without a pass |

- **A failed eval** adds two rows under its task: the command, then how it ended
  and where it went. They go once a later try passes.
- **`o`** opens the chosen task's eval output: the command, ending, time, commit
  and log. `←` and `→` move between tries. A running eval follows its log.
- **The end.** A finished plan lists its evals, with unchecked tasks first.
- **Quiet.** A failed eval sends no notice to the conversation, because its agent
  is already on it. A card does, like any other.
- **Without colour** every state still has its own words.
- **`↑` and `↓`** pick a task, for `⏎` and `o`. Past the first and last task they
  scroll.

`RunTask` gains `eval` and `TaskRunState` gains `Checking`. Logs from before
this RFC still read, and their tasks show no eval. The request to add a task is
`_snout/plan/run_add_task`, with the person's `words` and, to change a draft, that
draft as `changes`. The run status holds the open draft in `adding`.

## Security

- Plan files are input. An eval runs only in a trusted plan, in the sandbox.
- Eval output can hold anything a command prints. Snout redacts the part sent to
  an agent; the log on disk stays whole, as a check's does.
- Slots get the environment a check gets, and no credentials.

## Milestones

| | Builds | Done when |
| --- | --- | --- |
| **E1** | `Eval:` lines, the four service changes | A sandboxed eval in a clone slot can't write outside it, and a receipt survives a restart. |
| **E2** | Evals in the plan engine, `[evals]` | With the mock provider, a failing eval sends the task back and a second try passes. |
| **E3** | Run view, Doc view, `o` | Every state in the table draws at 58 columns, with and without colour. |
| **E4** | `a`, the draft and its card | A task added while a group works runs in a later group, and no agent restarts. |

E1 to E3 ship together. E4 stands alone.

## Not here

- **Bots.** A bot is a host of its own and can use the same service.
- **Evals on other machines.** An eval runs here, even when its task ran
  elsewhere.
- **Checks through the service.** They would gain receipts and slots, but lose
  the warm build in the plan's worktree.

## Open questions

1. Should a one-task plan, which runs in the session, run its eval too?
   Proposed: not at first. The session already runs its own tests.
2. Should the session's agent be able to add a task when asked in the
   conversation? Proposed: later, through the same card.
