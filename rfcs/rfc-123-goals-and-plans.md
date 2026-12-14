# RFC-123: goals and plans — one goal, carried by a plan when it is big

**Status:** Draft (design only; nothing below is built yet)
**Crates:** `agenkitty` (goal owner, the plan's goal check, `goal.plan`, `plan.write`, planning mode), `agenkitty-core` (plan front matter), `agk-tui` (status line, transcript, planning card)
**Design:** Paper file "Agk Cli", boards 20 Goal (steps A and B) and 21 Planning
**Amends:** RFC-122 (see "Changes to RFC-122")
**Relates to:** `/goal` (`crates/agk-tui/src/app/goal.rs`, `crates/agenkitty/src/supervisor/goal.rs`), the plan runner (`crates/agenkitty/src/plan/run`)

## Summary

A session has one goal at a time. A small goal is worked in the session. A big
goal flows through a plan: the plan splits it into tasks, and each task kicks
off a goal of its own on the worker that runs it. `/plan` puts the session into
planning. The agent reads but changes nothing, and it drafts the plan as a card
in the conversation, revised by every message. Start kicks off the plan's goal.

This RFC says how the two systems depend on each other: who owns the goal, what
waits on what, how each level is checked, and which rules keep them consistent.

## Decisions this records

User decisions, 2026-12-14:

- **One goal per session.** Several goals at once, and agk placing each one
  (joins a plan, here, beside, after), are dropped. Board 20 steps C to E
  are withdrawn.
- **Big goals flow through plans.** A goal that needs more than one agent
  becomes a plan, and the plan splits it into tasks.
- **Plans kick off goals.** Start kicks off the plan's goal, and the plan
  kicks off a goal for each task, from its "done when".
- **Planning happens in the session.** `/plan` drafts in the conversation,
  with revisions, until Start. It no longer drafts in the background.

## The model

```
/goal ‹condition›                        /plan ‹words›
      │                                        │  planning: reads only;
      ▼                                        ▼  every message is a revision
 ◎ goal, here ───── too big ─────▶  ◇ plan draft  (state: planning)
      │           goal.plan                    │
      │                                        │  Start kicks off the goal
      │                          one task ◀────┴────▶ two or more tasks
      │                             │                      │
      ▼                             ▼                      ▼
 the session works it      the session works it    ◇ the plan runs; groups take turns
                                                           │  each task kicks off a goal
                                                           ▼
                                                   ◎ task goal on its worker ("done when")
```

There are two levels, and no more:

| Level | What it is | Checked against | Owner |
| ----- | ---------- | --------------- | ----- |
| **Goal** | What done looks like for the session. One per session. | The session's conversation, or the plan's branch when a plan carries it. | The session, or one plan |
| **Task goal** | A task's "done when". One per task. | The worker's thread and worktree. | The worker running the task |

A plan sits between them. It is how a big goal gets done: tasks in groups, a
branch, a script and a coordinator. A plan never exists without the goal it
carries, and it carries exactly one.

## Who owns the goal

At any time the goal has one owner:

| Owner | When | The session meanwhile |
| ----- | ---- | --------------------- |
| **The session** | After `/goal ‹condition›`, or Start on a one-task plan. | Works it. Each stop is checked. |
| **A plan** | After Start on a plan of two or more tasks, or after the session hands the goal to a plan. | Free to talk. It holds no goal of its own. |

The status line says who owns it:

- **here:** `◎ goal`;
- **on a plan:** `◎ goal · plan · 2 of 4`.

## Flows

### 1. `/goal` in the session

As built today. The goal is set, the turn starts with "Work until this holds:
…", and each time the agent is about to stop the checker answers met, not yet,
or stuck.

### 2. A goal that outgrows the session

- **Who decides:** while the session holds a goal, its agent has one more tool,
  `goal.plan(reason)`. It calls it when the goal needs more than one agent, for
  example when the work reaches several crates that can be built at once. The
  reason is one line for the person.
- **Drafting:** the turn switches to planning (see flow 3) and drafts the plan
  in the conversation. The conversation so far is the drafting input, so what
  the session learned goes into the briefs.
- **Handing off the work:** before the plan takes the goal, the session commits
  the work it did for it on the current branch. This is a git change like any
  other, so in Auto it asks. The plan branches from that commit. If the person
  declines, the plan branches from a snapshot of the working tree (HEAD plus
  the uncommitted changes), and the working tree is left as it is.
- **Starting:** the plan starts on its own when it validates, has no open
  question for the person, and fits the `[plan]` defaults the person set (see
  Limits). Otherwise the card waits for Start. Either way the transcript shows
  `◇ Becomes a plan` with the reason.

### 3. `/plan` and planning

- **Planning mode:** `/plan ‹words›` puts the session into planning, and the
  mode lamp reads PLANNING. The agent reads the code and drafts. Tools that
  change files or run commands are off.
- **The draft:** the agent writes the draft with one tool, `plan.write`. It
  is the only write planning allows. agk validates each draft as it validates
  a plan today, and saves it as the plan file in state `planning` from the
  first revision, so a draft survives a restart.
- **The card:** the draft shows as a card in the conversation. It holds the
  goal and its "done when", the tasks by group, and any open questions, with
  ▸ Start and Full plan ›.
- **Revisions:** each message revises the draft. The card always shows the
  latest revision, and the transcript keeps one line per revision, for
  example "rev 3 · split task 3 into two".
- **Start:** `▸ Start` or `/start` kicks off the goal:
  - a plan of **one task** runs here: the session takes the goal, and the
    task's brief starts the turn;
  - a plan of **two or more tasks** runs with agents, and the plan owns the
    goal.
- **Leaving planning:** `/plan off` leaves planning without starting. The
  draft stays in the plan list in state `planning`, and opening it there
  carries on planning.

### 4. A plan kicks off task goals

As built today. Each task runs on a worker whose goal is its brief's "Done
when …". The worker's checker answers met, not yet, or stuck. Stuck and
`BLOCKED:` go to the coordinator.

## Checks at each level

The same checker serves both levels. It reads different evidence at each.

| Verdict | Goal held here | Goal carried by a plan | Task goal |
| ------- | -------------- | ---------------------- | --------- |
| **met** | The goal clears: "Goal met". | The plan is done; the goal clears: "Goal met". | The task is done. |
| **not yet** | The turn goes on with what is missing. | The coordinator replans with what is missing, adding tasks. | The worker goes on. |
| **stuck** | "Goal needs you"; the goal stays. | A card: "Goal needs you"; the plan pauses. | `BLOCKED`, sent to the coordinator. |
| **unchecked** | The turn ends; the goal stays. | A card; the plan pauses. | The task fails, and recovery takes it. |

- **The plan's goal check:** it runs once the last group is taken. It is a
  read-only turn in the plan's worktree, on the coordinator's model and
  effort. Its inputs are the goal, the diff from `base`, the progress notes,
  and the output of the plan's checks.
- **A plan is done only when its goal is met.** Today a plan is done when
  its last group is taken. Under this RFC, if the goal is not met by then,
  the replan adds a group for what is missing, and the plan carries on.

## What waits on what

- **Inside a plan:** as in RFC-122. A group starts when the group before it is
  taken: merged, checked and committed. The tasks of a group run at once,
  within `at_once`.
- **The plan's goal check** waits for the last group to be taken.
- **A replan for an unmet goal** waits for running agents to end, as every
  replan does.
- **The session** waits on nothing. While a plan carries the goal, the
  conversation is free.
- **Another goal** waits for the current one. `/goal ‹condition›` replaces a
  goal held here. While a plan carries the goal, agk refuses with "◎ The goal
  is on a plan · /goal clear stops it first".
- **Across sessions:** each session has its own goal. Plans from different
  sessions are independent. They may run at the same time, each within its
  own `at_once`, and agk never merges their branches into each other.

## Coherence rules

1. **One goal, one owner.** A session holds at most one goal. It is owned by
   the session or by one plan, never both.
2. **One plan, one goal.** A plan carries exactly one goal, copied into its
   `## Goal`. Its front matter records the session it belongs to.
3. **Two levels.** A task goal never becomes a plan, and a plan never starts a
   plan. A task too big for its worker ends `BLOCKED`, and the coordinator
   splits it by replanning.
4. **Tasks serve the goal.** Every task's brief says how it serves the plan's
   goal. A replan may change tasks, never the goal. A different goal is a new
   goal: clear it and set another.
5. **Each level checks its own work.**
   - A task goal is checked against its worker.
   - A plan's goal is checked against the plan's branch.
   - A goal held here is checked against the session.
   Nothing is marked done from a worker saying so.
6. **Done means met.** A plan ends as done only after its goal check says
   met.
7. **State flows from the plan to the goal.** The session never changes a
   goal a plan carries, except by clearing it.
8. **Clearing and stopping go together.**
   - `/goal clear` stops the plan carrying the goal.
   - Stopping or deleting a plan clears the goal it carries in its session.
   - A stopped plan keeps its branch and worktrees. Resuming it sets the
     goal again in its session.
9. **The work carries over.** A goal handed from the session to a plan keeps
   the session's work, through a commit or a snapshot, as flow 2 says.
10. **The person sets the limits.** A plan starts on its own only within
    limits the person set. agk never raises a limit to keep a goal going.
11. **Planning writes only the draft.** In planning mode, `plan.write` is the
    only change the session can make.
12. **No caps.** The loop "goal not met, replan" has no count. It ends when
    the goal is met, when it is stuck, when the budget runs out, or when a
    replan fails the same way twice and asks the person, as in RFC-122.

## States

| Plan state | Goal | Status line | Transcript |
| ---------- | ---- | ----------- | ---------- |
| `planning` | Not set yet | PLANNING lamp | The card, and a line per revision |
| `running` | On the plan | `◎ goal · plan · 2 of 4` | `◇ Becomes a plan`, or nothing when started from planning |
| `paused` | On the plan, paused | `◎ goal · plan · paused` | — |
| needs you (a card) | On the plan | `◎ goal · plan needs you` in amber | `◎ Goal needs you · ^/ to answer` |
| `done` | Met, cleared | — | `◎ Goal met` with the plan's name |
| `stopped` | Cleared | — | `◎ Goal cleared · plan stopped` |

## Commands

| Input | Result |
| ----- | ------ |
| `/goal ‹condition›` | Sets the goal and works it here. It replaces a goal held here, and is refused while a plan carries one. |
| `/goal` | Shows the goal and its owner; with a plan, it opens the plan. |
| `/goal clear` | Clears the goal, and stops the plan carrying it. |
| `/plan ‹words›` | Planning, as in flow 3. |
| `/start`, ▸ Start | Kicks off the draft's goal, here or on the plan. It is refused while the session holds a goal. |
| `/plan off` | Leaves planning; the draft stays in the list. |
| `/plan` | The plan list, unchanged. |

## The plan file

There are two changes to the RFC-122 format:

- **`session:`** in the front matter: the session the plan belongs to. A plan
  without it, such as one written by hand, belongs to whichever session
  starts it.
- **A plan of one task has no script.** Validation asks for a script only when
  there are two or more tasks.

`## Goal` keeps one goal. Its text is what the plan's goal check reads.

## Limits

RFC-122 has the person set or confirm every limit before the start. To let a
plan start on its own in flow 2, a new `[plan]` settings section holds
defaults for the same fields:

- the coordinator's model and effort;
- `workers`;
- `at_once`;
- `answers`;
- `budget`;
- `machines`.

The rules for these defaults:

- **Unset fields** mean the plan waits for Start, with the coordinator's
  proposal shown.
- **No limit of agk's own:** as in RFC-122, agk adds none. To let plans
  start on their own with no budget, set `budget = "none"`.

## Engine and API

- **Harnesses:** the goal owner, the plan's goal check and planning live in
  `agenkitty`, not the TUI, so another host can use them with its own
  harnesses. The plan's goal check and drafting run as read-only turns
  through `AgentHarness`, which moves drafting off agk's runner as already
  planned.
- **ACP:** the session goal meta (`_agk/session/goal`) gains `owner`,
  `{ "session" }` or `{ "plan": "<slug>" }`. Planning adds
  `_agk/plan/planning` (on, off, and the current draft) and `_agk/plan/start`.
- **Tools:**
  - `goal.plan(reason)` is offered only while the session holds a goal here;
  - `plan.write(plan, script)` is offered only in planning mode.
  - agk validates both before anything changes.

## Changes to RFC-122

- **Drafting:** `/plan ‹prompt›` no longer drafts on a background thread or
  opens the pane. It puts the session into planning (flow 3), and the
  background draft records are retired.
- **The end:** a plan is done when its goal is met, not when its last group is
  taken.
- **Replanning:** a new input, "goal not met", with the checker's note on what
  is missing.
- **Goals:** the bullet on goals under Execution adds the plan's goal check.
- **The view named Doc** is called Plan (tabs: Plan · Run · Script), as
  drawn on board 20.
- **The plan file:** gains `session:`, and a plan of one task has no script.

## Milestones

| # | Ships | Done when |
| - | ----- | --------- |
| G1 | The plan's goal check, done only when met, the replan on "goal not met", `session:` | A plan with the mock provider whose goal isn't met after its last group gets a new group, then ends done with the goal met. |
| G2 | Goal owner in agk and the TUI: status line, transcript, `/goal` refusing and clearing, stop clears | Stopping a plan clears its session's goal, and `/goal clear` stops the plan, in a TUI test. |
| G3 | Planning mode: the read-only gate, `plan.write`, the card and revisions, `/start`, one-task plans here | `/plan` drafts and revises in a session with the mock provider; Start runs a one-task plan here and a three-task plan with agents. |
| G4 | `goal.plan`, the hand-off by commit or snapshot, `[plan]` defaults and starting on its own | A goal held here becomes a plan that branches from the session's commit, and starts on its own within the defaults. |

## Testing

- **Goal owner:** unit tests for each transition in the states table, and for
  each coherence rule that can be broken (two owners, a goal changed by
  replan, a task plan).
- **Plan's goal check:** an end-to-end test on a temporary Git repository with
  the mock provider: met, not yet then met, and stuck. Each test launches with
  its environment set at spawn time, as AGENTS.md requires.
- **Planning:** the read-only gate refuses every write tool except
  `plan.write`; a draft that fails validation is shown with the reason and
  cannot be started.
- **Hand-off:** commit accepted, commit declined (snapshot), and a clean tree.
- **TUI:** `TestBackend` tests for the status line, the card and its revision
  lines, and the refusal message.

## Open questions

1. When the person declines the hand-off commit, should the plan branch from a
   snapshot (proposed here) or from HEAD alone, leaving the session's edits
   out?
2. Should a replan for an unmet goal pause for the person when `answers` is
   not `all`, as other replans do? Proposed: the same rule.
3. Should the planning card show the script, or only Full plan ›?

## Boards

- **Board 20 Goal:** steps A and B still hold. Steps C to E (four outcomes,
  the Goals pane, goals joining a plan) are withdrawn, and note 17 ("/plan
  stays as another name") no longer holds.
- **Board 21 Planning:** its card draws three goals in one draft. Under this
  RFC a draft has one goal, so the card is to be redrawn.
