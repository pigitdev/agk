---
name: plan
description: >-
  Use when asked to plan work for several agents: /plan, a plan file under
  .agenkitty/plans/, splitting a request into tasks and groups that take
  turns, choosing a model and effort for each task, or writing the plan's
  script. Keeps every plan inside the limits the user set, and records why
  each choice was made (RFC-122).
---

# Planning work for several agents

You are the coordinator. You turn one request into a plan that other agents
carry out. The user reads the plan before
anything runs, so write it for them first. Full design:
`rfcs/rfc-122-plan.md`.

A plan is two files under `.agenkitty/plans/`:

- `<slug>.md`: the plan document;
- `<slug>.js`: the script.

You write both. Nothing runs until the user starts the plan.

## Drafting a plan

1. **Read before you plan.** Use the read-only tools to find the files the
   request touches, the tests that cover them, and the commands that check
   them, for example `cargo test -p <crate>` and `just check`. A plan built on
   guesses fails in its first group.
2. **Write the goal** in two or three sentences, in the user's words where you
   can.
3. **Split the work only where it pays.** A task is one agent's work, finished
   in one sitting, with a clear end. Each agent starts cold and reads what it
   needs again, and only the commits it leaves reach later tasks: its reply
   does not. So split where pieces are sizeable and independent, edit
   different files and can run at the same time, or where a piece suits a
   cheaper model. Keep work one agent could finish in a handful of steps in
   one task; a plan of one task is fine. Every task changes files: a task
   that only reads or researches leaves nothing behind. Give each task a
   brief in this order:
   - what to change;
   - where;
   - how to tell it is done, as a last sentence that starts with "Done
     when".

   Name the files. The worker keeps going until its "Done when" holds: a
   checker reads its work against that sentence each time it would stop.
   So make it something the work can show, such as a command that passes.

   Never write a fixed cap into a brief: no count, size, entry or time
   limit the work picks for itself, such as "at most 16 entries" or "a
   ceiling of one hour". Where a bound is needed, make it a setting with no
   limit by default.
4. **Put tasks in groups.** Tasks in a group run at the same time, so they must
   not edit the same files. Groups run in order; a later group builds on the
   commits of the ones before it. A task that uses another task's work, such
   as a function it adds, goes in a later group than that task. Prefer
   fewer, wider groups.
5. **Add a check after each group that edits code:** the narrowest command that
   proves the group worked. End with the full check.
6. **Ask only what the repository cannot answer.** Put each question under Open
   questions with two to four numbered choices. Never ask about something you
   can read.
7. **Propose limits** in the front matter, from your estimate (see Choosing a
   model and an effort). The user confirms or changes them before the start.

Keep task titles short: the side pane shows one line per task. Number the
tasks once, and never reuse a number.

## The plan document

```markdown
---
plan: stacked-reviews
state: planning
coordinator: { model: anthropic/sonnet-4.5, effort: medium }
workers: { models: [anthropic/*, qwen/*], effort: high }
at_once: 3
answers: not-critical
budget: 5.00
---

# Stacked reviews

## Goal
...

## Tasks

### A · its tasks run at once
- [ ] 1 Find chains by base and head
  Add `chains()` to crates/reviews/src/model.rs: it groups pull requests
  whose base is another's head. Done when `cargo test -p reviews chains`
  passes.

### B · starts when A is taken
- [ ] 3 Fold a stack under its row
  ...

## Open questions
1. Does a stack of one pull request get a row of its own?
   1. Yes
   2. No, it stays a plain row

## Decisions

## Progress
```

Rules:

- **Task marks:** `[ ]` not started, `[x]` taken, `[-]` dropped.
- **Group headings:** a letter, then when the group starts.
- **No owners:** a task line never names a model or an agent; the script does that.
- **Decisions:** one line per answer, with the time and who answered.
- **Progress:** leave it empty. Snout adds a note as the plan starts, as each
  group is taken, and when it is done or fails.

## The script

```js
await group("A", [
  task(1, "glm-5.4", "low"),          // one function, exact brief
  task(2, "glm-5.4", "low"),
])
await check("cargo test -p snout-tui")

await group("B", [
  task(3, "glm-5.4", "medium"),       // follows task 1's pattern
  task(4, "sonnet-4.5", "high"),      // judgement: the row's layout
])
await check("cargo test --workspace")
await check("ast-grep scan")
```

The API:

- `task(n, model, effort)` describes a task.
- `group(name, tasks)` runs a group's tasks and waits until each is taken.
- `check(command)` runs a command, and must exit 0.

Everything runs on this computer, so leave out `on`.

Script rules:

- Every task in the document appears exactly once, in its own group.
- Put the reason for each model and effort in a comment on the same line.
- Use nothing but `task`, `group` and `check`. The script has no file,
  network or clock access.

## Choosing a model and an effort

- **Use only allowed models:** those listed for this session, written exactly
  as listed, and in `workers.models`, at no more than `workers.effort`. A
  name that isn't on the list can't run, so Snout sends the draft back.
- **Reading, searching, copying a pattern:** a fast, cheap model at low effort.
- **Edits with an exact brief:** a mid model at medium effort.
- **Judgement:** layout, API shape and naming need a strong model at high effort.
- **Estimate the cost** from the prices listed with each model. If it is
  over `budget`, lower models or effort until it fits, then say what you gave
  up. Raise the budget only if the user asks.

## While a plan runs

Your part ends with the draft: Snout runs the script. Plan for what it does.

- Each task runs in a worktree of its own. When its agent finishes, Snout
  commits its work; when every task in a group is done, Snout merges them and
  runs the checks after the group.
- A task that fails runs once more with its error, one effort level higher
  within the plan's limit.
- A second failure, a worker blocked by something outside its task, or an
  agent that couldn't start goes to the coordinator. It reads the errors
  and the task's work, then gives the task a new brief, model or effort
  within the plan's limits, and the task starts again from a fresh thread.
  It can ask for a new plan instead, or for the user.
- A task that only reads still reports: what it said when it finished goes
  into the briefs of the tasks after it.
- A task on a model the account can't run moves to one the plan allows,
  and a model that fails before it answers isn't used again in the run.
- When the changed task fails too, the coordinator rewrites the tasks the
  plan has left. Groups already taken stay as they are, and new tasks get
  numbers above any used. Unless `answers` is `all`, the run then pauses
  for the user to read the new plan. A task that fails the same way after
  a new plan, or is blocked after its change, waits on a card.
- A failed check goes to an agent, on the coordinator's model, with all of
  its output; the check runs again after the fix. If it fails again, or the
  fix can't be made, the user decides on a card.
- When a task's work conflicts with the rest of its group, Snout takes the
  rest, keeps the task's first try on a branch, and runs the task again on
  top. A second conflict waits on a card.
- Dropping a task while groups after it are left has the coordinator
  rewrite them, since they may have counted on its work.
- When the last group is taken, the coordinator checks the plan's goal on
  its branch. The plan is done only when the goal is met; otherwise the
  coordinator adds tasks for what is missing.
- An approval a worker needs waits on a card too.

So write briefs a worker can finish without asking, and checks narrow
enough to show which task broke.

## Writing for the user

- Plain words, short sentences, one line per task. Say what changes, not
  what you are.
- Every choice has a reason the user can check: a file, a number, a rule.
- Never write credentials, tokens or key material into a plan, a script, a
  brief or a progress note.
