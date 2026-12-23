# RFC-127: when a try stops, and what counts as checked

**Status:** Proposed.
**Crate:** `snout-run` (`src/run/`, `src/evals/`)
**Relates to:** RFC-123 (a task's goal), RFC-124 (evals on an exact commit),
RFC-126 (the round before a push)

## Summary

A task lands when its eval passes on the commit it would land as. A try
fails today in one way: the same command fails three times
(`FAILURES` in `run/engine.rs`). That leaves five gaps:

- **Alternating failures never stop.** An agent whose eval fails on `a`,
  then `b`, then `a` again carries on, because each command is counted
  apart.
- **Busy work never stops.** An agent that changes a file every turn and
  gets the same failure back carries on too. PiGit's harness calls a turn
  stuck only when nothing changed between two goal checks.
- **Time is unbounded.** Nothing limits how long a try works, so one turn
  that runs for hours holds the task.
- **A wait for an eval is unbounded.** A batch waits for its receipt with
  no deadline (`Position::check` in `run/batches.rs`). A team's eval waits
  in Mission Control's queue, which no runner leases yet, while PiGit's
  bot asks for the result every second. The tasks behind that batch wait
  with it.
- **Some passes check nothing.** An eval with no commands passes. An eval
  whose commands passed before the work began passes too, though it
  cannot tell done from not done.

This RFC stops a try when its failures stop changing, when it has failed
too often in total, or when it has worked too long. Before a person is
asked, the try gets one fresh start. No task waits for an eval longer
than `eval_wait`: past it, the work lands unchecked and owes its eval to
the next round. A landing then says how it was checked: **checked**,
**guarded** (its commands passed before the change too) or
**unchecked**.

Codex's goal loop stops after three empty turns or three turns of failed
commands, and Claude Code's after eight continuations without a tool
call. Both judge the conversation. Snout has the evidence of a pinned
commit, so its stops can use that evidence.

## What counts as checked

A landing records one of three checks.

| Check | When |
| --- | --- |
| Checked | Every command passed on the candidate, and at least one of them failed on the base or was not run there. |
| Guarded | Every command passed on the candidate and had passed on the base too. |
| Unchecked | The eval has no commands, its final try timed out (RFC-124), or its answer did not come within `eval_wait`. |

An eval with no commands no longer passes. It records `eval_unchecked`
with the reason "no command checks it", and the task lands unchecked. It
owes no eval to a round, so its mark stays. Reading statements are still
kept and shown, and still not judged.

A guarded task's commands are guards, not evidence. `cargo test` passing
before and after a change shows that nothing broke, not that the goal
holds. A guarded landing is not a failure, and the person sees which it
was.

## Before the first turn

### Commands the host won't run

`Checker` gains `admit(command) -> Result<(), String>`, which answers
`Ok` by default. `RunHandle::add_task` and `change_task` refuse a task
whose eval holds a command the checker refuses, with the checker's
reason: "`curl ...` can't run here: it reaches the network." The author
can fix the eval before any agent starts. A command refused later, when
the policy changed in between, still fails as it does today.

### The base

`Batches` gains `base(line, attempt)`, the commit the try's folder
started from and its tree, while the try is open; a host that doesn't
know answers none. Once the try's agent is at work, the run checks each
of the eval's commands on that commit in turn, one try at a time. A host
without batches checks no base, and its landings are checked or
unchecked as today.

The run keeps base jobs out of a candidate's way itself, so no service
needs an idle queue. A base command runs in an evaluator slot of its
own, the one after the service's slots, so it never shares a folder
with a candidate. It runs only while no batch or round is under way.
When one starts, the command gives way and runs again from the start
once the run is idle. Each has the checker's slow
limit. A host's own service, a team's, checks no base yet: it has no way
to keep base jobs out of a candidate's way.

`base_checked` keeps each command's result: passed, failed (with its
mark, see below) or unknown (timed out, or couldn't run). The base
does not stop anything, because an eval written for new behaviour is
meant to fail before the work. It decides the landing's check. And a
failure on the base counts as one sighting of its mark, so a candidate
that fails the same way shows the change did not touch the failure.

## Waiting for an eval

A task waits for its candidate's answer at most `eval_wait`, counted from
the moment the run submits the job. A fast timeout's slow retry counts
in the same wait. When the wait passes, the run cancels the job, records
`eval_unchecked { task, why: wait { after_ms } }`, and the task lands
unchecked as after a final timeout. It owes its eval to the next round,
which checks it on the tip. The batch's window shrinks as after a
failure, and the tasks behind it go on.

The run waits at most a minute for the answer to the cancel, so a service
that has stopped answering cannot hold the task either.

The time a task waits for an eval still does not count toward its try's
time. An agent is not stopped for a slow queue, and a slow queue never
holds a task longer than `eval_wait`. Nothing waits for a base job: a
landing whose base answer has not come is checked as if the base had not
run.

A host without batches runs one eval at a time. There the wait covers
the task's turn for the eval and its commands, each of which still has
no more than the slow limit; a command cut off by the wait leaves the
task unchecked for the wait, not timed out.

A round's probe waits at most twice `eval_wait`, as a round's runner
allows twice the slow limit. Past it, the run cancels the probe as for a
candidate, records the run's own unanswered receipt for the round, so a
restart takes the same path, and the round finishes unanswered
(`RoundResult::Unanswered { after_ms }`). The host reports it and does
not push, as for a timed-out round. Landing resumes.

## When a try stops

### A failure's mark

`eval_failed` gains a mark: the failing command's place in the list, how
it ended, and a digest of the last 200 lines of its log. The digest is
taken with the try's folder, the run's folders and durations removed,
and an absolute path reduced to its last part, since an eval slot's
folder differs from one run to the next. A duration is a number followed
directly by `ns`, `µs`, `ms`, `s`, `m`, `min` or `h`. The digest is
64-bit FNV-1a, which reads the same in every build. Noise that survives
makes two equal failures look different, so a try stops later than it
should, never sooner. Older events have no mark and count only toward
the total.

### Three stops

| Stop | When | The card says |
| --- | --- | --- |
| Repeat | A mark is seen `repeats` times in the try, counting the base. | "`cmd` failed the same way 3 times" |
| Total | `failed_evals` evals have failed in the try. | "6 evals failed in this try" |
| Time | The try's turns have taken `try_time` in all. | "Worked 2 h without its eval passing" |

A candidate whose tree an earlier failed candidate of the try already had
is that failure again. It is not run; it counts as one more sighting of
the earlier mark. Only a host with batches names trees, so only there.

The time counts turns only: `turn_ended` gains `spent_ms`, the turn's
own time. Waiting for an eval slot does not count. Each turn may take
what is left of the try's time. When that passes during a turn, the run
stops the turn as `drop_task` does, keeps the work in the folder and
records the stop; a turn due when no time is left stops without
starting. A turn that ends on its own past the limit goes on to its
eval, which may still pass. The goal check's own continuations have no
count in the run, and this time bounds them. Words the agent has not
read yet come before a stop.

Each stop records `try_stopped { task, why }`. `FAILURES` goes away: a
command that fails the same way three times stops on Repeat, and one
that fails differently each time stops on Total.

### One fresh start

The first stop in a try starts the agent again instead of asking.
`restarted { task, why }` sets the agent's thread aside, so its next
turn opens a new conversation in the same folder with the work kept.
That turn hears the task in full, as does every other task the agent
holds, since the new conversation has heard none of them. Its prompt
gains a note listing what was tried: each mark's command, how it ended,
how often, and the goal check's last reason when there was one. The counts and the clock start again. A second stop in
the same try puts the task on a "Task N failed" card with its reason, as
today. The person's Try again (`retried`) resets the counts, the clock
and the fresh start.

A long conversation can keep an agent on a path that fails. A new one
reads the code again with only the facts the run kept. The note is
written by the run from its log, with no model call.

## Limits

`RunStart` gains `limits: Limits`, read each time the run starts.

| Field | Default | Off |
| --- | --- | --- |
| `repeats` | 3 | `0` |
| `failed_evals` | 6 | `0` |
| `try_time` | 2 h | `None` |
| `fresh_starts` | 1 | `0` |
| `eval_wait` | 45 min | `None` |

`eval_wait` must be longer than the eval's own time limit, or every slow
eval would land unchecked. The default is the local slow limit (30 min)
plus 15 minutes for the queue. A run refuses to start with an
`eval_wait` at or under its slow limit, or one whose double is at or
under a round's slow limit. The slow limit is the eval service's when it
names one (`Evals::slow_limit`, a team's runner), else the checker's.

The host chooses the limits; Snout hard-codes only their defaults. In
PiGit the project sets `eval_wait`: `[assist] eval-wait` in its own
`.pigit/settings.toml`, "Wait for an eval" on its page in Settings, in
minutes from 20 to 240, read when a thread's run starts. A person's own
settings file cannot set it, so everyone running the project's threads
waits as long. Its checker's slow limit is ten minutes, so a round's slow limit
is thirty and the wait must be over fifteen. A team's runner names its
own, and a thread whose wait does not outlast it does not start.

The limits hold for each try. A conflict that sets a try aside starts a
new try with its own counts, as `failures` does today.

## What the run records

- `base_checked { task, attempt, commands, results }`, one result per
  command. `TaskStatus` gains `guarded`.
- `eval_failed` gains `mark` (`serde(default)`).
- `turn_ended` gains `spent_ms` (`serde(default)`).
- `eval_unchecked { task, why }`, with `no_commands` or
  `wait { after_ms }`. A receipt the run writes for itself, with the
  outcome `unanswered { after }`, stands for the answer that did not
  come, so a batch can publish the landing and a round can replay it.
  `TaskStatus` gains `unchecked_why`, so a host picks its words.
- `eval_passed` gains `guarded` (`serde(default)`).
- `try_stopped { task, why }` with `repeat { command, ending, times }`,
  `total { count }` or `time { spent_ms }`.
- `restarted { task, why }`.

A log written before this change replays with the counts it recorded. A
task under way when the run is upgraded gets the new rules from its next
event on.

## What a host does

These belong to each host. PiGit's bot is the first.

- **Admit.** `ShellChecker::admit` answers from `tiers::classify_command`,
  which its `check` already uses.
- **Idle turns.** A harness may end a turn with an error after a stretch
  with no event from its agent. PiGit's `SessionHarness` sees every
  session event, so it can.
- **Words.** The landed line says "(unchecked, no command checks it)" or
  "(guarded, its commands passed before the change too)", beside today's
  "(unchecked, the eval timed out)".
- **Who writes the eval.** The bot's model writes each task's goal and
  eval and its goal checks judge them. The base check and a visible eval
  keep that in sight without a gate: the task line shows the goal and
  eval, a person can change them at any time with `change_task`, and the
  agent hears of it when its turn ends. Work starts without a person's
  yes.
- **How the bot writes an eval.** Its prompt asks for a command that
  fails before the work and passes once the goal holds, the constraints
  that must not change, and when to stop with `BLOCKED:`. This follows
  OpenAI's pattern for Codex goals, "<desired end state> verified by
  <specific evidence> while preserving <constraints>". A filter that
  matches no test passes on the base, so the prompt names the test
  exactly.
- **Teams.** Until a client of the team's queue exists (RFC-124, What is
  left), a team's tasks land unchecked after `eval_wait` instead of
  waiting for ever, and the round before a push reports the same. The
  team evaluator's `receipt` must end when the run cancels: it sends
  `cancel_eval`, and Mission Control's first terminal write ends the
  poll, or a minute after the cancel when it never writes one. A team's
  run checks no base yet.
- **Words for a wait.** The landed line says "(unchecked, its eval did not
  finish in 45 min)".

