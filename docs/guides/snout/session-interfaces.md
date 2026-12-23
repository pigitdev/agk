# Native Snout sessions

The `snout` executable runs native Snout sessions through the TUI, headless CLI, or ACP v1 on stdio. All three use the same workspace configuration, tool policy, and durable thread store. The default session root is `.agenkitty/sessions` under the workspace. Set `--session-root` to use a different location.

Native turns have no model-step limit. A turn can keep using tools until the model replies, you cancel, or the runtime reaches a context limit or encounters an error.

## Launcher and terminal UI

Run `snout` from a terminal to choose TUI, MCP, ACP, or command help. Use ↑/↓ to move and Enter to open the selected interface. Toggle the remember checkbox with Space. Run `snout launcher` to change it. On Linux and macOS, the preference is in `$XDG_CONFIG_HOME/snout/launch-mode` or `~/.config/snout/launch-mode`. Set `SNOUT_CONFIG_DIR` to override the configuration directory. Launch MCP, ACP, and headless automation using their explicit subcommands.

```sh
snout tui --provider gemini --allow-model gemini-3.8-flash
snout tui --thread-id THREAD_ID
```

Open `/accounts` to see configured model IDs and where Snout found each key. To add another account, such as a second key for one provider or an OpenAI-compatible server, choose **+ Add account** at the top of the list or press `a`. Select a model with Enter or press `k` to enter a masked key held until Snout exits. Use the provider's environment variable or `--env-file` for credentials reused across launches. The account you choose in `/accounts` becomes the default: Snout saves it in `default-account.json` in its config directory and starts with it next time, while it still has a key. `--provider`, `--model`, `--allow-model`, `--account`, and `--thread-id` override that choice. Without a default, a new interactive session uses the first configured account in this order: OpenAI, Anthropic, Gemini, OpenRouter, Qwen, then Mock. `snout tui --thread-id` selects the saved provider. Switching providers within `/accounts` opens a new thread.

| Provider | API key |
| --- | --- |
| OpenAI | `OPENAI_API_KEY` |
| OpenRouter | `OPENROUTER_API_KEY` |
| Anthropic | `ANTHROPIC_API_KEY` |
| Gemini | `GEMINI_API_KEY` |
| Qwen | `QWEN_API_KEY` and `QWEN_BASE_URL` |

