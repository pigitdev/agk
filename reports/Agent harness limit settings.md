# Turning agk's 338 hard limits into settings

Seven coding-agent harnesses (opencode, OpenAI Codex CLI, Gemini CLI, Claude Code, Goose, Cline and Aider) handle limits in broadly the same way, and agk can follow that pattern while still meeting its owner's rule against hard-coded limits. The shared rule is to **bound liveness, not work**. Timers that detect a dead peer stay finite: connect, first byte, stream idle, MCP startup and MCP no-progress. Budgets on legitimate work are unlimited or very large: total request time, how long a command may live, and steps per turn. A tool result's share of the model's context is capped, but only because the full output is saved to a file the model can read. opencode V2 shows this most clearly. It answered most of its users' complaints about limits by redesigning behaviour, not by adding settings. Output tokens are fitted to the context window up to 256K. A command that hits its timeout moves to the background instead of being killed. Tool output gets a 2,000-line / 50 KiB preview plus a spill file. It exposes only about a dozen limit settings. agk is different: most of its roughly 338 constants cut silently, and nothing they cut is ever saved. The fix this report proposes has four parts. First, one typed limits registry, read from `~/.config/agk/config.toml` and `<root>/.agenkitty/config.toml`; each key merges separately, the project file overrides the user file, and `--config <path>` overrides both. Second, key names that carry their unit (`_ms`, `_bytes`, `_tokens`, `_percent`). Third, an explicit `"unlimited"` value. Fourth, errors instead of silent clamps. Work budgets default to unlimited. A limit stays finite only where the provider, the context window or memory safety forces it:
- **Anthropic `max_tokens`:** the model registry's maximum (128K on current Claude models), with a 32,000-token fallback setting for unknown models.
- **Tool output in context:** 5% of the context window, with the full output spilled to the session artifact store.
- **Connection timers:** 15 s to connect, 10 minutes to the first byte, 5 minutes of stream silence.
- **Retries:** 4.
- **MCP tool calls:** a 12-hour ceiling, which the MCP spec asks for.

The first changes to ship are the registry and the removal of Anthropic's fixed 4,096-token reply cap. That cap is one of the limits agk users hit most often today.

## opencode V2 answered limit complaints with redesign, not settings

opencode's current V2 core (commit `ea5c269`, December 2026) runs one generic limiter, `ToolOutput.truncate`, over every tool result. It also runs it over every tool error, because "A failed tool's message reaches the model like its output does, so it gets the same limits" ([step.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/runner/step.ts#L164-L181)). The limiter keeps at most **2,000 lines or 50 KiB** and keeps the **head**. It cuts once, at a boundary that is safe for UTF-8 and grapheme clusters. It writes the full text to `~/.local/share/opencode/tool-output/tool_<id>`, keeps it for **7 days**, and appends `[showing lines 1-N of T; full output saved to <path>]` ([tool-output.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L13-L16), [marker](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L114-L124)). The limiter skips any tool that sets `metadata.truncated` itself ([skip rule](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L84)). `read`, `grep`, `glob` and `shell` all set it, so no output is cut twice. Users can change only `tool_output.max_lines` and `tool_output.max_bytes`. Both must be positive integers, there is no way to turn truncation off, and both were added in April 2026 ([PR #23770](https://github.com/anomalyco/opencode/pull/23770)). The weak spot shows in the issue tracker. An open issue says keeping only the head drops the useful tail of skill and MCP results, and that the model "often continues without reading" the spill file ([#62718](https://github.com/anomalyco/opencode/issues/62718)).