## Tests

- `a_failure_seen_three_times_starts_the_agent_fresh_once`
- `a_second_stop_in_a_try_puts_the_task_on_a_failed_card`
- `failures_that_alternate_between_two_commands_stop_at_the_total`
- `a_failure_that_changes_each_time_carries_on_until_the_total`
- `a_candidate_with_an_earlier_failed_tree_is_not_run_again`
- `durations_and_the_try_folder_do_not_change_a_mark`
- `a_turn_past_the_try_time_stops_with_its_work_kept`
- `waiting_for_an_eval_slot_does_not_count_toward_the_try_time`
- `a_fresh_start_opens_a_new_thread_with_what_was_tried`
- `try_again_resets_the_counts_the_clock_and_the_fresh_start`
- `a_command_the_checker_refuses_is_refused_when_the_task_is_added`
- `a_task_with_no_command_lands_unchecked`
- `a_pass_whose_commands_passed_on_the_base_too_is_guarded`
- `a_failure_on_the_base_is_one_sighting_of_its_mark_for_its_try_only`
- `a_task_whose_command_passed_before_the_change_lands_guarded` (PiGit)
- `an_eval_past_its_wait_is_cancelled_and_the_task_lands_unchecked`
- `the_tasks_behind_a_batch_past_its_wait_go_on`
- `a_service_that_never_answers_the_cancel_holds_the_task_one_minute`
- `a_slow_retry_counts_in_the_same_wait`
- `a_round_probe_past_its_wait_finishes_the_round_unanswered`
- `an_eval_whose_commands_outlast_its_wait_lands_the_task_unchecked`
- `a_run_with_an_eval_wait_under_the_slow_limit_does_not_start`
- `a_log_from_before_the_marks_replays_with_its_counts`

## Order of work

1. `Limits` with `eval_wait`, for candidates and round probes, and
   `eval_unchecked`. A team's tasks stop waiting for ever.
2. Marks and the Repeat and Total stops, in place of `FAILURES`.
3. The fresh start.
4. The try time.
5. `Checker::admit`.
6. `eval_unchecked` for an eval with no commands.
7. Base jobs in a slot of their own, and the guarded check.
8. PiGit's host changes, with the team evaluator ending its poll on a
   cancel.

Each step lands on its own. Steps 1 to 6 need nothing from a service.

## Not in this RFC

- Running a failed command again before its receipt is final, and
  applying a runner's known failures. A failure stays final, as RFC-124
  has it.
- A token or cost budget. A host that pays per token can stop a turn
  through its harness.
- Judging reading statements, for example by a reader with the diff and
  tools.
- Noticing a task that edits the files its own eval runs.
- The client of a team's queue.

## Questions for the person

1. Are 3 sightings, 6 failed evals, 2 h, one fresh start and a 45 min
   wait for an eval the right defaults?
2. Should a guarded landing be marked on its line, or count as checked?
3. Should base jobs run only on an idle slot, as above, or always?
4. Is a visible eval the person can change enough, with no yes before
   work starts?
