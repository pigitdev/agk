# Project configuration

Snout reads `.agenkitty/config.toml` in the project root. The file is optional: without it, every setting has its default. Snout rejects an unknown or misspelled key with an error that names the file, so a typo never runs under the defaults. `snout doctor` reports whether the file is valid.

Each section can be partial. A key that is left out keeps its default.

```toml
[policy]
command_mode = "ask"

[workspace]
writable_roots = ["/media/backup/cargo-target"]

[sandbox]
network = true

[web]
search_model = "claude-sonnet-5-5"

[titles]
model = "claude-haiku-5-5"
```

## `[policy]`

These keys set how tools of each class are approved. Each one takes `"allow"`, `"ask"`, or `"deny"`. If a key is unset, each tool keeps the mode it declares for itself.

| Key | Tools it covers |
| --- | --- |
| `read_mode` | Tools that read files and project state. |
| `write_mode` | Tools that change files. |
| `command_mode` | Tools that run commands. |
| `network_mode` | Tools that make network requests. |

The class settings never change secret tools or MCP tools, which keep their own approval rules. The permission mode chosen in the TUI or on the command line also applies.

## `[workspace]`

| Key | Default | Meaning |
| --- | --- | --- |
| `writable_roots` | `["."]` | Folders that commands run by the process tools may write to, besides the workspace and `/tmp`. Relative paths resolve against the project root. Write home folders as full paths, because `~` is not expanded. A folder that does not exist is not granted. |

This release reads the `root`, `include`, and `exclude` keys but does not use them.

## `[sandbox]`

| Key | Default | Meaning |
| --- | --- | --- |
| `network` | `false` | Lets commands run by the process tools open network sockets. This setting also lets a command reach local servers outside the sandbox, such as a compiler cache. |

## `[skills]`

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Loads Agent Skills. |
| `roots` | `[".agents/skills", ".claude/skills"]` | Folders searched for skills, in order. When two skills have the same name, the one in the earlier folder wins. Relative paths resolve against the project root. |
| `index_byte_budget` | `16384` | Bytes of skill descriptions included in every system prompt. |
| `entry_byte_cap` | `1536` | Bytes of one skill's description and `when_to_use` in that index. |
| `body_byte_limit` | `65536` | Bytes of a skill body that `skill.use` returns. A longer body is cut, and the cut is reported. |

## `[web]`

These settings apply to the provider web tools: `web.search`, `research.start`, and `research.status`. Each limit is unset by default, which means no limit.

| Key | Default | Meaning |
| --- | --- | --- |
| `search_model` | the session's model | The model that `web.search` uses, from the session's provider, for example `claude-sonnet-5-5`. A model listed without web search makes the tool fail before it sends anything, and the error names this key. |
| `research_agent` | the agent this release was tested with | The Gemini Deep Research agent that `research.start` runs. |
| `max_reply_bytes` | no limit | The largest provider reply, in bytes, that a web tool reads before it fails. |
| `max_output_tokens` | no limit | Output tokens for one search answer. If unset, the field is left out of the request. Anthropic requires the field, so its requests use the model's output limit from the model list. |
| `max_searches` | no limit | Searches the provider may run for one `web.search` call. Only Anthropic supports this setting. |

When `search_model` is unset, `web.search` starts with the session's model. With Anthropic, OpenAI, and Qwen, a reply shows whether the model searched. If the model answers without searching, or the endpoint refuses it, `web.search` asks the other chat models in the provider's own model list, which is what the account's plan offers. It asks models seen searching first, then models listed with tool use, newest first. The answer names the model that searched and says that it replaced the session's model. Snout remembers which models searched at each endpoint, in `web-search-<hash>.json` in the model cache, so later searches go straight to a model that searches. Gemini and OpenRouter search with every model, so they ask only the session's model. A `search_model` you set is the only model asked.

## `[titles]`

| Key | Default | Meaning |
| --- | --- | --- |
| `model` | the session's model | The model that names sessions, for example `claude-haiku-5-5`. A name without a provider uses the session's provider. |

## `[goals]`

| Key | Default | Meaning |
| --- | --- | --- |
| `model` | the session's model | The model that checks a goal set with `/goal`, and a plan worker's "Done when" goal, each time the agent is about to stop. A name without a provider uses the session's provider. |

## `[plan]`

A session that holds a goal can hand it to a plan when the goal needs more than one agent. The session drafts the plan in the same prompt. The plan starts on its own only if its draft has no open questions and every key below is set. If a key is unset, the draft waits until you start it with `/start`. Snout adds no limits of its own.

| Key | Default | Meaning |
| --- | --- | --- |
| `coordinator` | unset | The coordinator's model and effort, for example `{ model = "anthropic/claude-opus-5-5", effort = "high" }`. |
| `workers` | unset | The models workers may use and their highest effort, for example `{ models = ["anthropic/*"], effort = "medium" }`. |
| `at_once` | unset | How many tasks run at once. |
| `answers` | unset | Which questions the coordinator may answer itself: `all`, `not-critical` or `none`. |
| `budget` | unset | How much a plan may spend. Set it to `"none"` to let plans start on their own with no budget. |
| `machines` | unset | The machines a plan may use. `[]` keeps it on this one. |

## `[evals]`

A task in a plan can name commands that must pass on its own commit before it counts as finished: `Eval: <command>` lines in its brief. Snout runs them in a separate checkout, a slot, in the same sandbox as a plan's checks. A failure goes back to the task's agent.

| Key | Default | Meaning |
| --- | --- | --- |
| `fast_slots` | `2` | How many evals that usually end within `fast_limit` run at once. |
| `build_slots` | `1` | How many of the others run at once. Each slot keeps its own build folder, so more slots use more disk space. |
| `fast_limit` | `"10s"` | How long an eval can take in a fast slot. One that takes longer starts again in a build slot. |
| `keep` | `["target"]` | Folders Git doesn't track that a slot keeps between evals, such as a build's. |
| `limit` | no limit | How long an eval can take in a build slot, for example `"30m"`. A task whose eval runs out of time finishes marked unchecked. |

## `[tui]`

| Key | Default | Meaning |
| --- | --- | --- |
| `motion` | `full` | `reduced` keeps spinners still, stops the squares of plans at work and working tasks from blinking, and turns off the light that moves across working plan tasks. `NO_COLOR` does the same. |

## `[agent]`

| Key | Default | Meaning |
| --- | --- | --- |
| `shutdown_wait_seconds` | no limit | When Snout's client goes away, such as when the TUI quits, how long Snout waits for a session's cancelled turns to stop and its MCP servers to close. If unset, Snout waits until they have. |
| `model_silence_seconds` | no limit | How long a model request can go without any output from the provider before Snout fails it. This covers the time before a streamed reply starts and each gap between its parts. A reply that doesn't stream sends nothing until it's complete, and some models send nothing while they think, so leave room for both. If unset, Snout waits as long as the model takes. A failed request fails the turn; in a plan, the task then goes to the coordinator like any other failure. |

This release also reads the `id`, `model`, `instructions`, `tools`, and `max_steps_per_turn` keys but does not use them. Choose the model with `--model` or in the TUI. Snout reads instructions from `AGENTS.md` and `.agenkitty/instructions.md`.

## Settings outside this file

The command line and environment variables control model discovery:

- `--models-url` or `SNOUT_MODELS_URL` sets the model catalogue address.
- `--no-models-dev` or `SNOUT_MODELS_DEV=0` turns the catalogue off.
- `--provider-limits` or `SNOUT_PROVIDER_LIMITS=1` uses the provider's own limits when the catalogue has none.

See the [model registry guide](model-registry.md) for details.