File reads page themselves. Each page holds at most **2,000 lines and 50 KiB**, lines are numbered `N: `, and the page ends with an `[Output truncated. Continue reading with offset: N]` footer. A file that fits is returned whole. A single line over 50 KiB is replaced by a 2,000-character excerpt ([read-filesystem.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L12-L21), [read.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L399-L437)). `grep` and `glob` return 100 results by default. The model can raise that with no upper bound, and searches time out after 30 seconds ([filesystem.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/filesystem.ts#L68-L85)). None of the read or search numbers can be configured.

The shell tool shows the redesign most clearly. V1 **killed** a command at its timeout and kept only the tail of its output ([V1 shell.ts](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/shell.ts#L540-L565)), and users reported that this killed their dev servers ([#20403](https://github.com/anomalyco/opencode/issues/20403)). V2 still waits in the foreground for **2 minutes by default, 10 at most**. A command that reaches that limit now **moves to the background**, and the session is told when it finishes ([constants](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L34-L40), [notice](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L210-L221)). Background commands have no timeout unless the model sets one. A timeout the model sets stops the command with SIGTERM, then SIGKILL 3 seconds later ([clamping](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L548-L564)). Output streams to a file. The model sees the first half and last half of the `tool_output` budget, with a `[lines a-b of T cut (X KB); full output saved to <file>]` note between them, and capture is capped at 64 MiB ([shell.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L884-L923), [capture.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell/capture.ts#L20)).

Provider requests have three separate timers, set under `providers.<id>.settings` ([provider.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/provider.ts#L84-L118), [docs](https://opencode.ai/docs/providers#timeouts)):
- `headerTimeout`: 300 s, or 600 s for Gemini and DeepSeek models.
- `chunkTimeout`, the gap allowed between streamed chunks: 900 s, because "DeepSeek have specifically asked clients to allow at least 15 minutes".
- `timeout`, for the whole request: **no default**.

Each takes milliseconds, `false` turns it off, and `0` is invalid. Retry behaviour is fixed in code ([model-retry.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/model-retry.ts#L11-L98)). opencode retries 10 times with jittered gaps of 2–10 s, about 84 s in all. It honours `retry-after` for up to 15 minutes, retries a timed-out request 3 times, and keeps retrying for up to an hour when the network is unreachable. Output tokens are capped at `min(limit.output || 32,000, 256,000)`. That figure is then reduced to fit the room left in the window, with 1% headroom, a 15% margin on the token estimate, and a floor of 1,024. Anthropic requests get 32,000 when nothing else sets a value ([model-request.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-request.ts#L104-L113), [anthropic-messages.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/ai/src/protocols/anthropic-messages.ts#L40)). This formula replaced V1's silent 32K cap, which users had been getting around with an environment variable ([#29363](https://github.com/anomalyco/opencode/issues/29363)).

MCP has three timeouts in positive milliseconds ([client.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/mcp/client.ts#L79-L83), [merge](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/plugin/mcp.ts#L41-L54)):
- `startup`: 30 s.
- `catalog`: 30 s.
- `execution`: **12 hours**.

They can be set for all servers under `mcp.timeout` and for one server under that server's entry; the two merge field by field. Progress notifications do not extend the execution deadline. MCP results have no size cap of their own and pass through the generic 50 KiB head cut. A Figma user reported that design data was silently dropped at 50 KB, and the report was closed as not planned ([#35661](https://github.com/anomalyco/opencode/issues/35661)).

Compaction is on by default. It triggers at the window minus `max(15%, 16k)` tokens; `compaction.buffer` changes the margin and accepts `"N%"` or a token count. It keeps about 15,000 recent tokens verbatim and can prepare the summary in the background. V1's pruning of old tool outputs is gone ([compaction docs](https://opencode.ai/docs/compaction), [constants](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L122-L173)). The verbatim part still cuts each tool result to 1,250 characters, which drops the spill path; an issue about this is open ([#69519](https://github.com/anomalyco/opencode/issues/69519)). Permission prompts wait indefinitely. Unattended runs use a separate rule set, and anything it does not allow is denied ([permission.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/permission.ts#L351-L375)).

Configuration is JSON or JSONC, stacked in nine layers ([config.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config.ts#L334-L450), [config docs](https://opencode.ai/docs/config)):
- **Lowest:** managed policies.
- **Middle:** the global `~/.config/opencode` file, project files, and `.opencode/` overlays.
- **Highest:** managed settings (`/etc/opencode`, MDM, the Windows registry).

An unset key means the default. Unknown and legacy keys produce warnings instead of failing the file ([normalize.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/normalize.ts#L31-L35)). Two details are worth not copying. First, `tool_output` is taken whole from the highest file that sets it, while `compaction` and `mcp.timeout` merge per field ([observers.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/plugin/observers.ts#L79-L91)). So a project file that sets only `max_bytes` quietly resets `max_lines` to the default. Second, `webfetch` takes its timeout in seconds while `shell` takes milliseconds ([webfetch.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/webfetch.ts#L14-L30)). In total, opencode exposes about a dozen limit settings:
- the two `tool_output` fields
- the compaction fields
- the three MCP timeouts
- the three provider timeouts
- per-model `limit.*`
- `media.image.*`
- agent `steps`, which has no default limit ([agent.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/agent.ts#L23))

Every other limit is a constant chosen to be generous.

## Six more harnesses converge on five moves

The other source snapshots are Codex CLI at `640a5d9`, Gemini CLI at `2ecf9dc`, Goose at `b87aff2` and Cline at `e75f316`, all from December 2026. Aider is at `5dc9490`, from May 2026; its repository has been quiet since then. Claude Code is closed source, so its numbers come from its documentation and changelog. The table compresses what each harness does; sources are cited in the paragraphs below and in the opencode section above.

| Limit | opencode | Codex CLI | Claude Code | Gemini CLI | Goose | Cline | Aider |
|---|---|---|---|---|---|---|---|
| Shell output to model | 2,000 lines / 50 KiB, head+tail, spill file | 10k tokens (model policy), head+tail, no spill | ~30k chars; past that a spill file plus a 2k-char head preview; failures get a 10k head+tail excerpt | 40k chars, 20% head / 80% tail, spill file | 2,000 lines / 50 KB, then a 50-line / 10 KB tail, spill file | 48k chars head+tail, no spill | none; the user confirms adding output |
| Generic / MCP result | same 50 KiB head cut, spill | 10k tokens; per-tool `output_token_limit` | 25k tokens or 50k chars, then file | shell threshold, single-text MCP only | 200k chars, then temp file | 8k-char request-builder backstop | no MCP |
| File read | 2,000 lines / 50 KiB per page | through the shell | 25k tokens per call; refuses whole files over 256 KB | 2,000 lines, 2,000 chars per line, 20 MB | through the shell | 2,000 lines / 48k chars | whole file via `/add` |
| Command timeout | 2 min (max 10), then background | 10 s yield (max 30 s), no wall clock | 2 min (max 10), then background | none; 300 s inactivity | 300 s; 0 = none | 30 s | none |
| Provider timers | headers 300 s, chunk gap 900 s, no total | stream idle 300 s, no total | headers 600 s, stream idle ≥300 s | headers 60 s | total 600 s | 30 s helper; Ollama 300 s to first byte | 600 s |
| Retries | 10 | 4 request / 5 stream, capped at 100 | 10 (capped at 15) | 10 (max 10) | 3 | 3 + 3 | backoff up to 60 s |
| Anthropic `max_tokens` | 32,000 default; fitted to window, ≤256K | not applicable (Responses API only) | per-model; unknown models 32,000, cap 128,000 | not applicable | 4,096 fallback | ≥32k or 0.3 × model max | through `extra_params` |
| MCP timeouts | startup 30 s / catalog 30 s / execution 12 h | startup 30 s / tool 300 s | startup 30 s, total ~28 h, idle 5 min (network) / 30 min (stdio) | 10 min for everything | 300 s | 60 s, clamped to 1–3,600 s | no MCP |
| Human approval timeout | none | none (automatic reviewer 90 s, then deny) | none (2-min countdown on critical-path removals in auto modes) | none found | none found | none found | not applicable |
| Compaction trigger | window − max(15%, 16k) | 90% of window (hard limit 95%) | model limit; 400K "auto" on 1M models | 50% | min(80%, 225k tokens) | 90% | history over 1/16 of input |

**The first move is to spill output instead of discarding it.**
- **Claude Code** returns about 30,000 characters of Bash output inline. Beyond that, it returns a saved file's path plus a head preview. Failures get a head-and-tail excerpt instead, because the error usually sits at the end ([tools reference](https://code.claude.com/docs/en/tools-reference#output-limits)). MCP results over 25,000 tokens or 50,000 characters are saved to the session's `tool-results` directory ([MCP docs](https://code.claude.com/docs/en/mcp#mcp-output-limits-and-warnings)).
- **Gemini CLI** keeps 20% head and 80% tail of a 40,000-character budget. That budget shrinks to `4 × (token limit − last prompt tokens)` when the context is nearly full, and the full output is saved under the project temp directory ([fileUtils.ts](https://github.com/google-gemini/gemini-cli/blob/2ecf9dce45c43d3277b417a482ec70965cc66203/packages/core/src/utils/fileUtils.ts#L810-L834), [config.ts](https://github.com/google-gemini/gemini-cli/blob/2ecf9dce45c43d3277b417a482ec70965cc66203/packages/core/src/config/config.ts#L3881-L3888)).
- **Goose** shows a bounded tail, saves the full output to a temp file, and caps capture at a 10 MiB head-plus-tail buffer so a runaway command cannot exhaust memory ([shell.rs](https://github.com/aaif-goose/goose/blob/b87aff279222ebf269f228651120043023c749bf/crates/goose/src/agents/platform_extensions/developer/shell.rs#L167-L180)).

Codex and Cline do not spill:
- **Codex** keeps half head and half tail, drops the middle for good, and persists at most 64 KiB per command ([truncate.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/string/src/truncate.rs#L148), [policy.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/rollout/src/policy.rs#L20)).
- **Cline** removes the middle of command output at 48,000 characters and tells the model to "Refine the command" ([output-limits.ts](https://github.com/cline/cline/blob/e75f316da78292d15add2865b89eec8503f24b55/sdk/packages/core/src/extensions/tools/executors/output-limits.ts#L22-L40)).

The evidence favours spilling. In a study of session logs from MCP middleware, agents made **no** requests for a second chunk of a tool response ([arXiv:2608.26130](https://arxiv.org/abs/2608.26130); the notes flag a mismatch between its ID and its stated date, so check the citation before reusing it). Vercel's harness course warns that "a tool that silently truncates is worse than no truncation at all" ([Vercel Academy](https://vercel.com/academy/build-ai-agent-harness/tool-output-design.md)).

**The second move is to background a long command instead of killing it.** Claude Code switched to this in 2.0.19 ("Auto-background long-running bash commands instead of killing them") ([CHANGELOG](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md)), and opencode V2 did the same. Codex goes further: `exec_command` waits at most 30 s for output and then returns a session ID. The model then polls the process, which has no wall-clock limit ([unified_exec/mod.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/mod.rs#L69)). Gemini CLI bounds only silence: a 300-second inactivity timer that resets on every output event ([settingsSchema.ts](https://github.com/google-gemini/gemini-cli/blob/2ecf9dce45c43d3277b417a482ec70965cc66203/packages/cli/src/config/settingsSchema.ts#L1664-L1673)).

**The third move is to separate timers that detect a dead peer from budgets on real work.**
- **Claude Code**: `API_TIMEOUT_MS` (600 s) bounds only the wait for response headers. Its stream-idle watchdog refuses values below 5 minutes "to absorb extended thinking pauses and proxy buffering" ([env vars](https://code.claude.com/docs/en/env-vars)).
- **Codex** has a 300,000 ms stream-idle timeout and no total request timeout at all ([model-provider-info](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L75), [client_builder.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/http-client/src/client_builder.rs#L418)).
- **Cline**'s Ollama wrapper bounds only the time to the first response; "streaming the body is never interrupted" ([ollama.ts](https://github.com/cline/cline/blob/e75f316da78292d15add2865b89eec8503f24b55/sdk/packages/llms/src/providers/vendors/ollama.ts#L65)).
- **Anthropic's SDK** fails a started stream after 5 minutes without data, and its non-streaming timeout is 10 minutes ([Python SDK](https://platform.claude.com/docs/en/cli-sdks-libraries/sdks/python)).

Timeout complaints in Goose, Cline and Aider come mostly from local-model users whose prefill legitimately runs past 5 minutes ([Cline #16050](https://github.com/cline/cline/issues/16050), [Cline #13843](https://github.com/cline/cline/issues/13843)).

**The fourth move is to take model limits from model metadata, not constants.**
- **Codex** stores a truncation policy with each model's metadata ([models.json](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/models-manager/models.json)).
- **Claude Code** sets per-model output defaults and caps, and uses 32,000 for unknown models ([env vars](https://code.claude.com/docs/en/env-vars)).
- **Cline** sends `max(32k, 0.3 × the model's max output)`, then clamps that to the model's maximum and the room left in context ([gateway.ts](https://github.com/cline/cline/blob/e75f316da78292d15add2865b89eec8503f24b55/sdk/packages/llms/src/providers/gateway.ts#L193-L245)).
- **Aider** derives its repo-map and chat-history budgets from the model's input window, at 1/8 and 1/16 with clamps ([models.py](https://github.com/Aider-AI/aider/blob/5dc9490bb35f9729ef2c95d00a19ccd30c26339c/aider/models.py#L782-L789)).

The counter-example is Goose. When the catalog has no output limit, it falls back to 4,096 tokens ([model.rs](https://github.com/aaif-goose/goose/blob/b87aff279222ebf269f228651120043023c749bf/crates/oi-kit-provider-types/src/model.rs#L370-L376)). One of its providers sent that 4,096 and reasoning models spent it all thinking or cut their tool calls short ([#12503](https://github.com/aaif-goose/goose/issues/12503)).

**The fifth move is to put no timeout on a human approval.** Neither opencode nor Codex times out a pending prompt ([Codex approvals.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/approvals.rs)), and the notes found no such timeout in Gemini CLI, Goose or Cline. Two exceptions exist, and both deny when time runs out:
- Claude Code shows a 2-minute countdown, but only on critical-path removals in its autonomous modes ([permission modes](https://code.claude.com/docs/en/permission-modes#time-limits-and-denials-in-auto-and-bypasspermissions-modes)).
- Codex's automatic reviewer gets 90 s and then denies ([guardian](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/ext/guardian-reviewer/src/lib.rs#L93)).

Headless runs use a "deny instead of prompting" switch, not a timer ([settings reference](https://code.claude.com/docs/en/settings-reference#permissions-denyinsteadofprompting)). ACP sets no timeout. If an agent does stop waiting, the spec says it SHOULD send `$/cancel_request`, and the outcome is cancelled, never allowed ([ACP v2](https://agentclientprotocol.com/protocol/v2/cancellation.md)).

**How the harnesses expose these settings varies more than the defaults do.**
- **Codex** has a TOML struct whose doc comments state each default; a binary turns them into a JSON schema. Its layers have numbered precedence: packaged defaults < MDM < system < user < project < session flags. It uses "0 disables" for some keys and `NonZero` types where zero makes no sense ([config_layer_source.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_layer_source.rs#L78), [config.schema.json](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/config.schema.json#L458)). Retry counts are silently capped at 100. Its generic `-c key=value` override is being deprecated in favour of dedicated flags ([config_override.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/cli/src/config_override.rs#L15)).
- **Gemini CLI** uses one typed schema that records `unit`, `minimum` and `requiresRestart` and generates the docs and the settings dialog. It still mixes seconds and milliseconds and silently caps `maxAttempts` at 10 ([settingsSchema.ts](https://github.com/google-gemini/gemini-cli/blob/2ecf9dce45c43d3277b417a482ec70965cc66203/packages/cli/src/config/settingsSchema.ts#L374-L383)).
- **Claude Code** has grown about 100 environment variables. Which of a variable and a settings key wins is decided pair by pair, and its own docs have to warn that `CLAUDE_CODE_AUTO_COMPACT_WINDOW=200` means 200 tokens while `/autocompact 200` means 200,000 ([model config](https://code.claude.com/docs/en/model-config#set-the-auto-compact-window), [settings precedence](https://code.claude.com/docs/en/settings#settings-precedence)).
- **Goose** lets an upper-case environment variable override any config key ([base.rs](https://github.com/aaif-goose/goose/blob/b87aff279222ebf269f228651120043023c749bf/crates/goose/src/config/base.rs#L773-L775)). Yet `0` is an error for its context limit, "disabled" for compaction, and "no deadline" for the shell ([base.rs](https://github.com/aaif-goose/goose/blob/b87aff279222ebf269f228651120043023c749bf/crates/goose/src/config/base.rs#L1377-L1397)).
- **Cline** removed its user-tunable terminal-output and request-count limits in 4.0 in favour of fixed constants. It clamps MCP timeouts to 1–3,600 seconds because values above that "are almost always a milliseconds/seconds mix-up" ([mcp.ts](https://github.com/cline/cline/blob/e75f316da78292d15add2865b89eec8503f24b55/sdk/packages/shared/src/mcp.ts#L1-L50)).

The most common failure across all of them is an inner timer that quietly caps an outer, configured one:
- Claude Code fixed `MCP_TOOL_TIMEOUT` not raising a 60-second per-request timer in 2.1.142, and a hard-coded 5-minute request timeout in 2.1.101 ([CHANGELOG](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md)).
- Cline's MCP calls ignored the user's timeout and used a fixed 5 seconds ([#7635](https://github.com/cline/cline/issues/7635), [#12576](https://github.com/cline/cline/issues/12576)).
- Gemini CLI's ACP path skips truncation altogether ([#29777](https://github.com/google-gemini/gemini-cli/issues/29777)).

## agk cuts output silently and keeps nothing it cuts

agk's inventory lists **338 hard-coded limits**: 202 product choices, 64 safety bounds, 58 timings and 14 protocol rules. Of these, **297 cannot be configured at all**. A user can change only the `[skills]` budgets, the `[web]` limits, and the MCP per-server `initTimeoutMs` and `requestTimeoutMs` ([config.rs](../crates/agenkitty-core/src/config.rs), [loader.rs](../crates/agenkitty/src/tools/mcp/loader.rs#L124)). The harm comes from the order of the cuts. Each tool cuts its output before anything is saved, and the result the model sees is the only copy written to the thread on disk. Three more cuts follow:
- The event log keeps 2 KiB per string.
- The ACP turn redactor cuts every JSON string at 2,048 bytes before a 4,096-byte preview cap applies ([redact.rs](../crates/agk-core/src/redact.rs#L97), [rpc.rs](../crates/agenkitty/src/acp/rpc.rs#L10)).
- `/export` writes only user and assistant text, even though the TUI's truncation line says "/export for full text" ([runtime.rs](../crates/agenkitty/src/supervisor/runtime.rs#L1391), [transcript.rs](../crates/agk-tui/src/transcript.rs#L1287)).

Nothing that was cut can be recovered.

The limits users meet most are all fixed, and most clamp silently.
- **Anthropic reply length.** `DEFAULT_MAX_TOKENS = 4096` ([agk-anthropic lib.rs](../crates/agk-anthropic/src/lib.rs#L64)) is never overridden, because agenkitty's `AgentConfig` never sets `max_tokens` ([runtime.rs](../crates/agenkitty/src/supervisor/runtime.rs#L665)). Every Claude reply therefore stops at 4,096 tokens plus the thinking budget, even though current models allow 128K.
- **process.run.** It keeps 64,000 bytes of stdout, 32,000 bytes of stderr and 400 lines, but buffers only the first 1 MiB. Its "tail" is therefore the tail of the first megabyte. It silently clamps the model's `timeout_ms` to 600,000 and kills the command there ([run.rs](../crates/agenkitty/src/tools/process/run.rs#L25)).
- **fs.read.** It silently clamps `max_lines` to 200 and scans only the first 1 MiB, so lines past that point cannot be read at any offset ([read.rs](../crates/agenkitty/src/tools/fs/read.rs#L14)).
- **MCP results.** Each text block is cut at 8 KiB, and an input schema over 32 KiB is replaced with `{"type":"object"}` ([adapter.rs](../crates/agenkitty/src/tools/mcp/adapter.rs#L48), [common.rs](../crates/agenkitty/src/tools/mcp/common.rs#L272)).
- **Approvals.** A pending approval is denied after 120 s through an inline `Duration::from_secs(120)` ([approvals.rs](../crates/agenkitty/src/acp/approvals.rs#L97)).
- **Compaction.** It times out after 60 s, writes a 4,096-token summary, and keeps only 2,048 recent tokens verbatim ([acp/agent.rs](../crates/agenkitty/src/acp/agent.rs#L495), [agent.rs](../crates/agk/src/server/agent.rs#L645)).

agk also has mismatches of the kind behind Claude Code's and Cline's timeout bugs:
- The MCP HTTP transport's fixed 60-second reqwest timeout overrides any `requestTimeoutMs` above 60,000 ([http.rs](../crates/agenkitty/src/tools/mcp/transport/http.rs#L140)).
- The model registry's 5-second per-request timeout overrides the 29-second source budget agenkitty sets ([model_registry.rs](../crates/agk/src/server/model_registry.rs#L18), [model_catalogue.rs](../crates/agenkitty/src/args/model_catalogue.rs#L40)).
- `session.summary` accepts 32 KiB, stores 16 KiB and exports 8 KiB ([summary.rs](../crates/agenkitty/src/tools/session/summary.rs#L20)).
- `[agent] max_steps_per_turn` is parsed but never read ([args.rs](../crates/agenkitty/src/args.rs#L873)).
- The TUI allows 8 attached files where agenkitty allows 16 ([TUI](../crates/agk-tui/src/app/attachments.rs#L26), [agenkitty](../crates/agenkitty/src/attachments.rs#L15)).
- The output reserve is 4,096 tokens in one place while the compaction check assumes 1,024 ([runtime.rs](../crates/agk/src/server/runtime.rs#L862)).

Some building blocks already exist.
- **The `[web]` section is the pattern to follow.** Its fields are optional, unset means no limit, and its errors name the key and the file. It falls back to the registry's `max_output` for Anthropic ([provider_web.rs](../crates/agenkitty/src/tools/provider_web.rs#L151)).
- **The artifact store already pages content** with `artifact.read` ([artifacts/common.rs](../crates/agenkitty/src/tools/artifacts/common.rs#L35)).
- **A blob store exists but is unused.** `ExternalizingSessionStore` was built for large tool outputs ([blob.rs](../crates/agk/src/server/session/blob.rs)).
- **The provider builders already have the right methods** (`with_default_max_tokens`, `with_request_timeout`, `with_max_retries`); nothing calls them yet.

## Bound liveness, not work: where "uncapped" is safe

The owner's rule ("never hard-code limits; each becomes a setting that defaults to uncapped wherever that is safe") needs a test for "safe". The harnesses supply one. A limit can default to unlimited when two things hold. It must bound **legitimate work**, such as generation time, command lifetime, steps, read size or patch size. And some other bound must still catch a **dead or runaway** operation:
- a liveness timer (connect, first byte, stream idle, MCP no-progress);
- the context window, defended by a spill file;
- a memory or disk bound.

That is why Codex can leave total request time unlimited behind a 300-second stream-idle timer. It is also why opencode can leave background commands unlimited behind backgrounding and session teardown, and Claude Code can allow about 28 hours of MCP time behind a 5-minute no-progress timer. Liveness timers themselves cannot be unlimited: with no timer, a silent peer hangs the turn forever. Anthropic's own SDK, Codex and Claude Code all settle on about **5 minutes of silence** ([Python SDK](https://platform.claude.com/docs/en/cli-sdks-libraries/sdks/python), [env vars](https://code.claude.com/docs/en/env-vars)).

The table lists every class of agk limit that cannot default to unlimited, and what each should default to instead. Each default is still a setting.

| Limit | Why it cannot be unlimited | Default instead | Basis |
|---|---|---|---|
| Anthropic `max_tokens` | The Messages API requires it; it has no "optional" label ([Create a Message](https://platform.claude.com/docs/en/api/messages/create)) | `"model"`: the registry's `max_output` (128K on current Claude models, 64K or 32K on older ones), with `unknown_model_max_output_tokens = 32_000` | Claude Code and opencode both use 32,000 for unknown models. Claude 4.5+ accepts input plus `max_tokens` above the window and stops with `model_context_window_exceeded` ([context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows)) |
| Tool output in context | A single result larger than the remaining window makes the provider reject the whole request; context also degrades with size | 5% of the context window, and never more than the remaining room; the full output always goes to a spill file | Gemini CLI clamps to the remaining room. 5% of 200K ≈ 10K tokens, which matches Codex's 10K default; 5% of 1M ≈ 200 KB, which matches Goose's 200,000-character cap |
| Context window / compaction | Input over the window returns 400 "prompt is too long" | Compact at 90% of the window; `auto = false` allowed, with a clear error on overflow | Codex 90%, Cline 90%, agk today 90% |
| Connect, first byte, stream idle | Without them, a silent peer hangs forever | 15 s / 600 s / 300 s | Claude Code `API_TIMEOUT_MS` is 600 s; Anthropic's SDK, Codex and Claude Code idle at 300 s |
| Retries | A tier spend-cap 429 "keeps failing until access resumes" ([API errors](https://platform.claude.com/docs/en/api/errors)) | 4 | Codex 4; Anthropic SDK 2; Claude Code and opencode 10 |
| MCP tool total time | The spec says clients SHOULD always enforce a maximum, regardless of progress ([MCP cancellation](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation#timeouts)) | 12 h, plus a no-progress timer of 300 s (HTTP) or 1,800 s (stdio); `"unlimited"` accepted | opencode `execution` 12 h; Claude Code idle 5 min / 30 min |
| Capture on disk, QuickJS heap and stack, ACP frame, MCP body, redirects, JSON depth | Unlimited turns a bounded error into a full disk, a crash or a hang | Today's values, settable only in the user file; `"unlimited"` rejected where it would mean a crash or a hang | Codex keeps exec at 1 MiB "so a single runaway command cannot OOM the process" ([exec.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L81)); opencode captures 64 MiB |
| Compaction that does not shrink the context | Repeated compaction loops burn tokens | Stop automatic compaction after 3 consecutive passes that do not converge | Claude Code's thrash guard ([troubleshooting](https://code.claude.com/docs/en/troubleshooting#auto-compaction-stops-with-a-thrashing-error)); Gemini CLI compacted 45 times in one hour ([#30561](https://github.com/google-gemini/gemini-cli/issues/30561)) |
| code.run CPU time | A busy JavaScript loop never yields, and no liveness timer sees it | 20,000 ms of CPU time; wall-clock time unlimited | agk today uses 20 s of wall-clock time ([code_mode.rs](../crates/agk/src/server/code_mode.rs#L18)) |

Everything else can default to unlimited, because one of the bounds above already guards it:
- total request time on a streamed generation;
- how long a process may live once it has been handed to the background;
- the ceiling on a timeout the model asks for;
- steps per turn;
- fs.read lines and scan size;
- the maximum fs.list, fs.search and fs.exists counts (their small *default* page sizes stay as defaults);
- patch size, file count and hunk count;
- code.run wall-clock time, nested-call count and source size;
- MCP schema and description sizes;
- waiting on a human approval;
- compaction and title request time;
- storage sizes for notes, summaries and memory.

For OpenAI-compatible providers, omitting the output cap is the unlimited case. OpenAI, Gemini and OpenRouter all accept a request without one, and OpenRouter then "omits it upstream" ([OpenRouter parameters](https://openrouter.ai/docs/api/reference/parameters)). That is what agk already does.

The 14 protocol rows, such as the 64-character tool-name limit, are not limits agk chooses. A setting could only let a user produce 400 errors. They should stay as named constants that cite their spec, or be read from model metadata, and the ast-grep rule proposed below should exempt them by annotation. agk is an MCP client, so it should accept and clean up longer MCP tool names, not enforce the spec's 128-character SHOULD ([MCP tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)).

## The design: one registry, two TOML files, unit-named keys

### Two files merged per field, with a session file on top

Limits should live in the format agk already uses: TOML with `deny_unknown_fields`, so that a misspelled key never silently runs under the defaults ([config.rs](../crates/agenkitty-core/src/config.rs)). Values resolve in four layers, lowest first:
1. defaults generated from one Rust limits registry;
2. a new user file, `config.toml`, in the directory that `config_directory()` already resolves: `AGK_CONFIG_DIR`, then `$XDG_CONFIG_HOME/agk`, then `~/.config/agk`, or `%APPDATA%\agk` on Windows ([preferences.rs](../crates/agenkitty/src/args/preferences.rs#L9));
3. the existing project file, `<root>/.agenkitty/config.toml`;
4. any files passed with `--config <path>`, which is repeatable and suits a CI profile.

Each key merges separately, so a project that sets `max_inline_bytes` keeps the user's `max_inline_lines`. That avoids the opencode `Config.latest` trap. Four sections may appear only in the user file:
- `[tui]`, display limits for the person's terminal;
- `[acp]`, wire previews and frame size;
- `[safety]`, memory and DoS bounds;
- `[models.override."<id>"]`, patches for registry gaps.

A project file that sets one of them gets an error naming the user file.

MCP servers keep their per-server overrides in the MCP JSON file, in the camelCase keys agk already uses: `initTimeoutMs`, `requestTimeoutMs`, plus a new `idleTimeoutMs` and a per-tool `maxOutputBytes`. Defaults for every server go in `[mcp]`. Per-account provider overrides go in `[provider.account.<id>]`, matching the account IDs in `accounts.toml`.

There should be no environment variable per limit. Claude Code's ~100 variables needed a separate precedence table for each pair, and Goose ended up with some settings that work only as environment variables. Codex is retiring its generic `-c` override. `AGK_CONFIG_DIR` already lets a user move the user file, and `--config` covers one-off runs.

`agk doctor` should print every registered limit with its effective value and the layer it came from, as Codex's loader does when it tracks the origin of each key ([loader README](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/loader/README.md#L26)).

### Units in the name, "unlimited" spelled out, clamps turned into errors

Every key names its unit: `_ms`, `_bytes`, `_lines`, `_tokens` or `_percent` (1–100). Values are plain integers, and TOML's native `64_000` digit separators avoid Claude Code's old bug where `1e6` was read as `1`. A value is one of three things:
- **Absent:** the registry default.
- **`"unlimited"`:** no cap. This is needed so that a project can lift a cap set in the user file.
- **A number.**

Some keys also accept a named source, such as `"model"` for `max_output_tokens`. `0` means a literal zero where zero makes sense, as in `max_retries = 0` or `keep_recent_tokens = 0`. Elsewhere it is rejected, as Codex rejects zero with `NonZero` types. In Rust this is `Option<Bound<T>>` with `enum Bound<T> { Unlimited, At(T) }`, plus a `NamedOr<T>` for keys such as `"model"`.

Out-of-range values are errors that name the file and key, following the `[web]` message style. agk never clamps silently. A per-call value from the model that exceeds a user's cap runs at the cap, and the tool result says so; the user's cap is a rule the model must know about.

Tool descriptions must be generated from the effective values. Codex removed hard-coded "10 KB / 256 lines" text from its prompts after the text drifted from the configured limit and models paged unnecessarily ([#7867](https://github.com/openai/codex/issues/7867)).

### Defaults for the limits users meet first

The table gives about 40 of the roughly 338 keys; the rest follow the policy in the previous section. The "Today" column shows agk's current behaviour.

| Key | Default | Today | Precedent |
|---|---|---|---|
| `provider.max_output_tokens` | `"model"`: registry maximum for Anthropic; field omitted for OpenAI-compatible | 4,096 (Anthropic) | opencode fits to the window up to 256K; Claude Code uses per-model caps |
| `provider.unknown_model_max_output_tokens` | 32_000 | none | Claude Code, opencode |
| `provider.connect_timeout_ms` | 15_000 | 15 s | Codex websocket connect 15 s |
| `provider.first_byte_timeout_ms` | 600_000 | 120 s (non-streaming total) | Claude Code `API_TIMEOUT_MS`; Anthropic SDK 10 min |
| `provider.stream_idle_timeout_ms` | 300_000 | none on streams | Anthropic SDK, Codex, Claude Code minimum |
| `provider.total_timeout_ms` | `"unlimited"` | none on streams | opencode `timeout`, Codex |
| `provider.max_retries` | 4 | 2 | Codex `request_max_retries` |
| `provider.retry_backoff_initial_ms` / `_max_ms` | 250 / 8_000 | 250 ms × 2^5 | Anthropic SDK 0.5–8 s |
| `provider.retry_after_max_ms` | `"unlimited"` | 30 s | Codex honours server advice; opencode allows up to 15 min |
| `provider.thinking_budget_tokens.<level>` | today's table, applied only to models that accept budgets and kept below `max_tokens` | 1,024–24,576 | Manual budgets are deprecated on Claude 4.6 and not accepted on later models ([models overview](https://platform.claude.com/docs/en/about-claude/models/overview)) |
| `agent.max_steps_per_turn` | `"unlimited"` | parsed but unused (CLI passes 0, meaning unlimited) | opencode `steps` has no default |
| `tools.output.max_inline_percent` | 5 (of the context window, never above the remaining room) | 64,000 B stdout; 8 KiB per MCP block; 200 lines | Codex 10K tokens; Gemini CLI remaining-room clamp |
| `tools.output.max_inline_bytes` / `_lines` | `"unlimited"` (optional absolute caps) | see above | opencode `tool_output` |
| `tools.output.head_percent` / `failure_head_percent` | 50 / 20 | 200 head / 200 tail lines | Codex 50/50; Gemini CLI 20/80; Claude Code failure excerpt |
| `tools.output.max_capture_bytes` | 67_108_864 (64 MiB per call, on disk) | 1 MiB in memory | opencode 64 MiB; Claude Code spill files truncated past 64 MiB |
| `tools.output.spill_retention_days` | `"unlimited"` (kept as long as the session) | none | opencode 7 days |
| `tools.process.foreground_wait_ms` | 120_000, then hand off to a background handle | 30 s, then kill | Claude Code, opencode |
| `tools.process.timeout_ms` / `max_timeout_ms` | `"unlimited"` / `"unlimited"` | 30 s / 600 s silent clamp | Codex has no wall clock; Gemini CLI has none |
| `tools.process.kill_grace_ms` | 2_000 | 2 s | opencode 3 s |
| `tools.fs.read_max_lines` / `read_scan_bytes` | `"unlimited"` (pages bounded by the inline budget) | 200 / 1 MiB | opencode pages of 2,000 lines / 50 KiB |
| `tools.fs.list_max_entries` / `search_max_results` | `"unlimited"` (defaults of 80 / 20 stay as page sizes) | 300 / 100 | opencode, Gemini CLI: model may raise |
| `tools.patch.max_input_bytes` / `max_files` / `max_hunks` | `"unlimited"` | 256 KiB / 50 / 200 | Codex `apply_patch` has no caps |
| `tools.code_mode.cpu_timeout_ms` / `wall_timeout_ms` | 20_000 / `"unlimited"` | 20 s wall | Codex `code_mode` yield 30 s |
| `mcp.startup_timeout_ms` | 30_000 | 30 s | Codex, Claude Code, opencode |
| `mcp.tool_timeout_ms` | 43_200_000 (12 h) | 60 s (60 s HTTP ceiling) | opencode `execution` |
| `mcp.http_idle_timeout_ms` / `stdio_idle_timeout_ms` | 300_000 / 1_800_000, reset by progress notifications | none | Claude Code `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT` |
| `mcp.max_schema_bytes` / `max_description_bytes` | `"unlimited"`; if set, schemas are shrunk step by step, never replaced | 32 KiB (schema replaced) / 16 KiB | Codex strips descriptions, then definitions, then deep objects ([compaction.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/tools/src/json_schema/compaction.rs#L16)) |
| `compaction.trigger_percent` / `trigger_tokens` | 90 / `"unlimited"` | 90% | Codex, Cline; Goose's 225K price-tier option |
| `compaction.keep_recent_tokens` | 20_000 | 2,048 | Codex and Cline 20K; opencode 15K |
| `compaction.summary_max_output_tokens` | `"model"` | 4,096 | Cline raised its summary cap from 4,096 to 8,192 because reasoning used it up ([compaction-shared.ts](https://github.com/cline/cline/blob/e75f316da78292d15add2865b89eec8503f24b55/sdk/packages/core/src/extensions/context/compaction-shared.ts#L15-L36)) |
| `compaction.timeout_ms` / `max_consecutive_passes` | `"unlimited"` / 3 | 60 s / none | Claude Code thrash guard |
| `approvals.timeout_ms` | `"unlimited"`; if set, cancel with `$/cancel_request` and deny | 120 s, deny | opencode, Codex, ACP |
| `approvals.when_unattended` | `"deny"` (no approver attached) | prompt waits | opencode Unattended; Claude Code `denyInsteadOfPrompting` |
| `titles.max_output_tokens` / `timeout_ms` | `"model"` with thinking off / `"unlimited"` | 80 tokens / 12 s | opencode leaves titles at the provider default |
| `models.source_timeout_ms` | 29_000, and also used as the per-request timeout | 5 s per request, 29 s budget | fixes the known mismatch |

Two numbers in this table are judgement calls, not findings. The first is the 5% inline share. No controlled study compares head, tail and head+tail cuts or preview sizes. The no-second-page evidence argues for a generous first chunk, while Cline's comment that oversized outputs "cost quadratically" because they are resent on every request argues the other way ([output-limits.ts](https://github.com/cline/cline/blob/e75f316da78292d15add2865b89eec8503f24b55/sdk/packages/core/src/extensions/tools/executors/output-limits.ts#L1-L20)). The second is the four retries. Setting `max_inline_percent = "unlimited"` gives the physical maximum, everything that fits in the remaining room, which is the closest the context window allows to "uncapped".

### One bounding pass, then spill to the artifact store

agk should cut tool output in exactly one place, `dispatch_tool_calls` in the loop core ([loop_core.rs](../crates/agk/src/server/loop_core.rs#L321)), so no execution path can skip it. Gemini CLI's ACP path skipped truncation, and Cline's two cutting layers fought each other until 4.1.28 ([Cline CHANGELOG](https://github.com/cline/cline/blob/e75f316da78292d15add2865b89eec8503f24b55/CHANGELOG.md#L25)).

Tools stop cutting their own output and report raw size. Tools that page themselves set a `paged` flag, copying opencode's `metadata.truncated` rule: `fs.read`, `artifact.read` and `session.events`. The pass skips them, but their page size still comes from the same inline budget.

When output exceeds the inline budget, the pass does four things:
- It writes the full output to the session artifact store under `.agenkitty/sessions/artifacts`. That folder is already excluded from the workspace and readable through `artifact.read`, so no new tool is needed.
- It keeps the head and tail, using `failure_head_percent` when the command failed.
- It inserts a marker at the cut, such as `[output cut: kept lines 1–600 and 9,401–10,000 of 10,000 (1.8 MB); full output in artifact art_7f3c, read with artifact.read]`.
- It sets structured `truncated`, `omitted_bytes` and `artifact_id` fields.

Command output should stream to the spill file as it arrives, with no memory buffer. At `max_capture_bytes` the file keeps a head and a tail and records how many bytes were dropped, as Goose's capture budget does. That requires lifting the artifact store's 4 MiB content limit for spill artifacts ([artifacts/common.rs](../crates/agenkitty/src/tools/artifacts/common.rs#L35)).

The spill file is readable by the model, so the same secret redaction that `process.run` applies before truncating must run before anything is written. This follows the repository rule to keep raw credentials out of model-visible results.

Compaction must carry artifact IDs through its verbatim tail; opencode's open #69519 shows what happens otherwise. The TUI should offer "open full output" by artifact ID instead of pointing to `/export`, and ACP previews should mirror the bounded text the model saw, not a separate 2 KiB or 4 KiB cut.

## Ten ordered steps from constants to settings

The order puts the shared foundation first, then the reply-length fix users hit hardest, then the bugs where one timer caps another. Each step ends with an end-to-end test of the kind both Claude Code's and Cline's histories argue for: a fixture that deliberately runs past every inner default.

| Step | Change | Main agk files | Done when |
|---|---|---|---|
| 1 | Add a limits registry (`LimitSpec`: key, unit, default, kind, which file may set it, doc), the `Bound<T>` type, the user `config.toml`, per-field merge, `--config`; load once in `SessionOptions::prepare` and pass an `Arc<EffectiveLimits>` down instead of re-reading the file at six call sites; `agk doctor` shows origins; add an ast-grep rule `rust-no-hardcoded-limit` (`const` names matching MAX/LIMIT/TIMEOUT/CAP/BUDGET/GRACE/_BYTES/_MS, and inline `Duration::from_*` literals, outside the registry and tests) in warn mode, with valid and invalid cases in `lints/tests/` | `crates/agenkitty-core/src/config.rs`, `crates/agenkitty/src/project/context.rs`, `crates/agenkitty/src/args.rs`, `crates/agenkitty/src/args/preferences.rs`, `lints/rules/` | `agk doctor` lists every migrated limit with its value and source layer |
| 2 | Provider limits: `max_output_tokens = "model"` for Anthropic, with the fallback and the thinking budget kept below it; the compaction summary and titles also use `"model"` and stream; split connect, first-byte, stream-idle and total timers; retry settings; per-account overrides through the existing builder methods; the `max_tokens` stop message names the setting (as Goose's does, [anthropic.rs](https://github.com/aaif-goose/goose/blob/b87aff279222ebf269f228651120043023c749bf/crates/oi-kit-provider-types/src/formats/anthropic.rs#L1386-L1422)) | `crates/agk-anthropic/src/lib.rs`, `crates/agk-anthropic/src/wire.rs`, `crates/agk-oai/src/lib.rs`, `crates/agenkitty/src/supervisor/runtime.rs`, `crates/agk/src/server/agent.rs`, `crates/agenkitty/src/supervisor/session_title.rs` | A current Claude request carries `max_tokens` from the registry; a mock stream silent for 301 s aborts; a first byte at 9 minutes succeeds |
| 3 | Fix the mismatch class: the MCP HTTP timeout follows the per-server value; each registry HTTP request follows `source_timeout`; one summary size, rejected rather than cut; wire `max_steps_per_turn`; one attachment count; one output reserve, derived from the resolved `max_output_tokens` | `crates/agenkitty/src/tools/mcp/transport/http.rs`, `crates/agk/src/server/model_sources.rs`, `crates/agenkitty/src/tools/session/`, `crates/agk/src/server/runtime.rs` | A 90 s HTTP MCP fixture completes under `requestTimeoutMs = 120000` |
| 4 | Build the spill store and the single bounding pass (streaming capture, `max_capture_bytes`, marker, `paged` opt-out, window-relative budget, redaction before writing) | `crates/agk/src/server/loop_core.rs`, `crates/agenkitty/src/tools/artifacts/` | A 50 MB `cat` returns a preview plus an artifact ID whose last line `artifact.read` can retrieve |
| 5 | Convert tools to report raw output: remove the process.run byte and line caps and its 1 MiB buffer; process.spawn's ring becomes the spill file; fs.read and fs.list/search/exists lose their maxima and gain continuation footers; patch caps go; MCP block, structured-content, resource and prompt caps move to the shared pass with a per-tool override; MCP schemas shrink step by step; code.run and session.events/search results | `crates/agenkitty/src/tools/{process,fs,patch,mcp,session}/`, `crates/agk/src/server/code_mode.rs` | No tool clamps silently; every cut carries a marker |
| 6 | Process lifetimes: a foreground wait, then hand-off to a process.spawn handle; the model's `timeout_ms` honoured with no 600 s ceiling; kill grace becomes a setting; processes cleaned up at session end | `crates/agenkitty/src/tools/process/run.rs`, `crates/agenkitty/src/tools/process/handle.rs` | `sleep 900` returns a handle at 2 minutes and reports completion later |
| 7 | Compaction settings: trigger, keep 20K, summary at `"model"`, no 60 s timeout, a limit on consecutive non-converging passes, artifact IDs kept in the verbatim tail | `crates/agk/src/server/overflow.rs`, `crates/agk/src/server/agent.rs`, `crates/agenkitty/src/acp/agent.rs` | Compacting a 900K-token session succeeds and the kept results still name their artifacts |
| 8 | MCP timers split into startup, idle with progress reset, and total; approvals lose the 120 s default and gain unattended denial and `$/cancel_request` | `crates/agenkitty/src/tools/mcp/client.rs`, `crates/agenkitty/src/acp/approvals.rs` | An approval left open for 10 minutes is still answerable; headless runs deny without waiting |
| 9 | User-file display limits: `[tui]` and `[acp]`; separate the redactor's size cut from secret redaction; previews mirror the model-visible text; "open full output" in the TUI | `crates/agk-core/src/redact.rs`, `crates/agenkitty/src/acp/rpc.rs`, `crates/agk-tui/src/transcript.rs` | A cut tool result can be opened in full from the TUI |
| 10 | Move the remaining rows (sessions, memory, attachments, titles, registry, the four skill limits `limits_from_config` does not map, the fixed `provider_web` values) into the registry; move safety rows to `[safety]` with finite-only types where needed; annotate protocol constants with their spec; generate the reference docs and tool descriptions from the registry; switch the ast-grep rule to error | across `crates/` | The lint passes with zero exemptions other than annotated protocol constants |

## Conclusion

The owner's rule and the harnesses' practice agree more than they first appear to, once "uncapped" is read as "uncapped work under bounded liveness". No harness examined literally removes all limits. The harnesses that drew the fewest complaints are not the ones with the most settings either: Cline went the other way and removed settings. They are the ones whose defaults stop being dangerous when the numbers grow: commands move to the background instead of dying, output spills instead of vanishing, budgets follow the model's window, and timers measure silence rather than duration. That is the agk opportunity. A typed registry makes 338 settings cheap to carry. The bigger gain for users comes from the redesigns in steps 2, 4 and 6, because no setting would stop a 4,096-token reply cap or a kill at 600 s from losing work.

A second implication is that each layer of agk owns one of four kinds of limit. Providers and models supply the limits agk cannot choose: output maximums, context windows, and protocol name rules. Liveness timers protect agk from dead peers. Memory and disk bounds protect agk from runaway output. Everything else belongs to the user and defaults to unlimited. Keeping these four kinds distinct in the registry's `kind` field, and enforcing the split with a lint, is what will stop a hidden 60-second timer from creeping back in after the migration ends.
