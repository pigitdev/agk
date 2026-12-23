# RFC-131: ship

**Status:** Built.
**Crates:** `snout-agent` (`src/ship/`), `snout-cli` (`src/shipping/`, the `ship` tool, `src/acp/ships.rs`), `snout-tui` (`/ship`)
**Board:** 16 Ship, in the Paper file "Agk Cli"

## Summary

`/ship` takes the conversation's work to its merge. The agent commits it with
the `ship` tool, and pushes it once the person says so. From then on Snout
watches: a second reader reviews the change, real bugs are fixed, failing
checks and reviewers are answered, and the base branch is merged in when it
moves. The watch ends when somebody merges or closes the pull request. Snout
never merges it.

## The `ship` tool

`action: commit` works on this machine only.

- It runs the commands under `[ship] before` in `.agenkitty/recipes.toml`
  (RFC-130) first. When one fails, nothing is committed and no branch is made.
- On the base branch it makes the branch the agent named. Elsewhere it commits
  to the branch that is checked out.
- It commits the files the agent named and nothing else. What the person had
  staged stays staged. Files that hold keys, or text that looks like one, stay
  out whoever names them. The result names every changed file that stayed out.
- No git hook runs. The checks are the recipe's.

In Auto it runs without asking when the recipes are trusted or their commands
are confined to the sandbox. In Manual it asks.

`action: push` pushes the branch and opens a pull request, as `[ship] pr`
says: `draft`, `ready` or `none`.

- It always asks, in Auto and where the policy allows the tool too, and the
  question offers no Always. It shows the branch, where it goes, its commits,
  the title and body, the checks, what follows, and any git setting of the
  repository that would run a program.
- What the person allowed is sealed: another commit, remote or git setting
  makes it another push, which asks again.
- It never pushes the base branch and never forces.
- The pull request goes through the person's own `gh`. Snout keeps no token.
  Without `gh`, or off GitHub, the branch is pushed and the result says why
  there is no pull request.

## The watch

It starts when the turn that pushed ends, with the session's model, effort and
tool profile, in a checkout of its own. Its agents don't get the `ship` tool.

1. **Review.** A reader that only reads, and hasn't seen the conversation,
   looks for bugs. `[ship] reviewer` names its model; unset, it is the
   session's.
2. **Findings.** A worker checks each finding, and fixes it or says why it
   isn't real. The person can send one back with a reply.
3. **Checks.** A failed check's log is read, and the cause is fixed. One that
   looks flaky runs once more. When a fix didn't help, Snout asks.
4. **Comments.** Those of people who can change the repository are acted on or
   answered. Anyone else's are shown and left alone. What only the person can
   answer becomes a question with suggested replies, or they answer it
   themselves.
5. **The base branch.** When the pull request conflicts or is behind, the base
   is merged into the branch.

Every fix passes the `before` commands first, and is a new commit. The
person's own branch moves along when that touches none of their work;
otherwise the ship says that it is behind.

Later pushes need no new permission: they go where the first one went. When
the remote or the git settings have changed since, the ship stops and says so.

Without a pull request the review and its fixes happen, and the watch ends
when the branch is merged or gone from the remote.

## State

A ship is one JSON file in the user's data folder,
`ships/<workspace>/<id>.json`, and so is its checkout. Board 16 had it in
`.agenkitty/ships/`; there, a repository could bring a ship of its own along,
with a permission to push nobody gave.

A ship at work when Snout stops goes on with the next session in its workspace.
A lock keeps two Snouts from working on one. A step that can't go on leaves the
ship failed with the reason, and `p` carries it on.

## Settings

In `config.toml`:

```toml
[ship]
reviewer    = "anthropic/claude-opus-5-6"   # unset: the session's model
check_every = "60s"                         # how often the pull request is read
limit       = "7d"                          # unset: until merged or closed
```

## ACP

A finished call of `ship` carries a `ShipReport` in `_meta["_snout/shipReport"]`.
`_snout/ship/status` sends a whole `ShipStatus` on every change. The person's
steps are requests with `sessionId` and `id`:

| Request | Also takes | Does |
| --- | --- | --- |
| `_snout/ship/answer` | `card`, `choice` from 1 | answers a question |
| `_snout/ship/pause` | | pauses it, or carries it on |
| `_snout/ship/stop` | | ends the watch; the branch and pull request stay |
| `_snout/ship/reply` | `finding`, `words` | sends a finding back |
| `_snout/ship/edit` | `title`, `body` | changes the pull request's words |
| `_snout/ship/diff` | | returns `diff` against the base |
| `_snout/ship/back` | | switches the checkout to the base branch, up to date |

A question to the person waits for as long as they take. That holds for every
approval since this RFC; they used to be refused after two minutes.

## In the TUI

`/ship` asks the agent to ship the work here. With nothing to ship it lists
the ships, and `/ship list` always does. A push opens the ship beside the
conversation, with Steps, Diff and Log on `⇥`. The conversation gets one line
when it starts, needs the person, is ready to merge, and ends. The status line
shows the ship that matters most.

| Key | Does |
| --- | --- |
| `1`–`9` | answers the question on top |
| `↑↓` `⏎` `r` | picks a finding, opens it, sends it back |
| `p` | pauses or carries on |
| `e` `o` | edits the pull request in `$EDITOR`, opens it in the browser |
| `S` twice | stops watching |
| `b` | goes back to the base branch once it is over |

Stopping is `S`, as for a plan. Board 16 has `x`, which closes a tab
everywhere else.