OpenAI defaults to `gpt-5-mini`. OpenRouter defaults to `openai/gpt-5-mini` and accepts `vendor/model` IDs with `--model`, `--allow-model`, or `OPENROUTER_MODEL`. Both use the shared Chat Completions adapter. Set `OPENAI_BASE_URL` or `OPENROUTER_BASE_URL` for a compatible gateway. [OpenAI model](https://developers.openai.com/api/docs/models/gpt-5-mini) · [OpenRouter API](https://openrouter.ai/docs/quickstart)

Type `/` for command completion or press Ctrl+P to search commands from the prompt. Use ↑/↓ and Enter to execute a command. Tab completes the selected slash command into the draft. `/permissions` opens the session's tool profiles and Shift+Tab cycles them. The tool approval panel shows the command, patch, or other request details above its choices. Use arrows and Enter or click a choice. `y` allows once, `n` denies, and Esc cancels the request. PgUp/PgDn scroll long approval details.

Open `/help` for a scrollable shortcut guide. In the composer, Alt+Enter or Shift+Enter inserts a newline. Ctrl+U and Ctrl+K cut to the start or end of the current line, Ctrl+Y inserts the cut text, Alt+B and Alt+F move by word, and Ctrl+_ undoes the previous edit. Ctrl+G opens the draft in `$VISUAL` or `$EDITOR`. Use ↑ to recall recent prompts from this workspace after restart.

On Unix, Ctrl+Z suspends Snout and `fg` resumes the TUI. Start `snout tui --no-mouse` to leave text selection and mouse events to the terminal. Keyboard scrolling and tool disclosure are available in either mode.

The terminal tab title follows the session name and indicates active turns and pending approvals. Start `snout tui --notify` to ring the terminal bell when a turn ends or an approval arrives while the terminal is unfocused. This uses terminal focus reporting.

Open `/model` and type to filter the active provider’s models. On connect, the TUI asks the provider for its model list using the selected account. It uses the configured model and any bundled chat entries for that provider if discovery is unavailable. Use `--allow-model` to limit the picker to the default and explicitly listed alternatives. Use `/accounts` to connect a different provider. [OpenAI models](https://developers.openai.com/api/reference/resources/models/methods/list) · [Claude models](https://platform.claude.com/docs/en/api/models/list) · [Gemini model listing](https://aistudio.google.com/docs/openai#list-models) · [OpenRouter model listing](https://openrouter.ai/docs/client-sdks/typescript/api-reference/models/models#listforuser)

Use `/effort` to see the reasoning levels available for the current model. `/usage` shows cumulative and last-turn token counts, including cache use, context, and estimated cost when available. The status line shows the permission profile, active model, effort, workspace and git branch, and usage. On a narrow terminal the workspace gives way first. Once your latest message scrolls off the top of the transcript, its first words stay pinned there on one line. Use `/resume` to browse recent sessions in the workspace or `/resume THREAD_ID` to open by ID. Use `/help` for keyboard shortcuts.

Use `/clear` to clear the terminal, discard the current draft and its attachments, and start a fresh session. The previous session remains available in `/resume`. Run `/clear` after the current turn finishes.

While Snout is working, press **Enter** to steer the current turn with text. Snout adds the instruction to the transcript once the runtime reads it at a model step boundary. Press **Tab** to queue prompts or images for later turns. Tab completes a partial slash command first and queues it once it is complete. If a turn finishes before a steer is read, Snout puts that message at the head of the queue.

Open `/queue` to see pending follow-ups in order. Use ↑/↓ to select, Shift+↑/↓ to reorder, Enter to edit in the composer, Delete to remove, and **P** to pause or resume. Queues belong to their sessions and are kept while the TUI is open. A cancelled or failed turn pauses pending follow-ups.

The TUI uses a short preview of the first prompt until the configured provider returns an automatic title in the background. A manual title takes precedence. Use `/rename` to edit it, `/new NAME` or `/clear NAME` to name a fresh session, and `/fork [NAME]` to branch the current history. Titles appear in `/resume` and persist across launches.

The welcome screen offers recent workspace sessions. Press Enter to resume the highlighted session or ↓ to select another. At the first row, ↑ recalls your last prompt into the composer. In `/resume`, the selected session shows its first prompt preview. F2 renames it, and Delete asks for confirmation before removing it from history. Deletion is recoverable through the local ACP `_io.github.pigitdev.snout/session/manageSaved` extension with `action: "restore"`, the active `sessionId`, and the deleted `targetSessionId`.

`/status` shows the active workspace, model, permissions, and usage. Use `/statusline` to toggle or reorder footer fields, or enter an ordered list such as `/statusline model permissions usage`. Snout saves the selection for the next launch. `/pwd` shows the workspace path.

Use `/theme` to preview Auto, Dark, Light, Solarized Dark, or Solarized Light. Enter saves the selection across workspaces and restarts. Esc restores the saved theme. You can also select a theme directly with `/theme solarized-dark`. Auto follows the terminal background when it is reported in `COLORFGBG`. Themes style the status line, effort, usage, and secondary details independently. Set `NO_COLOR=1` for monochrome output.

`/copy` copies the latest response or one of its code blocks. Ctrl+O copies the latest response directly. `/export PATH` saves the conversation as Markdown to a new file in the workspace, including conversation text shortened or hidden in the visible transcript. Type `@` followed by part of a path to search workspace files. Choose a result with ↑/↓ and Tab or Enter. `/mention PATH` accepts a path directly, and `/mention --clear` removes pending file mentions. `/compact` summarizes older context for supported models and keeps the original conversation available in the transcript.

The mouse wheel and PgUp/PgDn scroll the transcript without moving the draft. Ctrl+Home goes to the first row. Ctrl+End or **Jump to latest** follows new events again. Adjacent workspace reads and searches share an **Explored** summary. Commands use shell syntax highlighting and show a short output preview. Edits show changed files and colored diff excerpts. Click a summary or **Show details** to toggle arguments and available results. The same controls are available with F4, ↑/↓, and Enter. Ctrl+T opens the detailed transcript. Press `/` in that view to search rendered text, Enter or Shift+Enter to move between matches, and Esc to clear the search. Drag to select text and use Ctrl+Shift+C to send it to the terminal clipboard via OSC 52.

Completed commands show elapsed time, and failed commands show their exit code and final captured output. Expand transcript error rows to read the available diagnostic. After a turn ends, the transcript shows elapsed time, tool calls, and available change and token totals. When measured context reaches 80%, the footer suggests `/compact`. File write and append approvals show a diff when the host can capture a safe text preview. PgUp and PgDn scroll that preview.

Markdown URLs and displayed workspace paths in tool rows and diffs use OSC 8 links. The terminal may require its link-opening modifier when Snout captures the mouse. [Kitty hyperlink actions](https://sw.kovidgoyal.net/kitty/open_actions/#hyperlinks)

Use `/attach` to add or remove a workspace image. `/attach path/to/image.png` adds a path directly. Tab opens the attachment manager when the draft contains an image. Put `[image]` in the prompt to place the next attached image there. Snout appends any remaining images after the text. To add an attachment without replacing the draft, find `/attach` with Ctrl+P. Snout validates the file, workspace policy, and model capability at submission. When the failure notice offers **Ctrl+R Retry**, use it from an empty composer.

### Provider credentials

In `/accounts`, choose a provider and press **k** for masked key entry. Snout saves entered keys in Linux Secret Service, macOS Keychain, or Windows Credential Manager. Keys are scoped to the provider and the configured API base URL across workspaces. A different base URL needs its own saved key. Saving a key for a custom endpoint requires HTTPS or HTTP to a loopback IP address. Qwen also needs its configured `QWEN_BASE_URL`.

Use `snout auth status [provider]` to check saved credentials and `snout auth remove <provider>` to remove one. For headless setup, pipe a secret manager's output to `snout auth set <provider>` or redirect standard input from a private key file. When the endpoint comes from an explicit env file, pass the same `--env-file` to the auth command.

The native TUI, `snout run`, and `snout acp` use the same saved credentials. On a fresh launch, an explicit `--env-file` key takes priority, followed by the provider's environment variable and then the system keyring. On a computer with no system keyring, such as a server reached over SSH, Snout saves keys in `keys.toml` in its settings folder (`~/.config/snout/keys.toml` by default) instead. Only you can read that file, and Snout refuses to read it if anyone else can. The TUI and `snout auth status` say which of the two holds your keys. If a keyring exists but stays locked, Snout keeps a newly entered TUI key in memory for that process only. For unattended environments with a locked keyring, supply the key through the provider's environment variable or an explicit env file.

Ask for a web search with sources to use `web.search` on Gemini, Anthropic, OpenAI, OpenRouter, or Qwen. Gemini sessions can also start Deep Research in the background and retrieve the report on a later turn in the same open session. The tools are included in the default TUI, ACP, and headless tool lists for the relevant provider. When using an explicit `--tools` list, include `web.search` or the Gemini pair `research.start,research.status`. Workspace network policy controls approval. Each approved tool call sends its query as a separate provider request. [Google Search grounding](https://aistudio.google.com/docs/google-search) · [Gemini Deep Research](https://aistudio.google.com/docs/deep-research)

The TUI uses Codex's full-width transcript layout, bottom composer, and command overlay. The empty transcript shows the Snout mark in text beside the version, the workspace, and what the permission mode allows.

## Auto permissions

Auto is the default for native sessions. It applies ordinary workspace edits and structured patches that add or update files. On Linux hosts whose kernel supports the sandbox (Landlock), it also runs commands without asking: `process.run`, `process.spawn` and writes to a running process. The sandbox confines them: they can write only to the workspace, `/tmp` and `[workspace] writable_roots`, and they can open network sockets only with `[sandbox] network = true`. Recognized read-only commands, such as `git status`, `git log --oneline`, Git diff summaries, and basic file inspection, run in a tighter sandbox with a read-only filesystem view, no sockets, and no execution of external helpers.

Auto asks about Git commands that change history or reach a remote, such as `git commit`, `git push`, `git fetch`, `git reset`, `git checkout`, and `git stash`, including ones inside a shell script or sent to a running shell. Snout reads the command as written, so a script that runs Git some other way, such as from a file, isn't asked about. Auto also asks about commands given secrets, every command on a host without the kernel sandbox, file deletions and moves made with the file tools, protected project settings, and outbound requests that require approval. Explicit workspace `ask` or `deny` rules, such as `[policy] command_mode`, keep their existing policy gates. The same Auto policy applies in the TUI, ACP, and headless sessions. Snout uses local checks for these decisions. [Claude Code permission modes](https://code.claude.com/docs/en/permission-modes#how-auto-mode-evaluates-actions)

## MCP discovery mode

Clients can start `snout mcp --path /absolute/workspace` as a stdio server. It exposes `snout_models` for the host's configured model allowlist and `snout_sessions` for durable session IDs in that workspace. Both are read-only and take no arguments. Model discovery accepts the same host flags as `snout models`.

## Headless CLI

```sh
snout run --path /absolute/workspace --format stream-jsonl 'Summarize this repository'
snout run --path /absolute/workspace --format stream-jsonl --thread-id THREAD_ID 'Continue the summary'
snout session list --path /absolute/workspace
snout session show THREAD_ID --path /absolute/workspace
snout session export THREAD_ID --path /absolute/workspace
```

`stream-jsonl` emits a `session_opened` event with `thread_id` when the turn starts, followed by redacted Snout wire events. `--format jsonl` emits the completed-turn report. The default provider is a deterministic mock.

For Qwen, select `--provider qwen` and provide `QWEN_API_KEY` and the `QWEN_BASE_URL` for your Alibaba Model Studio account. For Claude, select `--provider anthropic` and provide `ANTHROPIC_API_KEY`. `ANTHROPIC_BASE_URL` is optional and defaults to Anthropic’s API. Both providers read their settings from the environment or a dotenv file passed with `--env-file`. Use `--model`, `QWEN_MODEL`, or `ANTHROPIC_MODEL` to select a model. [Alibaba Model Studio Chat API](https://www.alibabacloud.com/help/en/model-studio/compatibility-of-openai-with-dashscope), [Claude model IDs](https://platform.claude.com/docs/en/about-claude/models/model-ids-and-versions)

For Gemini, select `--provider gemini` and provide `GEMINI_API_KEY` in the environment or a dotenv file passed with `--env-file`. The preset uses the shared `snout-oai` adapter and defaults to `gemini-4-hydrogen`. Use `--model` or `GEMINI_MODEL` to select a model. Snout supplies context, image, and reasoning metadata for Gemini 4 Hydrogen and Gemini 3.8 Flash. `GEMINI_BASE_URL` can point the preset at a configured compatible endpoint. Rust hosts can use `snout_oai::OpenAiProvider::gemini`. [Google’s OpenAI compatibility docs](https://aistudio.google.com/docs/openai)

```sh
snout models --provider gemini --allow-model gemini-3.8-flash
snout run --provider gemini --effort low 'Summarize this repository'
snout acp --provider gemini --effort low
```

Gemini attaches opaque thought signatures to some tool calls. Snout saves them with the tool calls in the private transcript and returns them to the same endpoint, model, and credential on follow-up requests. ACP updates, headless events, and session exports omit these signatures. [Google’s thought signature docs](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/thinking/thought-signatures)

Use `snout decide` for typed predicate, choice, and rubric questions over shared input. [Decisions](decisions.md)

With credentials in the environment, set `SNOUT_LIVE_PROVIDER` to `qwen`, `anthropic`, or `gemini` and run the opt-in test. It sends two small prompts and verifies that an ACP session can resume headlessly on the same thread.

```sh
cargo test --locked -p snout-cli --test acp_cli live_provider_smoke_runs_acp_and_headless -- --ignored
```

The `session` commands print JSON and read metadata without selecting a provider. `show` prints the session identity. `export` includes session metadata and up to 1,000 recent redacted events. Discovery and resume use the workspace recorded when the session was created. Pass the same `--session-root` when working with a custom store.

## Model and tool settings

```sh
snout models --provider qwen --model qwen-plus --allow-model qwen3.5-plus
snout tools --path /absolute/workspace --tools fs.read,fs.write --tool-profile read-only
snout run --provider qwen --allow-model qwen3.5-plus --thread-id THREAD_ID 'Continue'
```

`snout models` lists the configured provider’s default model and any `--allow-model` alternatives, with their available reasoning settings. It reads local configuration without a network call. `agk tools` lists built-in tools available to the CLI, their workspace policy, and which ones the selected host allowlist and profile expose. The profiles are `configured`, `read-only`, and `none`.

ACP returns `configOptions` on new, load, and resume. Use `session/set_config_option` between turns to select a model, an available reasoning level, or a tool profile. A headless run resumes those choices from the same thread. Explicit headless `--model`, `--effort`, and `--tool-profile` update them for that turn and save them for later turns. Keep the provider and model allowlist consistent across entry points. `snout session show THREAD_ID` includes the saved configuration. [ACP configuration options](https://agentclientprotocol.com/protocol/v1/session-config-options)

On resume, Snout intersects the saved tool list with the host allowlist and the latest workspace policy. If a tool was removed from the saved list and becomes available again, choosing the profile explicitly makes it selectable. Workspace approval rules still govern each tool call. When another process changes a saved setting, ACP reports the resulting configuration at the start of the next turn.

## ACP client configuration

Launch `snout acp` as a custom stdio agent. Pass the same provider and storage options you would pass to `snout run`. The client supplies the working directory in `session/new` and `session/load`. This is an example for Zed. [Zed external agents](https://zed.dev/docs/ai/external-agents)

```json
{
  "agent_servers": {
    "Snout": {
      "type": "custom",
      "command": "snout",
      "args": ["acp"]
    }
  }
}
```

The agent negotiates ACP v1 and streams assistant chunks and tool status. `session/list` returns paginated results for the supplied `cwd` and defaults to the agent process's working directory. `session/load` attaches a durable session and replays user and assistant text. `session/resume` attaches it without replay. `session/close` detaches the session and cancels its active turn if needed while preserving its durable history. Each session accepts one active prompt. Turns in different sessions can run on the same connection. `session/cancel` interrupts provider work and pending approvals, reaps processes owned by the target session, and returns `cancelled` on the original prompt. An advisory lock protects each durable thread from concurrent CLI and ACP writers. [ACP session list](https://agentclientprotocol.com/protocol/v1/session-list), [ACP prompt lifecycle](https://agentclientprotocol.com/protocol/v1/prompt-turn), [ACP session setup](https://agentclientprotocol.com/protocol/v1/session-setup)

Snout marks display text shortened by its ACP preview limit with `_meta["io.github.pigitdev.snout/textTruncated"] = true`. Markdown export reads the retained conversation history.

Clients that support Snout steering can set `clientCapabilities._meta["io.github.pigitdev.snout/steering"]` to `true` at initialization and check the corresponding agent capability. Send `_io.github.pigitdev.snout/session/steer` with `sessionId` and `text` during an active turn. The response includes a `steerId`. The `_io.github.pigitdev.snout/session/steered` notification includes that ID once the runtime reads the queued instruction. [ACP extensions](https://agentclientprotocol.com/protocol/v1/extensibility)

Project tool policy also applies over ACP. Snout sends `session/request_permission` for `Ask` decisions with redacted details. Choose **Allow once**, **Deny once**, or cancel the request. For a reviewable tool invocation, **Always allow** and **Always deny** remember the exact action and arguments in the open session. Changing the permission mode or reopening the session clears these choices. Process isolation and project tool policy still apply. The default tools cover repository reads, session inspection, and skill reads. Select additional registered tools explicitly with `--tools`.

ACP prompts accept text, workspace `file:` references, and embedded UTF-8 resources such as unsaved buffers. `snout run --file PATH` adds a workspace file to a headless prompt and can be repeated. File attachments require an allowing workspace read policy. Snout sets no count or size limit. A prompt too large for the model's context window ends the turn as full. The text becomes part of the durable turn and appears on session load. [ACP content blocks](https://agentclientprotocol.com/protocol/v1/content)

ACP also accepts inline PNG, JPEG, GIF, and WebP images. In headless mode, repeat `snout run --image PATH` to attach images from the workspace. Snout sets no limit on how many images a prompt carries or how large they are; the provider refuses an image it cannot take. The TUI attaches images from anywhere on the machine, including a file dropped on the terminal. It links a workspace image and sends any other image inline, with its name in `_meta` under `io.github.pigitdev.snout/attachmentName`. The live registry supplies known image support for the model picker. A model explicitly marked as text-only rejects new images. Session load replays the original images, and follow-up turns on a text-only model use placeholders for earlier images. [ACP content blocks](https://agentclientprotocol.com/protocol/v1/content)

Each native tool invocation has an opaque ID shared by permission requests, live ACP updates, headless JSONL, and durable session events. `session/load` replays recorded tool status in transcript order with the same IDs.

Successful filesystem and patch edits report bounded UTF-8 snapshots as `tool_file_changes` in headless JSONL and as ACP diffs on the tool call. Snout sends up to 16 changes per call, with up to 8 KiB of text per snapshot and a 64 KiB total payload budget. The same snapshots are replayed after restart. Workspace read policy controls capture, and only successful edits with different before-and-after contents produce diffs. [ACP diff content](https://agentclientprotocol.com/protocol/v1/tool-calls)

Each native turn sends one `session_usage` snapshot in headless JSONL. The `turns` and `compaction` fields contain cumulative totals. `last_turn` reports generation, compaction, and estimated cost for the turn that produced the snapshot. Token totals include provider-reported cache reads and writes. For models with a known context window, ACP sends `usage_update` with estimated next-request context use and cumulative estimated cost when available. Its `io.github.pigitdev.snout/usage` metadata includes the cumulative token counts and `last_turn`. Clients can opt into that extension at initialization to receive the same breakdown for models with an unknown context-window size. `session/load` returns the latest recorded snapshot once. Older snapshots may omit `last_turn`. [ACP usage updates](https://agentclientprotocol.com/protocol/v1/prompt-turn)

## Session-scoped MCP tools

On Unix, launch `snout acp --mcp-config /path/to/host-mcp.json` or use `snout run --mcp-config /path/to/host-mcp.json`. Snout reads the operator-controlled file at startup using the framework's `mcpServers` JSON format. Relative config paths resolve from the Snout process's working directory.

```json
{
  "mcpServers": {
    "docs": {
      "command": "/opt/bin/docs-mcp",
      "args": ["--stdio"],
      "allowedTools": ["search"]
    }
  }
}
```

ACP clients can request a subset using exact server names and matching executable arguments or Streamable HTTP endpoints. An empty client list uses the host's configured servers. The host file supplies the transport and capabilities. Snout rejects client-supplied environment variables and headers. [ACP session MCP servers](https://agentclientprotocol.com/protocol/v1/session-setup#mcp-servers)

For an authenticated server, set a credential in the Snout process environment and reference it from the host file. For example, `"env": {"DOCS_TOKEN": "env:SNOUT_DOCS_TOKEN"}` passes a credential to the configured stdio child. For Streamable HTTP, `"headers": {"Authorization": "env:SNOUT_REMOTE_AUTHORIZATION"}` sends the complete header value, including `Bearer ` when required. Snout binds each reference to the selected server and destination for that session. Embedded hosts can also supply their own secret resolver through `McpRuntime`.

Snout exposes admitted tools under stable `mcp.*` IDs. Use `--tools` to narrow the set or the read-only profile to omit imported tools. Each `Ask` invocation goes through the ACP permission prompt or the CLI approver. Each open session owns its connections. Closing a session or cancelling its turn tears down those connections, and the next turn reconnects if needed. Changing the available server list on resume remains subject to the durable tool ceiling.

## Comparison with open-source coding agents

This comparison covers the documented interfaces and Snout's local implementation. It measures feature coverage.

| Agent | Headless and host interfaces | Tools and session features |
| --- | --- | --- |
| **Snout** | Streamed headless CLI, native ACP v1, Rust `FrameworkRunner` and `AgentSession`. | Workspace read, search, write, and patch tools. The framework also provides skills, session metadata, memory, artifacts, and opt-in process and network tools. Native CLI and ACP sessions support host-configured MCP, text and image attachments, replay, cancellation, and per-call permission decisions. The runtime provides steering, compaction, and branching APIs. |
| **OpenCode** | Non-interactive `run`, ACP, server, and SDK. [CLI](https://opencode.ai/docs/cli/commands/), [ACP](https://opencode.ai/docs/cli/acp/), [SDK](https://opencode.ai/docs/build/sdk/) | Rich editor integration with config options, attachments, MCP, usage, compaction, and child-session reporting. Its tool catalog includes shell, editing, web, browser, and subagents. [Tools](https://opencode.ai/docs/tools/), [ACP capabilities](https://opencode.ai/docs/cli/acp/#capabilities) |
| **Codex** | `codex exec` with structured output, an SDK, and a bidirectional app-server protocol. [Integration surfaces](https://developers.openai.com/blog/codex-as-a-platform) | Persistent threads, turn steering and interruption, streamed command and file-change items, approval flows, and sandbox policy. [App server protocol](https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md) |
| **Pi** | CLI print and JSON modes, stdio RPC, and a TypeScript SDK. [CLI](https://docs.pi.dev/latest/cli), [RPC commands](https://docs.pi.dev/latest/rpc-commands) | Configurable coding tools, extensions, model selection, session branches, and compaction. Its RPC lets hosts steer the agent and invoke extension commands. [Extensions](https://docs.pi.dev/latest/extensions), [Session format](https://docs.pi.dev/latest/session-file-format) |
