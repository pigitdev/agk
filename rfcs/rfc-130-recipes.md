# RFC-130: recipes and tests

**Status:** Built, R1 to R3. `[ship]` is read here and used by RFC-131.
**Crates:** `snout-agent` (`src/recipes/`), `snout-cli` (`src/recipes/`, the `test` tool), `snout-tui` (`/recipes`, `/test`)
**Boards:** 18 Recipes and 17 Test, in the Paper file "Agk Cli"

## Summary

A repository says how it tests and ships itself in `.agenkitty/recipes.toml`,
committed like a justfile. People and agents write it; Snout only reads it. The
agent gets one tool, `test`, which runs the commands that cover what changed.
`/recipes` shows the file, and `/test` asks for a test run.

## The file

```toml
[test]
default = ["just test"]          # for files no scope covers, and for `all`

[[test.scope]]
name  = "tui"
paths = ["crates/snout-tui/**"]    # globs from the repository's root
run   = ["cargo nextest run -p snout-tui"]

[[test.scope]]
name = "site"
dir  = "vendor/site"             # its commands run here; alone, it covers the folder
run  = ["npm ci", "npm test"]

[ship]
before = ["just check"]          # RFC-131
pr     = "draft"                 # or "ready", or "none"
```

A key Snout doesn't know, a scope with no command, two scopes with one name, and
a `dir` outside the repository are mistakes. Each is one line with its line
number. While the file has a mistake nothing in it runs. Board 18 has the last
good file keep working; running commands the file no longer says was judged
worse than stopping.

## The `test` tool

| `scope` | Runs |
| --- | --- |
| left out, or `changed` | every scope that covers an uncommitted change, and `default` when a file has no scope |
| `all` | `default` |
| names, files or folders, with commas between | those scopes |

- Commands run one after another with `/bin/sh -c`, in the sandbox the
  session's other commands get, for as long as they take. They get none of
  Snout's environment.
- A failure skips the rest of its scope. The other scopes still run.
- The result has each command's outcome, ending, time, output and, for common
  runners, how many tests passed and failed.
- A failed test is an ordinary result: the agent reads it and carries on. When
  the recipe is wrong it edits the recipe and says why. It doesn't change a
  recipe to hide a failure.
- Without a file the call fails and says how one reads. That is how an agent
  learns to write one.

Every other command still goes through the shell tool.

## Who may run what

`test` runs commands a file names, so the file has to be the person's.

- **Changing it always asks**, in Auto and in a project whose policy allows
  writes. There is no Always.
- **Trust goes by content.** Snout keeps a hash of each repository's recipes in
  the user's own data folder, outside every repository. The person trusts them
  by allowing the edit, by saving the file with `e`, or by allowing a `test`
  call that asked.
- **Trusted recipes run without asking**, in Manual too.
- **Others ask**, showing every test command in the file. Recipes are not
  trusted in a fresh clone, or after a fetch, a shell command or another
  editor changed them.
- **Auto runs them without trust** when the kernel sandbox confines them and
  none changes git, as it does any other command.
- A project's `command_mode` still wins: `ask` asks each time, `deny` refuses.
- An allowed call carries the hash it was allowed with. If the file changes
  before it runs, the call fails.

## In the terminal

- `/recipes` opens the file beside the conversation, with a line there saying
  so. `e` edits it in `$EDITOR`. With no file, `⏎` asks the agent to write one.
- `/test` lists changed files, each scope and everything. `␣` picks several,
  `⏎` runs. `/test tui` runs without the list. Both send the agent a message.
- A pass is two lines. A failure adds the first failure and where it is.
  Opening the row shows the output.

Board 17's list of build targets, and the model that chose among them, are
gone: the recipes say what there is.

## Phases

- **R1** The file, choosing scopes, trust, the `test` tool.
- **R2** `/recipes`.
- **R3** `/test` and the result's rows.
