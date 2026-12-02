# Native AGK sessions

The `agk` executable runs native Agenkit sessions through the TUI, headless CLI, or ACP v1 on stdio. All three use the same workspace configuration, tool policy, and durable thread store. The default session root is `.agenkitty/sessions` under the workspace. Set `--session-root` to use a different location.

## Launcher and terminal UI

Run `agk` from a terminal to choose TUI, MCP, ACP, or command help. Use ↑/↓ to move and Enter to open the selected interface. Toggle the remember checkbox with Space. Run `agk launcher` to change it. On Linux and macOS, the preference is in `$XDG_CONFIG_HOME/agk/launch-mode` or `~/.config/agk/launch-mode`. Set `AGK_CONFIG_DIR` to override the configuration directory. Launch MCP, ACP, and headless automation using their explicit subcommands.

```sh
agk tui --provider gemini --allow-model gemini-3.8-flash
agk tui --thread-id THREAD_ID
```

Open `/accounts` to see configured model IDs and where AGK found each key. Select a model with Enter or press `k` to enter a masked key held until AGK exits. Use the provider's environment variable or `--env-file` for credentials reused across launches. Without `--provider`, a new interactive session uses the first configured account in this order: OpenAI, Anthropic, Gemini, OpenRouter, Qwen, then Mock. `agk tui --thread-id` selects the saved provider. Switching providers within `/accounts` opens a new thread.

| Provider | API key |
| --- | --- |
| OpenAI | `OPENAI_API_KEY` |
| OpenRouter | `OPENROUTER_API_KEY` |
| Anthropic | `ANTHROPIC_API_KEY` |
| Gemini | `GEMINI_API_KEY` |
| Qwen | `QWEN_API_KEY` and `QWEN_BASE_URL` |

