# RFC-122: plans — `/plan`, the coordinator, and `/machines`

**Status:** Built, except long-lived work on a machine (`use = "run"`)
**Amended by:** RFC-123 (one goal per session, carried by a plan when it is big; `/plan` drafts in the session; a plan is done when its goal is met)
**Crates:** `snout-tui` (side pane, `/plan`, `/machines`), `snout-cli` (plan runner, the coordinator's turns, machine checks), `snout` (child threads, a script runtime), `snout-agent` (plan and machine config types)
**Design:** Paper file "Agk Cli", boards 14 Plans and 15 Machines
**Skill:** `.agents/skills/plan/SKILL.md` (how the coordinator drafts and runs a plan)
**Relates to:** RFC-121 (skills), the code-mode cell (`crates/snout/src/server/code_mode.rs`), agent threads (`crates/snout/src/server/thread.rs`)

## Summary

`/plan <prompt>` asks a coordinator agent to turn a request into a plan: tasks in
groups that take turns, a model and effort for each task, the machine each task
runs on, and the checks that must pass between groups. The plan opens in a side
pane beside the conversation and nothing runs until the user starts it. While it
runs, Snout follows the plan's script in order. The coordinator steps in only to
answer questions, change a task that keeps failing, rewrite the tasks left when
that fails too, or move a task. `/plan` alone lists every
plan in the repository. `/machines` lists the computers, reached over SSH, that
a plan may build or run on.

A plan is two files the user can read and edit: a Markdown document and a short
script. Both live in the repository under `.agenkitty/plans/`.

## Goals

- One prompt produces a plan the user can read in a minute, change, and start.
- Work that can run at once does: a group's tasks run together, groups run in order.
- The coordinator picks a model, an effort and a machine for each task, inside
  limits the user sets, and writes down why.
- A run is predictable. The script fixes what runs, in what order, with which
  checks. The coordinator cannot widen it while it runs.
- The conversation stays usable while a plan runs.
- Builds and tests can run on a bigger machine. The work always comes back to
  this computer, where the Git credentials are.

## Non-goals

- Pushing, opening pull requests or merging into the default branch. A plan
  ends with commits on its own branch; landing them is the user's step.
- Running untrusted plans from other people. A plan file from a fetched branch
  is shown, never started, until the user starts it.
- Scheduling across users or a shared queue of machines.
- Hard-coded caps. Every limit in a plan is a setting the user chooses (see
  Limits). Snout adds no timeout, size or count limit of its own.

## User surface

### Commands

| Input | Result |
| ----- | ------ |
| `/plan <prompt>` | The coordinator drafts a new plan. The side pane opens on it, focused. |
| `/plan` | The side pane opens on the list of plans. |
| `/machines` | The machines panel opens. |

### The side pane

- Opens on the right at a third of the terminal width. The pane is at least 36
  columns and the conversation at least 64; a one-column `│` divider sits
  between them.
- Below 100 columns there is no split: the focused side fills the screen, and
  its footer names the other side and whether it is busy.
- `^/` moves focus between the conversation and the pane. Each keeps its own
  draft and scroll position.
- The conversation stays drawn while the pane is focused: its composer dimmed,
  its status line unfocused.
- The pane has a tab strip, one tab per open plan plus the list. `×` closes a
  tab; closing never stops a plan.
- `z` widens the pane to the full width and back.

### Views of one plan

Each plan has three views, switched with `⇥`:

- **Doc.** The plan file, rendered. It shows the state line, the limits, the goal,
  the tasks by group and any open questions. Open questions are answered with `1`–`9`.
- **Run.** One row of squares per agent, one task per line, and the card for
  whatever needs the user.
- **Script.** The script with line numbers. `e` opens it in `$EDITOR`. It can be
  edited before the start and while paused.

Keys:

| Key | Doc | Run | Script |
| --- | --- | --- | ------ |
| `s` | start | — | start |
| `p` | — | pause / resume | — |
| `S` `S` | — | stop now | — |
| `1`–`9` | answer the open question | answer the card | — |
| `⏎` | — | open the agent's transcript | — |
| `e` | edit the plan in `$EDITOR` | — | edit the script |
| `w` | — | have a moved task wait for its machine, or a waiting one run where it can | — |

### The plan list

`/plan` with no words lists every plan in the repository, one line each:

- a square coloured by state;
- the plan's name;
- a state word on the right.

`d` pressed twice deletes the chosen plan, unless it is running: its files,
its worktrees, and the plan's branches whose commits are all on another
branch. A branch with work of its own stays, and Snout says which.

Plans that need the user come first. `n` or the **+ New plan** row at the top
starts a new one.

### The conversation while a plan runs

- **Transcript:** a plan that needs the user adds one notice to the transcript,
  for example "◇ Stacked reviews needs you · lanes asks about task 4 · ^/ to answer".
- **Status line:** keeps a chip, for example "▪ 1 plan needs you" or "▪ 1 plan at work".
- **Nothing else:** a plan never writes into the conversation.

### Drawing conventions

- **Groups:** each has a colour (A `#C4A4FE`, B `#5ED9E6`, C `#FEA668`, D `#F387C7`,
  E `#BCE177`). A task line starts with a `▌` bar in its group's colour.
- **State squares:** `▪`, coloured by state:

  | State | Colour |
  | ----- | ------ |
  | working | the group's colour |
  | waits on you | amber |
  | failed | red |
  | taken | green |
  | not started or idle | dark |

- **Agent timeline:** one `▪` per time slot, coloured the same way.
- **Working tasks:** end in a spinning braille grid, `⣾ ⣽ ⣻ ⢿ ⡿ ⣟ ⣯ ⣷`, one frame per
  redraw tick. A shimmer moves across the title: a band of brighter cells, one
  cell further each tick.
- **Reduced motion:** with `NO_COLOR`, or `[tui] motion = "reduced"`, the spinner is
  a still `⣿` and there is no shimmer.

## The plan file

Path: `.agenkitty/plans/<slug>.md`. The slug comes from the plan's name.

```markdown
---
plan: stacked-reviews
state: planning            # planning | running | paused | done | stopped
coordinator:
  model: anthropic/sonnet-4.5
  effort: medium
workers:
  models: [anthropic/*, qwen/*]
  effort: high              # the most any task may use
at_once: 3                  # agents running at the same time
answers: not-critical       # all | not-critical | none
budget: 5.00                # optional; no budget when absent
machines: [here, build-box] # optional; `here` alone when absent
branch: plan/stacked-reviews
base: 41b0c2e
---

# Stacked reviews

## Goal
Reviews shows a stack of pull requests as one row, folded under its base.
Keep the commit lane.

## Tasks

### A · its tasks run at once
- [ ] 1 Find chains by base and head
  Read crates/reviews/src/model.rs and say how a chain is found. No edits.
- [ ] 2 Read the Reviews row model

### B · starts when A is taken
- [ ] 3 Fold a stack under its row
- [ ] 4 Keep the commit lane
- [ ] 5 Cover folded stacks with tests

### C · starts when B is taken
- [ ] 6 Photograph both themes

## Open questions
1. Does a stack of one pull request get a row of its own?
   1. Yes
   2. No, it stays a plain row

## Decisions
- 09:14 You: a stack of one stays a plain row.

## Progress
- 09:18 Started group A.
- 09:27 Taken: group A, a41c9e2.
- 09:31 Moved task 5 here: build-box is busy (load 15 of 16) and its rule is "when idle".
```

Rules:

- **Task lines:** each is `- [ ] <n> <title>`. `[ ]` is not started, `[x]` taken, `[-]`
  dropped. Numbers are unique in the plan and never reused.
- **Task brief:** indented lines under a task line are its brief: what to do,
  where, and when it is done. The worker receives the brief, the goal, and the
  Decisions section.
- **Groups:** a `###` heading is a group: a letter, then a line saying when it
  starts. A group's tasks must not edit the same files. The coordinator checks
  this when drafting, from the files each brief names.
- **No owners:** no task line names an agent or a model. Those live in the script.
- **Progress:** each note starts with one of `Started`, `Taken`, `Learned`,
  `Asked`, `Moved`, `Failed` or `Done`. Snout appends these; the user may add their own.
- **Parsing:** the file is parsed strictly. A file that doesn't parse is shown with
  the error and the line, and cannot be started.

An event log beside the plan, `.agenkitty/plans/<slug>.log.jsonl`, records every
state change, decision, question, answer and move with a time. The Run view and
resuming after a restart read it. The Markdown file stays the readable record.

## The script

Path: `.agenkitty/plans/<slug>.js`. The coordinator writes it with the plan.

```js
await group("A", [
  task(1, "glm-5.4", "low"),                         // reading: here
  task(2, "glm-5.4", "low"),
])
await check("cargo test -p snout-tui")

await group("B", [
  task(3, "glm-5.4", "medium", { on: "build-box" }), // builds the workspace
  task(4, "sonnet-4.5", "high"),                      // judgement, no build: here
  task(5, "haiku-4.5", "low", { on: "build-box" }),  // runs the tests
])
await check("cargo test --workspace", { on: "build-box" })
await check("ast-grep scan")                          // ast-grep is only here

await group("C", [task(6, "glm-5.4", "low")])
```

### API

| Call | Meaning |
| ---- | ------- |
| `task(n, model, effort, { on })` | Describes task `n`. Calling it starts nothing. `on` names a machine; leaving it out means this computer. |
| `group(name, tasks)` | Starts the tasks, never more than `at_once` agents in all, and resolves when each is taken or dropped. |
| `check(command, { on })` | Runs a command in the plan's worktree on a machine. A non-zero exit fails the check. |

### Before the start, Snout validates the script

- Every task in the plan appears exactly once, in a group whose name matches
  its heading.
- Each model is allowed by `workers.models`.
- Each effort is no higher than `workers.effort`.
- Each `on:` is listed in `machines`.
- The machine's `use` allows the work: `build`, or `both`.

A script that fails validation is shown with the reason and cannot be started.

### Runtime

- **Engine:** the script runs in its own QuickJS context, separate from the
  `code.run` cell, which calls the session's tools in a process of its own. Like
  that cell, the plan runner has no time limit: it runs until the plan is done,
  paused or stopped.
- **Globals:** the context has only `task`, `group` and `check`. There is no file,
  network, environment, clock or random access, so a script always runs the
  same way.
- **Pausing and resuming:** pausing waits for running agents to reach a stopping
  point, then holds the script. It doesn't wait for the coordinator to answer
  about a failed task, or to rewrite the plan: nothing changes until it answers,
  so it is asked again on resume. Resuming continues from the event log;
  finished tasks are not run again.
- **Silent models:** `[agent] model_silence_seconds` fails a model request
  that has sent nothing for that long, so a provider that never answers
  doesn't hold a task. Unset, Snout waits as long as the model takes. The failed
  task goes to the coordinator like any other.
- **Stopping:** stopping ends the run at once. Agents stop where they are,
  their worktrees stay, and resuming carries the plan on from its log.
- **Changes while paused:** an edited script is validated again before it
  resumes. A task already taken cannot be moved into a later group.

## The coordinator

The coordinator is an agent thread with its own model and effort. Its skill,
`plan`, holds its instructions.

### Drafting

Inputs:

- the prompt;
- a summary of the conversation;
- read-only repository tools (`fs.read`, search);
- the model catalogue, with prices and limits from Models.dev;
- the person's machines that take builds, with each one's `when`.

Outputs: the plan file, the script, and an estimate of the cost.

It may ask open questions in the plan, but only ones the repository cannot answer.

### Choosing a model and an effort

- **Stay inside the limits:** use only models in `workers.models`, at no more than
  `workers.effort`.
- **Match the work:**
  - reading, searching and copying a pattern: a fast, cheap model at low effort;
  - edits with an exact spec: a mid model at medium effort;
  - layout, API shape, anything that needs judgement: a strong model at high effort.
- **Say why:** the reason goes in the script comment beside the task.
- **Cost:** add up each task's expected tokens at the catalogue prices. If the
  estimate is over the budget, cut models or effort before asking the user.

### Choosing a machine

A task or check goes to another machine only when all of these hold:

1. The machine is in `machines`, and its `use` allows the work.
2. Its `when` rule holds when the work starts, checked over SSH then.
3. Every tool the work needs was found on it.
4. The work does not need anything that stays on this computer:
   - Git credentials, so no pushing or fetching private remotes;
   - tools found only here;
   - the user's display.

The coordinator names the machine in the script, where the work asks for one:
builds and tests go there, while reading and judgement stay here, because
copying files costs more than it saves. When the named machine can't take the
work, Snout looks at the others in the order `machines` lists them, this computer
first when it is among them.

The reason goes in the script comment.

### While a plan runs

Snout asks the coordinator one thing at a time, each in a read-only turn that
ends with a JSON answer. It has no shell and cannot write files. Any harness
that runs a turn can do this, so there are no tools to offer it.

| Asked | Answers |
| ----- | ------- |
| A worker's question, when the `answers` limit allows | `answer` with a choice and its basis: the decision, file or rule it rests on; or `ask`, which leaves it to the user. |
| A task that keeps failing | `retry` with a new brief, model and effort; `replan`; or `ask`. |
| The tasks left, after a replan is called for | The new plan and script. |
| The plan's goal, once every group is taken | `met`, `not_yet` or `stuck` (RFC-123). |

What it cannot do:

- raise a limit;
- add a task or a group, or change the script, except in a replan after a
  task failed;
- answer a question the `answers` limit keeps for the user.

### Question routing

A worker that needs a decision ends its turn with `QUESTION:`, or `CRITICAL
QUESTION:`, and two or more numbered choices. Asking isn't failing: it costs
no retry. The worker carries on, on the same thread, once it is answered.
A question waits through a pause or a restart.

1. **The plan itself:** decisions already in the plan answer the question.
2. **The coordinator:** answers next, if the `answers` limit allows it:
   - `all` lets it answer everything;
   - `not-critical` lets it answer everything except questions marked critical:
     anything that deletes data, changes a public API, or adds a dependency;
   - `none` sends every question to the user.
3. **The user:** anything left comes as a card in the Run view.

Each answer becomes a line under Decisions, and every task that starts after
it is told.

## Execution

- **Branch:** at the start, Snout creates `plan/<slug>` from the current `HEAD` and
  records `base`. The user's working tree is never touched.
- **Tasks:** each task runs as a child agent thread in its own worktree on branch
  `plan/<slug>.t<n>`. Git can't hold a branch `plan/<slug>` and branches under
  `plan/<slug>/` at once.
- **Worker tools:** a worker uses the tools of the user's permission profile, with
  the worktree as its root.
- **Taking a group:** when every task in a group is done, Snout merges their
  branches into `plan/<slug>`, runs the checks after the group, and commits as
  "Group B: <titles>". The group is then taken.
- **Merge conflicts:** on a conflict, the coordinator re-briefs one task to rebase.
  A second conflict asks the user.
- **Goals:** a task's brief ends with "Done when …". That sentence is its worker's
  goal: each time the worker would stop, a checker model reads its work against
  it and sends back what is missing, until it holds or the checker finds the
  worker stuck. `/goal` gives the main session a goal the same way.
- **Failures:** a failed task gets one retry, one effort level higher within the
  plan's `workers.effort`. Its group waits; other agents keep working. A worker
  ending with no reply and no changes has failed.
- **Blocks:** a worker blocked by something outside its task answers
  `BLOCKED: <why>`, and so does one whose goal the checker finds stuck. A block
  gets no retry.
- **Recovery:** a second failure, a block, or an agent that couldn't start,
  such as one on a model the account doesn't offer, goes to the coordinator
  in a read-only turn. It answers `retry` with a new brief, model and effort,
  which Snout checks against the limits and the models the account offers; the
  task starts again from a fresh thread, and a progress note records why. It
  can answer `replan` or `ask` instead.
- **Replanning:** when a changed task fails, or the coordinator calls for it,
  the coordinator rewrites the tasks left once the running agents end. Snout
  checks the new plan as it checks a draft, and refuses one that moves a
  taken task or reuses a task number. It writes both files at once, keeps
  the plan trusted, and starts every unfinished task again from nothing.
  With `answers: all` the run carries on; otherwise it pauses for the user
  to read the new plan. A changed task that is blocked, or a failure that
  comes back the same way after a new plan, asks the user. The card for a
  failed task offers run it again, replan, drop it, or stop the plan.
- **Failed checks:** a plan-wide check asks the person to retry, skip or stop.
  It starts no worker on the plan branch. A failed task eval goes back to the
  worker that did the task (RFC-124).
- **The end:** when the last group is taken the plan is done. Snout pushes nothing.

## Machines

### Registry

Machines are personal, so they live in the user's config directory, not the
repository: `<config>/machines.toml`.

```toml
[[machine]]
name = "build-box"
host = "build-box"          # an ~/.ssh/config alias, or user@host[:port]
folder = "~/snout-work"     # each plan works in its own copy under here
use = "build"               # build | run | both
when = "idle"               # always | idle | on-battery
```

- **This computer:** always present as `here`. It cannot be removed, and plans,
  merges and commits always happen on it.
- **`idle`:** no other Snout plan has a command running on the machine, and its
  one-minute load average is below its core count. Both numbers come from the machine; Snout
  picks no threshold.
- **`on-battery`:** this computer is running on battery. Linux reads it from
  `/sys/class/power_supply`, macOS from `pmset`.

### Adding and checking a machine

- **Panel:** `/machines` lists this computer, then the ready machines, then the
  offline ones. A **+ Add machine** row comes first, and `a` does the same.
- **Host:** the field completes from `~/.ssh/config`.
- **The check:** one read-only SSH connection runs a fixed script that reports:
  - `uname -sr`, `nproc`, memory, free disk under `folder`, and the load average;
  - `command -v` for the tools Snout knows, plus `git`, `rsync` and `sh`;
  - whether `git ls-remote` reaches the plan's remote, read-only.

  It changes nothing on the machine.
- **When it runs:** on add, on `t`, and before each task or check that is sent to
  the machine. That last one asks only what decides whether the machine takes
  the work: its load, other plans, its disk, `git`, and the program a check
  starts with.
- **Offline:** a machine that does not answer is shown as offline and gets no new
  work.

### SSH

- **Flags:** Snout runs the system `ssh` with `-o BatchMode=yes`,
  `-o StrictHostKeyChecking=yes`, `-o ForwardAgent=no`, and no `SendEnv`.
- **Host keys:** a host whose key is not in `known_hosts` stops the add; Snout never
  accepts a new host key for the user.
- **Keys:** Snout stores no SSH keys and no passwords. It uses the user's SSH config
  and agent.
- **Environment:** remote commands run under `env -i` with an explicit `PATH`,
  `HOME` and `LANG` read from the machine's login shell. Nothing from this
  computer's environment is forwarded.
- **Timeouts:** Snout sets none. A connection that fails, under the user's own SSH
  settings, marks the machine offline.

### Building on a machine

- **What runs there:** a task's worker stays here, and reads and edits its
  worktree here. It gets one more tool, `machine.run`, for a command on the
  machine. A check on a machine is one such command.
- **Sending:** before each command Snout commits the worktree as it stands, with
  no history, and pushes that commit over SSH into
  `<folder>/<slug>-<session hash>/`, where the command's own copy checks it out.
  Git finds what changed, deletions among it, which `rsync --files-from` would
  miss. Files Git ignores, such as `.env`, stay here, and so do Snout's own files.
- **Build cache:** what a build leaves in an ignored folder stays for the task's
  next command. `$PLAN_CACHE` is a folder every task of the plan shares.
- **Bringing it back:** Snout commits what the command left, fetches that commit,
  and applies the difference to the worktree here. The change goes in whole or
  not at all, and never writes Snout's own files or outside the worktree. What a
  check changes stays there.
- **No Git credentials:** both transfers run over Snout's own SSH connection, so
  the machine reaches no remote.
- **Stopping:** each command has a process group of its own. When the
  connection closes, the group ends, whatever it left running.
- **Cleaning up:** when the plan is done or deleted, its folder goes from each
  machine it used. Snout removes only a folder it marked as its own.
- **Commits:** they happen here, like every other task's.
- **Running on a machine** (`use = "run"`): long-lived work starts there and
  keeps running. Examples are a preview server or a GPU job. The plan records
  how to stop it, and **Stop** on the plan stops it.

### Permissions

- **Same approval path:** remote commands go through the same approval path as
  `process.run`, and the approval names the machine.
- **No local sandbox:** the bubblewrap sandbox does not apply on another machine.
  Remote commands are therefore Ask by default.
- **Exceptions:** two kinds run without asking:
  - checks written in a script the user started;
  - worker commands, when the project's `[policy]` sets `command_mode = "allow"`.
- **Machine failures:** a task on a machine that stops answering fails, and its
  one retry goes to another allowed machine, at the same effort. The next
  failure goes the way of any other. A lost machine gets no more of that task.
- **Moves:** when a machine can't take a task as it starts, Snout moves the task
  itself. The Run view says why, and so does the plan's progress. `w` has the
  task wait for its machine instead: it takes none of the plan's `at_once`
  while it waits, and starts there once the machine's rule holds. `w` again
  ends the wait.
- **Nowhere to go:** when no allowed machine can take the work, the task or
  check fails with each machine's reason.

## Limits

Every limit is a field in the plan's front matter, set or confirmed by the user
before the start:

- the coordinator's model and effort;
- `workers.models` and `workers.effort`;
- `at_once`;
- `answers`;
- `budget`;
- `machines`.

Defaults:

- **Proposed by the coordinator:** `at_once`, `answers`, `budget` and the
  workers, from the estimate. The user can change any of them in the Doc view.
- **Unset fields:** no `budget` means no budget, and no `machines` means `here`
  only.
- **The budget:** a run adds up what each of its threads cost: its workers'
  and the coordinator's turns, with their goal checks and compactions. Once
  that reaches `budget`, nothing new starts. Agents at work finish, so a run
  can end a little over. A card then offers to raise the budget, carry on
  without one, or stop the plan. The choice is written to the plan file. When
  a model has no known price the budget can't be kept, and the card says so.
  Drafting the plan is the session's cost, not the run's.
- **Nothing hidden:** Snout adds no timeout, size, retry-count or concurrency limit
  of its own. The built-in rule is "retry once, then the coordinator changes the
  task, then it replans, then ask". It is a behaviour, not a cap, and the skill
  states it. Each step that asks the coordinator again stops when its answer
  fails the same way twice.

## Security

- **Credentials:** any credential Snout handles stays in `SecretString`. None is
  copied to a machine, and none appears in a plan, a log, a progress note or a
  tool result.
- **Input is fallible:** a plan file, a script, a machine's check output and a
  worker's answer may all be wrong. Each one that fails to parse is an error
  shown to the user, never a guess.
- **Checks in the execution path:** authorization and isolation are checked
  where the command runs:
  - local commands in a worktree use the sandbox;
  - remote commands ask unless the rules above allow them.
- **Untrusted plans:** a plan file the user did not write here, for example one
  that came with a fetched branch, opens in Doc view with **Start** disabled.
  The user can start it after reading it with `s` held for a second.

## Milestones

| # | Ships | Done when |
| - | ----- | --------- |
| P1 | Plan file format, `/plan <prompt>` drafting, side pane with the Doc view, `/plan` list | A prompt produces a valid plan file and script; the pane follows the width rules; nothing runs. |
| P2 | Script validation and runner, worktrees, the Run view, checks, retry once | A local three-group plan runs to done on a test repository with the mock provider. |
| P3 | Question routing, the coordinator's run-time tools, progress notes, resume after restart | Killing Snout mid-plan and starting it again resumes without rerunning finished tasks. |
| P4 | `/machines`, the check, building and running on a machine, moves | A plan builds on a test SSH host (a local `sshd` fixture) and its diffs come back. |
| P5 | Narrow terminals, reduced motion, docs | The guide covers `/plan` and `/machines`; the TUI tests cover the width rules. |

## Testing

- **Plan file:** parse and print round trips, and rejection with a line number for
  each broken rule.
- **Script:** validation for each rule, and the runner against a fake clock-free
  scheduler.
- **Runner:** an end-to-end test on a temporary Git repository with the mock
  provider. Each test launches with its environment set at spawn time, as
  AGENTS.md requires.
- **Machines:**
  - the check parser on recorded outputs;
  - the SSH runner behind a trait, so the planner is tested without a network;
  - one fixture test against a local `sshd` started for the test.
- **TUI:** `TestBackend` tests for the 36/64/100 column rules, the tab strip, the
  squares and bars, and the reduced-motion frames.

## Open questions

1. Should plan files be committed? The default proposed here is to leave
   `.agenkitty/plans/` to the user's `.gitignore`.
2. Should a finished plan offer to open a pull request, or stay out of
   publishing entirely?
3. Is JavaScript the right script language, or would a declarative TOML file be
   easier to review? JavaScript is proposed because the QuickJS engine is
   already in the tree and comments sit naturally beside each choice.
4. Should `run on` work started by a plan stop when the plan is done, or keep
   running until the user stops it?