OpenAI defaults to `gpt-5-mini`. OpenRouter defaults to `openai/gpt-5-mini` and accepts `vendor/model` IDs with `--model`, `--allow-model`, or `OPENROUTER_MODEL`. Both use the shared Chat Completions adapter. Set `OPENAI_BASE_URL` or `OPENROUTER_BASE_URL` for a compatible gateway. [OpenAI model](https://developers.openai.com/api/docs/models/gpt-5-mini) · [OpenRouter API](https://openrouter.ai/docs/quickstart)

Type `/` for command completion or press Ctrl+P to search commands from the prompt. Use ↑/↓ and Enter to execute a command. Tab completes the selected slash command into the draft. `/permissions` opens the session's tool profiles and Shift+Tab cycles them. The tool approval panel shows the command, patch, or other request details above its choices. Use arrows and Enter or click a choice. `y` allows once, `n` denies, and Esc cancels the request. PgUp/PgDn scroll long approval details.

Open `/model` and type to filter the active provider’s models. On connect, the TUI asks the provider for its model list using the selected account. It uses the configured model and any bundled chat entries for that provider if discovery is unavailable. Use `--allow-model` to limit the picker to the default and explicitly listed alternatives. Use `/accounts` to connect a different provider. [OpenAI models](https://developers.openai.com/api/reference/resources/models/methods/list) · [Claude models](https://platform.claude.com/docs/en/api/models/list) · [Gemini model listing](https://aistudio.google.com/docs/openai#list-models) · [OpenRouter model listing](https://openrouter.ai/docs/client-sdks/typescript/api-reference/models/models#listforuser)

Use `/effort` to see the reasoning levels available for the current model. `/usage` shows cumulative and last-turn token counts, including cache use, context, and estimated cost when available. The status line shows the active model, effort, permission profile, and usage. Use `/resume` to browse recent sessions in the workspace or `/resume THREAD_ID` to open by ID. Use `/help` for keyboard shortcuts.

The mouse wheel and PgUp/PgDn scroll the transcript without moving the draft. Ctrl+Home goes to the first row. Ctrl+End or **Jump to latest** follows new events again. Click a tool row to expand or collapse it, or press F4 and use ↑/↓ and Enter. Ctrl+T opens the detailed transcript. Press `/` in that view to search rendered text, Enter or Shift+Enter to move between matches, and Esc to clear the search. Drag to select text and use Ctrl+Shift+C to send it to the terminal clipboard via OSC 52.

Use `/attach` to add or remove a workspace image. `/attach path/to/image.png` adds a path directly. Tab opens the attachment manager when the draft contains an image. AGK validates the file, workspace policy, and model capability at submission. When AGK reports that a failed turn can be retried, use Ctrl+R from an empty composer.

Ask for a web search with sources to use `web.search` on Gemini, Anthropic, OpenAI, OpenRouter, or Qwen. Gemini sessions can also start Deep Research in the background and retrieve the report on a later turn in the same open session. The tools are included in the default TUI, ACP, and headless tool lists for the relevant provider. When using an explicit `--tools` list, include `web.search` or the Gemini pair `research.start,research.status`. Workspace network policy controls approval. Each approved tool call sends its query as a separate provider request. [Google Search grounding](https://aistudio.google.com/docs/google-search) · [Gemini Deep Research](https://aistudio.google.com/docs/deep-research)

The TUI uses Codex's full-width transcript layout, bottom composer, and command overlay. The empty transcript shows a text adaptation of the original Agenkitty loaf pose. [Source provenance](../../../crates/agk-tui/THIRD_PARTY.md)

## MCP discovery mode

Clients can start `agk mcp --path /absolute/workspace` as a stdio server. It exposes `agk_models` for the host's configured model allowlist and `agk_sessions` for durable session IDs in that workspace. Both are read-only and take no arguments. Model discovery accepts the same host flags as `agk models`.

## Headless CLI

```sh
agk run --path /absolute/workspace --format stream-jsonl 'Summarize this repository'
agk run --path /absolute/workspace --format stream-jsonl --thread-id THREAD_ID 'Continue the summary'
agk session list --path /absolute/workspace
agk session show THREAD_ID --path /absolute/workspace
agk session export THREAD_ID --path /absolute/workspace
```

`stream-jsonl` emits a `session_opened` event with `thread_id` when the turn starts, followed by redacted AGK wire events. `--format jsonl` emits the completed-turn report. The default provider is a deterministic mock.

For Qwen, select `--provider qwen` and provide `QWEN_API_KEY` and the `QWEN_BASE_URL` for your Alibaba Model Studio account. For Claude, select `--provider anthropic` and provide `ANTHROPIC_API_KEY`. `ANTHROPIC_BASE_URL` is optional and defaults to Anthropic’s API. Both providers read their settings from the environment or a dotenv file passed with `--env-file`. Use `--model`, `QWEN_MODEL`, or `ANTHROPIC_MODEL` to select a model. [Alibaba Model Studio Chat API](https://www.alibabacloud.com/help/en/model-studio/compatibility-of-openai-with-dashscope), [Claude model IDs](https://platform.claude.com/docs/en/about-claude/models/model-ids-and-versions)

For Gemini, select `--provider gemini` and provide `GEMINI_API_KEY` in the environment or a dotenv file passed with `--env-file`. The preset uses the shared `agk-oai` adapter and defaults to `gemini-4-hydrogen`. Use `--model` or `GEMINI_MODEL` to select a model. AGK supplies context, image, and reasoning metadata for Gemini 4 Hydrogen and Gemini 3.8 Flash. `GEMINI_BASE_URL` can point the preset at a configured compatible endpoint. Rust hosts can use `agk_oai::OpenAiProvider::gemini`. [Google’s OpenAI compatibility docs](https://aistudio.google.com/docs/openai)

```sh
agk models --provider gemini --allow-model gemini-3.8-flash
agk run --provider gemini --effort low 'Summarize this repository'
agk acp --provider gemini --effort low
```

Gemini attaches opaque thought signatures to some tool calls. AGK saves them with the tool calls in the private transcript and returns them to the same endpoint, model, and credential on follow-up requests. ACP updates, headless events, and session exports omit these signatures. [Google’s thought signature docs](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/thinking/thought-signatures)

Use `agk decide` for typed predicate, choice, and rubric questions over shared input. [AGK Decisions](decisions.md)

With credentials in the environment, set `AGK_LIVE_PROVIDER` to `qwen`, `anthropic`, or `gemini` and run the opt-in test. It sends two small prompts and verifies that an ACP session can resume headlessly on the same thread.

```sh
cargo test --locked -p agenkitty --test acp_cli live_provider_smoke_runs_acp_and_headless -- --ignored
```

The `session` commands print JSON and read metadata without selecting a provider. `show` prints the session identity. `export` includes session metadata and up to 1,000 recent redacted events. Discovery and resume use the workspace recorded when the session was created. Pass the same `--session-root` when working with a custom store.

## Model and tool settings

```sh
agk models --provider qwen --model qwen-plus --allow-model qwen3.5-plus
agk tools --path /absolute/workspace --tools fs.read,fs.write --tool-profile read-only
agk run --provider qwen --allow-model qwen3.5-plus --thread-id THREAD_ID 'Continue'
```

`agk models` lists the configured provider’s default model and any `--allow-model` alternatives, with their available reasoning settings. It reads local configuration without a network call. `agk tools` lists built-in tools available to the CLI, their workspace policy, and which ones the selected host allowlist and profile expose. The profiles are `configured`, `read-only`, and `none`.

ACP returns `configOptions` on new, load, and resume. Use `session/set_config_option` between turns to select a model, an available reasoning level, or a tool profile. A headless run resumes those choices from the same thread. Explicit headless `--model`, `--effort`, and `--tool-profile` update them for that turn and save them for later turns. Keep the provider and model allowlist consistent across entry points. `agk session show THREAD_ID` includes the saved configuration. [ACP configuration options](https://agentclientprotocol.com/protocol/v1/session-config-options)

On resume, AGK intersects the saved tool list with the host allowlist and the latest workspace policy. If a tool was removed from the saved list and becomes available again, choosing the profile explicitly makes it selectable. Workspace approval rules still govern each tool call. When another process changes a saved setting, ACP reports the resulting configuration at the start of the next turn.

## ACP client configuration

Launch `agk acp` as a custom stdio agent. Pass the same provider and storage options you would pass to `agk run`. The client supplies the working directory in `session/new` and `session/load`. This is an example for Zed. [Zed external agents](https://zed.dev/docs/ai/external-agents)

```json
{
  "agent_servers": {
    "AGK": {
      "type": "custom",
      "command": "agk",
      "args": ["acp"]
    }
  }
}
```

The agent negotiates ACP v1 and streams assistant chunks and tool status. `session/list` returns paginated results for the supplied `cwd` and defaults to the agent process's working directory. `session/load` attaches a durable session and replays user and assistant text. `session/resume` attaches it without replay. `session/close` detaches the session and cancels its active turn if needed while preserving its durable history. Each session accepts one active prompt. Turns in different sessions can run on the same connection. `session/cancel` interrupts provider work and pending approvals, reaps processes owned by the target session, and returns `cancelled` on the original prompt. An advisory lock protects each durable thread from concurrent CLI and ACP writers. [ACP session list](https://agentclientprotocol.com/protocol/v1/session-list), [ACP prompt lifecycle](https://agentclientprotocol.com/protocol/v1/prompt-turn), [ACP session setup](https://agentclientprotocol.com/protocol/v1/session-setup)

Clients that support AGK steering can set `clientCapabilities._meta["io.github.pigitdev.agk/steering"]` to `true` at initialization and check the corresponding agent capability. Send `_io.github.pigitdev.agk/session/steer` with `sessionId` and `text` during an active turn. The response includes a `steerId`. The `_io.github.pigitdev.agk/session/steered` notification includes that ID once the runtime reads the queued instruction. [ACP extensions](https://agentclientprotocol.com/protocol/v1/extensibility)

Project tool policy also applies over ACP. AGK sends `session/request_permission` for `Ask` decisions with redacted details and allow-once or deny choices. Cancellation, missing replies, and invalid choices deny the request. The default tools cover repository reads, session inspection, and skill reads. Select additional registered tools explicitly with `--tools`.

ACP prompts accept text, workspace `file:` references, and embedded UTF-8 resources such as unsaved buffers. `agk run --file PATH` adds a workspace file to a headless prompt and can be repeated. File attachments require an allowing workspace read policy. Limits are 16 attachments, 64 KiB per attachment, and 256 KiB total. The text becomes part of the durable turn and appears on session load. [ACP content blocks](https://agentclientprotocol.com/protocol/v1/content)

ACP also accepts inline PNG, JPEG, GIF, and WebP images. In headless mode, repeat `agk run --image PATH` to attach images from the workspace. Each prompt can include up to four images and 512 KiB of decoded image data. Select a model with catalogued image support to send an image. Session load replays the original images, and follow-up turns on a text-only model use placeholders for earlier images. [ACP content blocks](https://agentclientprotocol.com/protocol/v1/content)

Each native tool invocation has an opaque ID shared by permission requests, live ACP updates, headless JSONL, and durable session events. `session/load` replays recorded tool status in transcript order with the same IDs.

Successful filesystem and patch edits report bounded UTF-8 snapshots as `tool_file_changes` in headless JSONL and as ACP diffs on the tool call. AGK sends up to 16 changes per call, with up to 8 KiB of text per snapshot and a 64 KiB total payload budget. The same snapshots are replayed after restart. Workspace read policy controls capture, and only successful edits with different before-and-after contents produce diffs. [ACP diff content](https://agentclientprotocol.com/protocol/v1/tool-calls)

Each native turn sends one `session_usage` snapshot in headless JSONL. The `turns` and `compaction` fields contain cumulative totals. `last_turn` reports generation, compaction, and estimated cost for the turn that produced the snapshot. Token totals include provider-reported cache reads and writes. For models with a known context window, ACP sends `usage_update` with estimated next-request context use and cumulative estimated cost when available. Its `io.github.pigitdev.agk/usage` metadata includes the cumulative token counts and `last_turn`. Clients can opt into that extension at initialization to receive the same breakdown for models with an unknown context-window size. `session/load` returns the latest recorded snapshot once. Older snapshots may omit `last_turn`. [ACP usage updates](https://agentclientprotocol.com/protocol/v1/prompt-turn)

## Session-scoped MCP tools

On Unix, launch `agk acp --mcp-config /path/to/host-mcp.json` or use `agk run --mcp-config /path/to/host-mcp.json`. AGK reads the operator-controlled file at startup using the framework's `mcpServers` JSON format. Relative config paths resolve from the AGK process's working directory.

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

ACP clients can request a subset using exact server names and matching executable arguments or Streamable HTTP endpoints. An empty client list uses the host's configured servers. The host file supplies the transport and capabilities. AGK rejects client-supplied environment variables and headers. [ACP session MCP servers](https://agentclientprotocol.com/protocol/v1/session-setup#mcp-servers)

For an authenticated server, set a credential in the AGK process environment and reference it from the host file. For example, `"env": {"DOCS_TOKEN": "env:AGK_DOCS_TOKEN"}` passes a credential to the configured stdio child. For Streamable HTTP, `"headers": {"Authorization": "env:AGK_REMOTE_AUTHORIZATION"}` sends the complete header value, including `Bearer ` when required. AGK binds each reference to the selected server and destination for that session. Embedded hosts can also supply their own secret resolver through `McpRuntime`.

AGK exposes admitted tools under stable `mcp.*` IDs. Use `--tools` to narrow the set or the read-only profile to omit imported tools. Each `Ask` invocation goes through the ACP permission prompt or the CLI approver. Each open session owns its connections. Closing a session or cancelling its turn tears down those connections, and the next turn reconnects if needed. Changing the available server list on resume remains subject to the durable tool ceiling.

## Comparison with open-source coding agents

This comparison covers the documented interfaces and AGK's local implementation. It measures feature coverage.

| Agent | Headless and host interfaces | Tools and session features |
| --- | --- | --- |
| **AGK** | Streamed headless CLI, native ACP v1, Rust `FrameworkRunner` and `AgentSession`. | Workspace read, search, write, and patch tools. The framework also provides skills, session metadata, memory, artifacts, and opt-in process and network tools. Native CLI and ACP sessions support host-configured MCP, text and image attachments, replay, cancellation, and per-call permission decisions. The runtime provides steering, compaction, and branching APIs. |
| **OpenCode** | Non-interactive `run`, ACP, server, and SDK. [CLI](https://opencode.ai/docs/cli/commands/), [ACP](https://opencode.ai/docs/cli/acp/), [SDK](https://opencode.ai/docs/build/sdk/) | Rich editor integration with config options, attachments, MCP, usage, compaction, and child-session reporting. Its tool catalog includes shell, editing, web, browser, and subagents. [Tools](https://opencode.ai/docs/tools/), [ACP capabilities](https://opencode.ai/docs/cli/acp/#capabilities) |
| **Codex** | `codex exec` with structured output, an SDK, and a bidirectional app-server protocol. [Integration surfaces](https://developers.openai.com/blog/codex-as-a-platform) | Persistent threads, turn steering and interruption, streamed command and file-change items, approval flows, and sandbox policy. [App server protocol](https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md) |
| **Pi** | CLI print and JSON modes, stdio RPC, and a TypeScript SDK. [CLI](https://docs.pi.dev/latest/cli), [RPC commands](https://docs.pi.dev/latest/rpc-commands) | Configurable coding tools, extensions, model selection, session branches, and compaction. Its RPC lets hosts steer the agent and invoke extension commands. [Extensions](https://docs.pi.dev/latest/extensions), [Session format](https://docs.pi.dev/latest/session-file-format) |
