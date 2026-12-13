# Limits in LLM agent harnesses: truncation, context budgeting, and provider API rules (as of December 2026)

Research date: 2026-12-12. Sources are official docs and SDK docs unless flagged "[blog/opinion]", "[third-party framework]" or "[community]". Where a page was only partly read, that is noted.

## Q1. Tool output truncation strategy: head vs tail vs head+tail, spill-to-file, pagination, units, window-relative limits

### Takeaway
The settled practice is to cap each tool result once, when it is produced, always tell the model what was cut, and give it a way to fetch the rest. That can be a file path or handle holding the full output, or offset/limit parameters. Head+tail (middle elision) is the common default for unstructured output, and tail matters for build/test logs. Measured evidence shows agents almost never request a second page. A cap therefore effectively decides what the model sees, which argues for generous first chunks and spilling to a file rather than relying on pagination.

### Cited Findings
**Anthropic engineering guidance**
- Anthropic recommends "pagination, range selection, filtering, and/or truncation with sensible default parameter values" for tool responses that could use a lot of context. — [Anthropic: Writing effective tools for agents](https://www.anthropic.com/engineering/writing-tools-for-agents)
- "For Claude Code, we restrict tool responses to 25,000 tokens by default." — [Anthropic: Writing effective tools for agents](https://www.anthropic.com/engineering/writing-tools-for-agents)
- "If you choose to truncate responses, be sure to steer agents with helpful instructions." Truncation messages and error responses "can steer agents towards more token-efficient tool-use behaviors", such as filters and pagination. The same post suggests a `response_format` enum (`concise`/`detailed`); its example detailed response used 206 tokens and the concise one 72. — [Anthropic: Writing effective tools for agents](https://www.anthropic.com/engineering/writing-tools-for-agents)
- Just-in-time retrieval: agents "maintain lightweight identifiers (file paths, stored queries, web links, etc.)" and load data at runtime instead of pre-loading everything. — [Anthropic: Effective context engineering for AI agents](https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents)

**Vercel Academy "Build an AI agent harness: Tool output design"** [tutorial; vendor guidance]
- Per-tool caps in the reference harness:
  - `read`: 500 lines, paginated with `offset` and `limit`.
  - `grep`: first 50 matches, with the message `"... (N total, showing first 50)"`.
  - `bash`: the **last** 5,000 characters (`stdout.slice(-MAX_BASH_CHARS)`), with the message `"... (truncated, showing last 5000 chars)"`. The stated reason is "Most commands the agent will run fail loudly at the end."
  - Units mix lines, matches and characters; tokens are not used. — [Vercel Academy: tool output design](https://vercel.com/academy/build-ai-agent-harness/tool-output-design.md)
- "A tool that silently truncates is worse than no truncation at all, because the model thinks it has the full picture and acts on incomplete data." Caps are "a tax the agent pays in pagination". The numbers "aren't sacred". The lesson suggests a `caps` config, for example about 100 lines for a quick subagent check and about 2,000 for deep analysis, and warns that more knobs mean more ways to set them wrong. — [Vercel Academy: tool output design](https://vercel.com/academy/build-ai-agent-harness/tool-output-design.md)
- Prevention beats cleanup: pruning only runs after an oversized result has already used context. — [Vercel Academy: tool output design](https://vercel.com/academy/build-ai-agent-harness/tool-output-design.md)

**Pydantic AI harness `ToolOutputLimits`** [third-party framework docs]
- Large tool returns are reduced once, at production time, "so the reduced form is what stays in history". Three modes:
  - `Truncate`: head, tail, or head+tail.
  - `Spill`: the full payload is stored and the model gets a handle, a preview and a shape sketch.
  - `Summarize`: an LLM call. — [Pydantic AI: tool output limits](https://pydantic.dev/docs/ai/harness/tool-output-limits/index.md)
- Defaults:
  - With no `bands` set, the default is `Spill(then=Truncate())` at a 10,000-character threshold.
  - `Truncate.strategy` defaults to `head_tail`, which keeps both ends and elides the middle.
  - `keep_tail_lines` reserves the final N lines. With it, head_tail splits the budget 2:3 between the start and the text just before the reserved lines.
  - Units are characters by default; `over_tokens=True` switches to estimated tokens.
  - Limits are absolute, not relative to the context window. — [Pydantic AI: tool output limits](https://pydantic.dev/docs/ai/harness/tool-output-limits/index.md)
- Spill writes to `.pydantic-ai-harness/tool-output/`, which is git-ignored and never pruned by default (`cleanup_after=None`). The model reads slices with `read_tool_result` and searches with `grep_tool_result`. Those query tools are never reduced themselves and cap at 50,000 characters. The Truncate marker ends "; rerun the original tool for the full output". Error payloads are never reduced. — [Pydantic AI: tool output limits](https://pydantic.dev/docs/ai/harness/tool-output-limits/index.md)

**Claude Code defaults (a production harness)**
- `BASH_MAX_OUTPUT_LENGTH`: "Maximum number of characters of bash output that Claude Code reads back into a command's result (default: 30000; maximum: 150000)." — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)
- `CLAUDE_CODE_FILE_READ_MAX_OUTPUT_TOKENS` overrides "the default token limit for file reads, which is 25,000 tokens." — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)
- `MAX_MCP_OUTPUT_TOKENS` defaults to 25000 tokens. A tool can declare `anthropic/maxResultSizeChars` to use a character limit instead. "A successful text result longer than 50,000 characters from a tool without that annotation is saved to a file regardless of this variable." This is spill-to-file in production. — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)
- So Claude Code mixes units: characters for bash, tokens for file reads and MCP, and a character threshold for spilling to a file. — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)

**OpenAI Codex CLI config (a production harness)**
- `tool_output_token_limit`: "a token budget for storing individual tool outputs in history". No default was visible in the part of the page read. — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)
- Per-MCP-tool `output_token_limit`: "Token budget for one MCP tool's output, before the standard 20% serialization allowance." — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)
- Hook `additionalContextLimit` "Defaults to `2500`; `0` passes the full context directly to the model". Above the limit, context is saved to disk. — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)
- `skills.max_context_tokens` defaults to 2% of the model's context window, with explicit values capped at 10000 tokens. This is a window-relative default in a shipping harness. — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)
- [blog/secondary] Codex CLI historically truncated to 256 lines or 10 KiB, whichever is smaller, as head plus tail with the middle dropped (citing GitHub issue #6544). Issue #6426 argued for token-based limits because 25k tokens can exceed 500 lines of dense code. — [codex.danielvaughan.com blog](https://codex.danielvaughan.com/2026/08/30/agents-dont-paginate-first-chunk-selection-tool-responses-codex-cli/)

**Measured evidence: "Agents Don't Paginate"**
- Petrova, Mazniak, State, "Agents Don't Paginate: First-Chunk Selection for LLM Tool Responses", arXiv:2608.26130, v1 submitted 23 June 2026. In "session logs from a public Model Context Protocol middleware", the authors observed **no agent-initiated requests for a second chunk**. — [arXiv:2608.26130](https://arxiv.org/abs/2608.26130)
- On 500 SWE-bench Verified tasks, a parameter-free keyword scorer raised precision-at-1 from 24.2% to 35.0% (+10.8 pp, p = 3.9×10⁻⁸). Downstream accuracy in a single-turn file-localization probe (5 models, 4,800 LLM calls) did not change significantly: per-model deltas were under 3 pp and not consistently signed. The authors conclude that what matters is whether the needed item is in the first chunk at all, not its rank within it. Adding four file-metadata signals lowered p₁ by 4.8 pp (p = 0.001). This is not an end-to-end resolve-rate study. — [arXiv:2608.26130](https://arxiv.org/abs/2608.26130)
- [blog/opinion] A commentator concludes truncation policies should "assume the first chunk is the final chunk" and that raising Codex's `tool_output_token_limit` is "higher-leverage" than reranking. — [codex.danielvaughan.com blog](https://codex.danielvaughan.com/2026/08/30/agents-dont-paginate-first-chunk-selection-tool-responses-codex-cli/)
- Citation caveat: a search-result summary flagged that the arXiv ID prefix (2608 suggests August 2026) looks inconsistent with the stated June 2026 submission date. The fetched abs page gave the title, authors and findings above. Verify the ID before formal citation. — [arXiv:2608.26130](https://arxiv.org/abs/2608.26130)

**Manus** [blog; practitioner experience]
- "we treat the file system as the ultimate context in Manus: unlimited in size, persistent by nature." — [Manus: Context Engineering for AI Agents](https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus)
- Compression should be restorable: "the content of a web page can be dropped from the context as long as the URL is preserved". A document can likewise be dropped while its file path stays available. — [Manus: Context Engineering for AI Agents](https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus)
- Keep errors in context: "Erasing failure removes evidence." — [Manus: Context Engineering for AI Agents](https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus)
- Other figures: the input-to-output ratio is about 100:1; a typical task makes about 50 tool calls. — [Manus: Context Engineering for AI Agents](https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus)

**MCP**
- A tool "MAY return links to Resources" (`resource_link` with a URI). This is the protocol-level spill-to-reference mechanism for large outputs. — [MCP spec 2025-11-25: Tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)

### Inferences
- The empirical result (no second-chunk requests) and the Vercel warning about silent truncation together suggest a design:
  1. Make the first chunk as informative as possible: head+tail for logs and command output, tail-biased for build/test output.
  2. Always state "truncated: N of M bytes/lines shown".
  3. Write the full output to a file and name the path, so recovery uses an ordinary read tool instead of a pagination protocol the model rarely uses.
- "Uncapped" is defensible for tool output **only if** the full output still has a bounded landing place, such as a spill file plus an in-context preview. A literally uncapped in-context tool result is unsafe: one result can exceed the remaining context window, and the provider then rejects the whole request (see Q3).
- Production harnesses mix units (Claude Code: characters for bash, tokens for reads and MCP; Vercel: lines, matches and characters). Bytes or characters are cheap to measure without a tokenizer. Tokens match the real budget but need a per-provider tokenizer or an estimate. A window-relative default (Codex's 2% for skills) scales across 200K to 1M windows without hard-coded numbers.
- Codex's "`0` passes the full context directly to the model" and the Python SDK's "`None` for no limit" are precedents for an explicit "unlimited" sentinel in limit settings.

### Gaps
- No controlled study found that directly compares head vs tail vs head+tail truncation on agent success rates. The Pydantic and Vercel guidance on this is design reasoning, not measurement.
- Codex's current default value for `tool_output_token_limit` was not visible in the part of the config reference that was read.
- OpenAI's own published guidance on tool output size for function calling was not located in this session.

## Q2. Context management: tool-result clearing, pruning, compaction thresholds, reserving output tokens

### Takeaway
Clearing old tool results (observation masking) is the cheapest and safest first step. Anthropic calls it the "lightest touch" form of compaction. A JetBrains study found it matches LLM summarization at about half the cost of an unmanaged agent. Provider-side defaults are absolute token counts, not percentages:
- Anthropic clears tool results at 100,000 input tokens, keeping the last 3 tool uses.
- Anthropic's server-side compaction triggers at 150,000 input tokens, with a minimum of 50,000.

Harnesses such as Claude Code and Codex expose percentage or token-window overrides. Clearing invalidates the prompt cache, so batch clears with a minimum-clear amount.

### Cited Findings
- "One of the safest lightest touch forms of compaction is tool result clearing". Compaction preserves "architectural decisions, unresolved bugs, and implementation details" and discards "redundant tool outputs or messages". After compaction, Claude Code continues with the summary "plus the five most recently accessed files". The post gives no compaction-trigger percentage. — [Anthropic: Effective context engineering](https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents)
- Sub-agents return "a condensed, distilled summary of its work (often 1,000-2,000 tokens)" after using "tens of thousands of tokens or more". — [Anthropic: Effective context engineering](https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents)
- Anthropic context editing, `clear_tool_uses_20250919` (beta header `context-management-2025-06-27`). Defaults:
  - `trigger`: 100,000 input tokens. It can also be set in `tool_uses`.
  - `keep`: 3 tool uses. The oldest are cleared first.
  - `clear_at_least`: none. If the API cannot clear at least this amount, the strategy is not applied.
  - `exclude_tools`: none.
  - `clear_tool_inputs`: false, so tool calls stay visible.
  - Cleared results are replaced with placeholder text. — [Anthropic: Context editing](https://platform.claude.com/docs/en/build-with-claude/context-editing)
- Tool result clearing "Invalidates cached prompt prefixes when content is cleared". Anthropic recommends `clear_at_least` so each clear is worth the cache-write cost. Async tool calls with `status: "running"` are never cleared. — [Anthropic: Context editing](https://platform.claude.com/docs/en/build-with-claude/context-editing)
- `clear_thinking_20251015` defaults to keeping 1 thinking turn when the strategy is listed. Without it, the per-model default applies: Opus 4.5+, Sonnet 4.6+, Haiku 5.5+ and Fable/Mythos keep all prior thinking. — [Anthropic: Context editing](https://platform.claude.com/docs/en/build-with-claude/context-editing)
- Context editing with the memory tool: as context nears the clearing threshold, Claude gets an automatic warning to save important information to memory files. — [Anthropic: Context editing](https://platform.claude.com/docs/en/build-with-claude/context-editing)
- Anthropic server-side compaction at a threshold, `compact_20260112` (beta `compact-2026-01-12`): `trigger` defaults to `{"type":"input_tokens","value":150000}`, and "`value` must be at least 50,000 tokens". Other parameters are `pause_after_compaction` (default false) and `instructions`, which "Completely replaces the default prompt". Compaction usage is reported in `usage.iterations`, not in the top-level token counts. — [Anthropic: Compaction at a token threshold](https://platform.claude.com/docs/en/build-with-claude/compaction-threshold)
- Anthropic now recommends "Use on-demand compaction wherever it is available" (beta `compact-2026-09-04`, top-level `compaction` parameter). It can keep recent turns word for word and run in the background. Compaction "keeps the active context small, because response quality degrades as a conversation grows". — [Anthropic: Compaction overview](https://platform.claude.com/docs/en/build-with-claude/compaction)
- The old SDK client-side `compaction_control` defaulted `context_token_threshold` to 100,000 and is deprecated or removed. API version 2026-10-21 removes it from the TypeScript and Ruby tool runners in favor of server-side compaction. — [Anthropic: Context editing](https://platform.claude.com/docs/en/build-with-claude/context-editing); [Anthropic: Migrating to 2026-10-21](https://platform.claude.com/docs/en/api/migration-2026-10-21)
- OpenAI Responses API has `context_management` entries of type `compaction` with `compact_threshold`: "Token threshold at which compaction should be triggered for this entry." — [openai-python response_create_params.py](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/responses/response_create_params.py)
- Claude Code compaction settings:
  - `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`: "Set the percentage (1-100) of the auto-compact window at which auto-compaction triggers".
  - `CLAUDE_CODE_AUTO_COMPACT_WINDOW`: a token count of 100000 or more.
  - `CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS`: default 200000.
  - `DISABLE_AUTO_COMPACT=1`: turns automatic compaction off.
  - Default percentages were not stated in the part read. — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)
- Codex `model_auto_compact_token_limit`: "Token threshold that triggers automatic history compaction (unset uses model defaults)". — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)
- Vercel Academy pruning uses `pruneMessages` with `toolCalls: "before-last-3-messages"`, run in `prepareStep` before each step. The original user prompt always survives. — [Vercel Academy: pruning old results](https://vercel.com/academy/build-ai-agent-harness/pruning-old-results.md)
- [research paper, from abstract/search summary] JetBrains, "The Complexity Trap" (arXiv:2508.21433, NeurIPS 2025 workshop), studied SWE-agent on SWE-bench Verified across five model configurations. Observation masking (hiding old tool outputs) "halves cost relative to a raw agent while matching, and sometimes slightly exceeding, the solve rate of LLM summarization". A hybrid cut costs a further 7% and 11% relative to masking alone and summarization alone. A secondary source reports that observations are about 84% of an average SWE-agent turn. — [arXiv:2508.21433](https://arxiv.org/abs/2508.21433)
- Manus: "the KV-cache hit rate is the single most important metric for a production-stage AI agent". It cites cached vs uncached input at 0.30 vs 3 USD/MTok, and advises avoiding dynamically adding or removing tools mid-iteration. — [Manus blog](https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus)
- Reserving output: OpenAI's `truncation: auto` notes "the API subtracts the model's maximum output allowance from its input limit, even if you set a lower `max_output_tokens`." — [openai-python response_create_params.py](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/responses/response_create_params.py)
- Anthropic, on Claude 4.5 and newer, accepts requests where input plus `max_tokens` exceeds the window and stops with `model_context_window_exceeded` (details in Q3), so an explicit output reserve is not needed there to avoid a 400. — [Anthropic: Context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows)

### Inferences
- A window-relative compaction trigger (percent of the model's context window, with the window read from the provider's Models API or a registry) avoids hard-coding 100K or 150K. Anthropic's absolute defaults equal 10–15% of a 1M window. That reflects Anthropic positioning compaction as quality management against context rot, not just overflow prevention.
- Clearing should be batched (a `clear_at_least`-style setting) because each clear rewrites the cached prefix.
- Never clearing errors, and keeping paths and URLs when clearing, matches both the Manus and Anthropic guidance.
- "Disable compaction" is a legitimate user setting (Claude Code has `DISABLE_AUTO_COMPACT`). Its consequence is a hard 400 "prompt is too long" once input exceeds the window, so the harness needs a clear error path.

### Gaps
- Claude Code's default auto-compact percentage was not found in the part of the env-var page that was read.
- No primary source states an industry-standard compaction percentage. Figures like 80–95% circulate informally, but no citation was found, so none is reported.

## Q3. Anthropic Messages API: hard facts

### Takeaway
On the Messages API, `max_tokens` is still required in API version 2026-10-21; it is not labeled optional. It can be set as high as the model's maximum output: 128K on every current model, and 300K on the Message Batches API with a beta header. Thinking tokens count against `max_tokens`. On Claude 4.5+, input plus `max_tokens` may exceed the context window without error. Long or high-`max_tokens` requests should stream. The SDKs refuse non-streaming requests expected to exceed about 10 minutes and abort a started stream after 5 minutes without data.

### Cited Findings
- **Is `max_tokens` required?** The API reference lists `max_tokens: number` without the "optional" label used for optional parameters, so it appears to be required:
  - "The maximum number of tokens to generate before stopping. Note that our models may stop *before* reaching this maximum."
  - "A request that uses server tools can call the model more than once, so `usage.output_tokens` can exceed `max_tokens`."
  - "Set to `0` to populate the prompt cache without generating a response."
  - "Different models have different maximum values for this parameter."
  - minimum: 0. — [Anthropic API: Create a Message](https://platform.claude.com/docs/en/api/messages/create)
- The 2026-10-21 API version's Messages breaking changes:
  - `document` blocks in assistant messages are rejected.
  - Citations in user messages are rejected.
  - `temperature`, `top_p` and `top_k` are removed (400 even at default values).
  - No change to `max_tokens` is listed. — [Anthropic: Migrating to 2026-10-21](https://platform.claude.com/docs/en/api/migration-2026-10-21)
- **Per-model maximums:**
  - Fable 5.2, Opus 5.5, Sonnet 5.5, Haiku 5.5, Mythos 5.x, Opus 5/4.8/4.7/4.6, Sonnet 5 and Sonnet 4.6 have a 1M context window and 128K max output.
  - Opus 4.5, Sonnet 4.5/4 and Haiku 4.5 have 200K context. Their max output is 64K, except Opus 4.1/4 at 32K.
  - "Max output" is the synchronous Messages API limit. On Message Batches, Opus 5.5, Opus 5, Sonnet 5.5, Sonnet 5, Haiku 5.5, Opus 4.8/4.7/4.6 and Sonnet 4.6 support up to 300k output tokens with the `output-300k-2026-03-24` beta header. — [Anthropic: Models overview](https://platform.claude.com/docs/en/about-claude/models/overview)
- The Models API returns `max_input_tokens` and `max_tokens` per model, so limits "can be queried programmatically". — [Anthropic: Models overview](https://platform.claude.com/docs/en/about-claude/models/overview)
- **Thinking:**
  - "Thinking tokens are a subset of your `max_tokens` parameter, are billed as output tokens, and count toward rate limits."
  - With adaptive thinking, "Claude determines its thinking allocation dynamically".
  - Manual extended thinking (`budget_tokens`) is deprecated on Opus 4.6 and Sonnet 4.6 and not accepted on later models. — [Anthropic: Context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows); [Anthropic: Models overview](https://platform.claude.com/docs/en/about-claude/models/overview)
  - [harness practice] Claude Code caps `MAX_THINKING_TOKENS` at "one token below the request's max output tokens and never below 1,024". — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)
- **Overflow behavior:**
  - "If the input alone already exceeds the model's context window, the API returns a 400 `invalid_request_error` ('prompt is too long') on every model."
  - "On Claude 4.5 models and newer, if input tokens plus `max_tokens` exceeds the context window size, the API accepts the request. If generation then reaches the context window limit, it stops with `stop_reason: \"model_context_window_exceeded\"`."
  - Earlier models return a validation error unless the `model-context-window-exceeded-2025-08-26` beta header is sent. — [Anthropic: Context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows)
- **Request size:**
  - Messages API: 128 MB. Token Counting: 128 MB. Batch: 256 MB. Files: 500 MB.
  - Exceeding these returns 413 `request_too_large`, sent by Cloudflare before the API servers.
  - A request can include up to 600 images or PDF pages (100 for 200k-context models). — [Anthropic: API errors](https://platform.claude.com/docs/en/api/errors); [Anthropic: Context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows)
- **Long requests and streaming:**
  - "Consider using the streaming Messages API or Message Batches API for long-running requests, especially those over 10 minutes."
  - "Avoid setting a large `max_tokens` value without using the streaming Messages API...: Some networks might drop idle connections after a variable period of time".
  - For direct integrations, "setting a TCP socket keep-alive can reduce the impact of idle connection timeouts".
  - "The Anthropic SDK validates that your non-streaming Messages API requests are not expected to exceed a 10-minute timeout. It also sets a socket option for TCP keep-alive." — [Anthropic: API errors, Long requests](https://platform.claude.com/docs/en/api/errors)
  - The streaming page says the SDK's stream-and-accumulate helper "is especially useful for requests with large `max_tokens` values, where the SDK requires streaming to avoid HTTP timeouts." — [Anthropic: Streaming](https://platform.claude.com/docs/en/build-with-claude/streaming)
- **Python SDK timeouts:**
  - "By default, non-streaming requests time out after 10 minutes."
  - "By default, a stream that has started fails after 5 minutes with no data. To change that limit, pass `timeout` ... (`None` for no limit)."
  - "The SDK raises a `ValueError` if a non-streaming request is expected to take longer than approximately 10 minutes. Passing `stream=True` or overriding the `timeout` option ... disables this error." — [Anthropic Python SDK docs](https://platform.claude.com/docs/en/cli-sdks-libraries/sdks/python)
- **Retries** (all Anthropic SDKs):
  - The SDKs retry "up to two times (three attempts in all)".
  - If the response has an `x-should-retry` header, the SDK follows it. Otherwise it retries "connection errors, timeouts, and the statuses 408, 409, 429, and 500 and above".
  - It waits as long as `retry-after` says, "Otherwise, it uses exponential backoff from 0.5 to 8 seconds."
  - "The SDK doesn't retry an error in a stream."
  - "Without the SDK, follow `x-should-retry` and `retry-after` in your own code and use backoff and a retry limit." — [Anthropic: API errors](https://platform.claude.com/docs/en/api/errors)
- **Error codes:**
  - 529 `overloaded_error` means "The API is temporarily overloaded".
  - A 503 with `overloaded_error` counts as a 5xx.
  - A tier spend-cap 429 "has no `retry-after` header and keeps failing until access resumes ... so limit your retries after a 429".
  - 504/`timeout_error`: "For long-running Messages API requests, use the streaming Messages API." — [Anthropic: API errors](https://platform.claude.com/docs/en/api/errors)
- **Streaming details:**
  - "Event streams might also include any number of `ping` events."
  - Mid-stream errors such as `overloaded_error` arrive as SSE `error` events after HTTP 200.
  - Recovery on Claude 4.6+: capture the partial response, then send a user message containing it with an instruction to continue.
  - "Tool use and thinking blocks cannot be partially recovered." — [Anthropic: Streaming](https://platform.claude.com/docs/en/build-with-claude/streaming)
- Context awareness tags (`<budget:token_budget>`) are injected only for Sonnet 4.5 and Haiku 4.5. Other models can be given explicit "task budgets" (beta). — [Anthropic: Context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows)
- [harness practice] Claude Code's `CLAUDE_CODE_MAX_OUTPUT_TOKENS`: "Defaults and caps vary by model... For a model ID Claude Code can't resolve to a model it knows, the default is 32000 and the cap is 128000." — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)

### Inferences
- For Anthropic, "max output tokens" cannot be literally unset because the field is required. The "uncapped" equivalent is to send the model's own maximum. Take it from the Models API `max_tokens` field or a model registry; do not hard-code it.
- On Claude 4.5+, sending the model maximum is safe even near a full window: overflow ends the turn with `model_context_window_exceeded` instead of a 400. Earlier models need input plus `max_tokens` to fit the window, or the beta header.
- Sending the model maximum (128K) effectively forces streaming: SDKs reject such non-streaming requests, and Anthropic warns about idle connections. agk should always stream to Anthropic, or ensure its HTTP client has TCP keep-alive and no short total timeout.
- A total request timeout is the wrong control for a streaming generation that can legitimately run for many minutes. Anthropic's own SDK uses a 5-minute no-data timeout on started streams, which is an idle timeout.

### Gaps
- The exact formula the SDKs use to estimate non-streaming duration (the threshold behind "approximately 10 minutes") is not in the docs that were read. Recollections of a "max_tokens / 128,000 × 1 hour" estimate are unverified and should not be cited.
- The TypeScript SDK's defaults were not fetched separately. The errors page says the retry behavior is shared across SDKs.

## Q4. OpenAI Responses and Chat Completions: hard facts

### Takeaway
OpenAI output caps are optional. Responses `max_output_tokens` and Chat `max_completion_tokens` both include reasoning tokens. Chat `max_tokens` is deprecated and incompatible with o-series models. The Responses API defaults to `truncation: "disabled"`, which returns a 400 on context overflow. The SDK defaults are a 10-minute timeout and 2 retries. Background mode is OpenAI's mechanism for long requests.

### Cited Findings
- Responses `max_output_tokens`: "An upper bound for the number of tokens that can be generated for a response, including visible output tokens and reasoning tokens." It is optional in the SDK types. The docstring says nothing about the default when it is omitted. — [openai-python response_create_params.py](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/responses/response_create_params.py)
- Responses `truncation`:
  - `disabled` (default): "If the input size will exceed the context window size for a model, the request will fail with a 400 error."
  - `auto`: drops "items from the beginning of the conversation". Trimming "can begin earlier because the API subtracts the model's maximum output allowance from its input limit, even if you set a lower `max_output_tokens`." — [openai-python response_create_params.py](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/responses/response_create_params.py)
- Responses `max_tool_calls`: "The maximum number of total calls to built-in tools that can be processed in a response... Any further attempts to call a tool by the model will be ignored." — [openai-python response_create_params.py](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/responses/response_create_params.py)
- Responses `context_management` supports type `compaction` with `compact_threshold`. `store` "Defaults to true when omitted". — [openai-python response_create_params.py](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/responses/response_create_params.py)
- Chat Completions:
  - `max_completion_tokens`: "An upper bound for the number of tokens that can be generated for a completion, including visible output tokens and reasoning tokens."
  - `max_tokens`: "now deprecated in favor of `max_completion_tokens`, and is not compatible with o-series models." — [openai-python completion_create_params.py](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/chat/completion_create_params.py)
- openai-python SDK:
  - "By default requests time out after 10 minutes."
  - Errors are "automatically retried 2 times by default, with a short exponential backoff". Retried: connection errors, 408, 409, 429 and >=500. "`0` disables retries".
  - "Requests are retried only when their body can be safely resent."
  - Granular timeouts are available via an `httpx2.Timeout`. — [openai-python README](https://raw.githubusercontent.com/openai/openai-python/main/README.md)
- Background mode:
  - "Use background mode to run long-running Responses API requests asynchronously". Poll while `queued`/`in_progress`.
  - A streamed background response can be resumed after a dropped connection "by passing the last event's `sequence_number` as `starting_after`". "You can't stream a response later if it was created without streaming."
  - Cancellation is idempotent. Completion windows `2h` and `8h` exist.
  - A Java example notes the response "can exceed the SDK's default request deadline". — [OpenAI: Background mode](https://developers.openai.com/api/docs/guides/background)
- [harness practice] Codex provider settings:
  - `stream_idle_timeout_ms` default 300000 ("Idle timeout for SSE streams").
  - `request_max_retries` default 4.
  - `stream_max_retries` default 5. — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)

### Inferences
- Omitting `max_output_tokens` / `max_completion_tokens` is allowed. For an "uncapped by default" harness, omission is the natural encoding of "no cap" for OpenAI. With reasoning models, any low cap risks being consumed by reasoning (see the OpenRouter note in Q5).
- `truncation: disabled` (the default) means the harness owns overflow handling. Silent `auto` truncation drops the oldest items, which can include the task statement. That conflicts with "the original user prompt always survives" (Vercel), so keep the default.

### Gaps
- No official OpenAI text found that states the effective output cap when `max_output_tokens` is omitted. It is presumably the model's maximum output, bounded by the context window, but that is unconfirmed.
- Background-mode data-retention duration was not stated in the fetched content.

## Q5. Gemini API and OpenRouter

### Takeaway
Gemini's `maxOutputTokens` is optional and defaults per model to `Model.output_token_limit`. The Interactions API `max_output_tokens` is optional, with no documented default. OpenRouter's `max_tokens` is optional: when it is omitted, OpenRouter passes nothing upstream and the provider's default applies. The maximum is context length minus prompt length, and reasoning shares the budget.

### Cited Findings
- Gemini `generationConfig.maxOutputTokens` (optional): "The maximum number of tokens to include in a response candidate." "The default value varies by model, see the `Model.output_token_limit` attribute of the `Model` returned from the `getModel` function." — [Gemini API reference: generate content](https://aistudio.google.com/api-reference/generate-content) (redirect target of ai.google.dev/api/generate-content)
- Gemini `thinkingConfig.thinkingBudget`: "The number of thoughts tokens that the model should generate." The fetched text did not state how it relates to `maxOutputTokens`. — [Gemini API reference](https://aistudio.google.com/api-reference/generate-content)
- Gemini Interactions API `generation_config.max_output_tokens`: optional integer, "The maximum number of tokens to include in the response." No default was stated (per search summary of the official reference). — [Gemini Interactions API](https://ai.google.dev/api/interactions-api)
- [community] A forum thread reports that this limit caps combined thought and answer tokens, that reaching it ends with `status: "incomplete"`, and that putting `store` or `stream` inside `generation_config` makes the custom limit be ignored. Not official. — [Google AI forum thread](https://discuss.ai.google.dev/t/interactions-api-output-tokens-exceed-max-output-tokens-1500/182722)
- OpenRouter `max_tokens`:
  - "Optional, integer, 1 or above". "The maximum value is the context length minus the prompt length."
  - For omitted parameters, "OpenRouter omits it upstream rather than substituting a hardcoded value, so the provider applies its own default."
  - "For reasoning models, this limit covers reasoning tokens and visible output together on most providers. A small `max_tokens` can be consumed entirely by reasoning, returning `finish_reason: "length"` with empty `content`."
  - `max_completion_tokens` "shares `max_tokens` semantics". — [OpenRouter: API parameters](https://openrouter.ai/docs/api/reference/parameters)

### Inferences
- For Gemini, OpenRouter and OpenAI, "uncapped" can be encoded as omitting the field. Anthropic is the outlier: there the harness must send a number, ideally the model maximum.
- Through OpenRouter, provider defaults vary and some may be low. An "omit" policy can therefore truncate unexpectedly on some upstreams. A setting that says "send the model's registry max" is more predictable than "omit". The model registry (for example Models.dev or OpenRouter's model list) is a source for per-model output limits.

### Gaps
- No official default numeric value for Gemini Interactions API `max_output_tokens`.
- OpenRouter's upstream-specific defaults are not documented in one place.

## Q6. Idle/stream timeouts vs total timeouts

### Takeaway
Every first-party SDK and harness examined uses a long or no total limit for streaming generations, paired with an **idle** (no-data) timeout of about 5 minutes. The reasons: legitimate generations (thinking, 128K outputs) can run far longer than any fixed total, while a stalled connection shows itself as silence. Anthropic sends `ping` events, which keep an idle timer from firing on healthy streams.

### Cited Findings
- Anthropic Python SDK: non-streaming requests time out after 10 minutes. "A stream that has started fails after 5 minutes with no data"; pass `None` for no limit. — [Anthropic Python SDK docs](https://platform.claude.com/docs/en/cli-sdks-libraries/sdks/python)
- Anthropic: "Some networks might drop idle connections after a variable period of time"; TCP keep-alive is recommended. — [Anthropic: API errors](https://platform.claude.com/docs/en/api/errors)
- Anthropic streams "might also include any number of `ping` events". — [Anthropic: Streaming](https://platform.claude.com/docs/en/build-with-claude/streaming)
- Claude Code:
  - `API_TIMEOUT_MS` is the "Time in milliseconds that each API request attempt has to receive its response headers. It doesn't limit how long a streaming response runs after that. The default is 600000, or 10 minutes".
  - `CLAUDE_STREAM_IDLE_TIMEOUT_MS`: "Timeout in milliseconds before the event- and byte-level streaming idle watchdogs close a stalled connection. When you set this variable explicitly, the minimum is `300000` (5 minutes); lower values are silently clamped to absorb extended thinking pauses and proxy buffering, and the byte-level watchdog caps the value at 30 minutes."
  - `API_FORCE_IDLE_TIMEOUT` refers to "the 5-minute body idle timeout that aborts a streaming model response when no bytes arrive".
  - `CLAUDE_STREAM_FIRST_BYTE_TIMEOUT_MS` sets a first-byte deadline. — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)
- Claude Code retries: `CLAUDE_CODE_MAX_RETRIES` defaults to 10. — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)
- Codex: `stream_idle_timeout_ms` default 300000, `stream_max_retries` 5, `request_max_retries` 4. — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)
- OpenAI background streams can be resumed with `starting_after` = last `sequence_number`. — [OpenAI: Background mode](https://developers.openai.com/api/docs/guides/background)

### Inferences
- Recommended layering for agk:
  1. A connect/headers timeout (time to first response headers).
  2. An idle timeout between stream chunks, with a default around 5 minutes and pings counting as activity.
  3. No total wall-clock limit on a streaming generation by default, but user-settable.

  This lets "uncapped total time" be the default without risking hangs, because the idle timeout catches dead connections.
- Claude Code clamps idle timeouts to at least 5 minutes "to absorb extended thinking pauses and proxy buffering". That is evidence that idle timeouts shorter than a few minutes cause false aborts during thinking.

### Gaps
- No provider publishes a maximum gap between `ping` events, so the safe minimum idle timeout is empirical. The 5-minute value is a de-facto convention (Anthropic SDK, Claude Code, Codex), not a provider guarantee.

## Q7. MCP specification: normative limits (current version 2026-07-28; previous 2025-11-25)

### Takeaway
The current MCP spec is **2026-07-28**. It is a "modern", stateless revision with per-request `_meta`, `server/discover`, and no `initialize` handshake; 2025-11-25 and earlier are "legacy". It still says requests SHOULD have timeouts, MAY reset the clock on progress notifications, and SHOULD always enforce a maximum timeout. Tool names SHOULD be 1–128 characters (verified in 2025-11-25). Clients SHOULD implement timeouts for tool calls. No size limits are defined for tool results.

### Cited Findings
- The current spec is based on `schema/2026-07-28/schema.ts`. Tasks (long-running operations with polling and durable handles) are now an **extension** (`io.modelcontextprotocol/tasks`). — [MCP specification (latest)](https://modelcontextprotocol.io/specification/latest)
- 2026-07-28 versioning:
  - "There is no negotiation handshake. Every request carries its protocol version".
  - Servers MUST implement `server/discover`.
  - "Modern" means 2026-07-28 and later; "legacy" means `initialize`-based 2025-11-25 and earlier.
  - Dual-era implementations MAY support both. — [MCP 2026-07-28: Versioning and compatibility](https://modelcontextprotocol.io/specification/2026-07-28/basic/lifecycle)
- Timeouts (2026-07-28, now under basic/patterns/cancellation):
  - "Implementations **SHOULD** establish timeouts for all sent requests, to prevent hung connections and resource exhaustion."
  - On timeout, the sender "SHOULD cancel the request and stop waiting". On Streamable HTTP that means closing the response stream; on stdio, sending `notifications/cancelled`.
  - "SDKs and other middleware **SHOULD** allow these timeouts to be configured on a per-request basis."
  - "Implementations **MAY** choose to reset the timeout clock when receiving a progress notification ... However, implementations **SHOULD** always enforce a maximum timeout, regardless of progress notifications, to limit the impact of a misbehaving client or server." — [MCP 2026-07-28: Cancellation, Timeouts](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation#timeouts)
  - The same text, with a cancellation notification, appears in 2025-11-25. — [MCP 2025-11-25: Lifecycle, Timeouts](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)
- Progress (2026-07-28): servers MAY choose not to send progress notifications, may send them at any frequency, and may omit the total. — [MCP 2026-07-28: Progress](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/progress)
- Tool names (2025-11-25):
  - "Tool names SHOULD be between 1 and 128 characters in length (inclusive)" and "SHOULD be considered case-sensitive".
  - Allowed characters are A-Z, a-z, 0-9, `_`, `-` and `.`, with no spaces or commas.
  - Names SHOULD be unique within a server. — [MCP 2025-11-25: Tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)
- Tool security (2025-11-25): servers MUST "Validate all tool inputs", "Rate limit tool invocations" and "Sanitize tool outputs". Clients SHOULD "Validate tool results before passing to LLM" and "Implement timeouts for tool calls". Tool execution errors (`isError: true`) SHOULD be passed to the model for self-correction. — [MCP 2025-11-25: Tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)
- [harness practice] Claude Code's MCP timeouts:
  - `MCP_TIMEOUT` (startup) defaults to 30000 ms.
  - `MCP_TOOL_TIMEOUT` defaults to "100000000, about 28 hours". HTTP/SSE servers also have a 60 s per-request default.
  - `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT` aborts when the server sends "no response and no progress notification" for 5 minutes (network servers) or 30 minutes (stdio); `0` disables it.
  - `CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS` (default 120000) moves long MCP calls to a background task.

  Together these implement "progress resets an idle clock, plus a maximum timeout". — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)
- [harness practice] Codex: MCP `startup_timeout_sec` default 10 s, `tool_timeout_sec` default 60 s, and `tool_input_schema_max_bytes` default 5,000 bytes (larger schemas are compacted). — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)

### Inferences
- The MCP spec is the clearest normative pressure against "no limit at all" for tool calls: it says SHOULD always enforce a maximum timeout even with progress. That is a SHOULD, not a MUST. A harness can still offer a very large or unlimited maximum as a user choice. A spec-aligned default would be idle-with-progress-reset plus a large maximum, like Claude Code's 28 hours.
- The 128-character tool-name rule is a SHOULD for MCP servers. agk is a client, so it should accept and sanitize names rather than enforce the limit. Provider APIs impose their own name rules, which were not researched here.
- agk should plan for both eras (legacy `initialize` vs modern `server/discover`) if it speaks MCP.

### Gaps
- The tool-name length rule was verified only in the 2025-11-25 text. The 2026-07-28 tools page was not fetched.
- No MCP limit on tool-result size or message size was found in either version.

## Q8. Agent Client Protocol (ACP): limits on message sizes or permission timeouts

### Takeaway
ACP sets no fixed timeout and no message-size limit in what was found. Timeouts are left to implementations. In v2, a party that stops waiting (for example after a timeout) SHOULD send `$/cancel_request`, and a client SHOULD then dismiss the permission prompt and answer `cancelled`.

### Cited Findings
- ACP v2 cancellation:
  - "A sender that stops waiting for a response, for example after a timeout" SHOULD send `$/cancel_request`. Receivers MUST ignore it for an unknown or already-answered request ID, and otherwise "MUST still send a response for the original request".
  - A client that receives `$/cancel_request` for an unanswered permission or elicitation request "SHOULD dismiss the prompt and answer with the `cancelled` outcome or the `cancel` action".
  - On `session/cancel`, "the Agent stops waiting for pending permission requests of the cancelled foreground work" and "MUST cancel each of them with `$/cancel_request`". Clients "MAY answer such a request with the `cancelled` outcome without waiting".
  - The page sets no fixed timeout value. — [ACP v2: Cancellation](https://agentclientprotocol.com/protocol/v2/cancellation.md)
- ACP v1 (per search summary, not fully read): on `session/cancel`, the client must answer pending `session/request_permission` requests with the cancelled outcome. — [ACP v1: Cancellation](https://agentclientprotocol.com/protocol/v1/cancellation.md)
- [third-party implementation, from search summary] The Qwen Code daemon has `permissionResponseTimeoutMs` (default 5 min), resolving with reason `timeout`. The `adk-acp` Rust crate takes a permission timeout as a constructor argument. — [Qwen Code: permission mediation](https://qwenlm.github.io/qwen-code-docs/en/developers/daemon/04-permission-mediation/); [adk-acp permission.rs](https://docs.rs/crate/adk-acp/0.8.4/source/src/server/permission.rs)

### Inferences
- An ACP permission request has no protocol-mandated timeout, so "wait indefinitely for the user" is spec-compliant and a reasonable uncapped default for an interactive approval dock. If a timeout is configured, the agent should cancel via `$/cancel_request` (v2) and treat the result as cancelled or denied, never as allowed.

### Gaps
- The ACP transport page was not checked for message-size limits; none was found in the pages read.

## Q9. Synthesis: which limits can default to "uncapped" and which cannot

### Takeaway
Limits that providers or protocols make mandatory, or that bound data entering the model's context, cannot be truly unset. They can still be derived from model metadata instead of hard-coded. Limits that only bound wall-clock time or retries can default to "none" as long as an idle/no-progress detector remains.

### Cited Findings
- **Cannot be unset: Anthropic `max_tokens`.**
  - It is required. The "uncapped" equivalent is the model maximum: 128K on current models, 64K/32K on older ones, readable from the Models API. — [Anthropic API: Create a Message](https://platform.claude.com/docs/en/api/messages/create); [Anthropic: Models overview](https://platform.claude.com/docs/en/about-claude/models/overview)
  - On Claude 4.5+, input plus `max_tokens` above the window is accepted and ends with `model_context_window_exceeded`. — [Anthropic: Context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows)
- **Can be omitted (provider default applies):**
  - OpenAI `max_output_tokens` / `max_completion_tokens`. — [openai-python types](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/responses/response_create_params.py)
  - Gemini `maxOutputTokens`, which defaults to `Model.output_token_limit`. — [Gemini API reference](https://aistudio.google.com/api-reference/generate-content)
  - OpenRouter `max_tokens`, where the provider default applies. — [OpenRouter parameters](https://openrouter.ai/docs/api/reference/parameters)
- **Cannot be exceeded at all:**
  - The context window. Input over the window gives 400 "prompt is too long" (Anthropic) or a 400 under OpenAI's default `truncation: disabled`. — [Anthropic: Context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows); [openai-python types](https://raw.githubusercontent.com/openai/openai-python/main/src/openai/types/responses/response_create_params.py)
  - The request body size: 128 MB on Anthropic Messages (413), and 600 images/PDF pages per request. — [Anthropic: API errors](https://platform.claude.com/docs/en/api/errors); [Anthropic: Context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows)
- **Effectively required: streaming for high `max_tokens` on Anthropic.** The SDK rejects non-streaming requests expected to exceed about 10 minutes. — [Anthropic Python SDK docs](https://platform.claude.com/docs/en/cli-sdks-libraries/sdks/python)
- **Retries should stay bounded.** Anthropic's guidance is to use "a retry limit". Spend-cap 429s never recover. — [Anthropic: API errors](https://platform.claude.com/docs/en/api/errors)
- **MCP tool calls:** the spec says SHOULD always enforce a maximum timeout. — [MCP 2026-07-28: Cancellation](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation#timeouts)
- **ACP permission waits:** no limit is required. — [ACP v2: Cancellation](https://agentclientprotocol.com/protocol/v2/cancellation.md)
- **Precedents for an explicit "no limit" sentinel:**
  - The Python SDK's stream timeout accepts `None` for no limit. — [Anthropic Python SDK docs](https://platform.claude.com/docs/en/cli-sdks-libraries/sdks/python)
  - Codex's hook `additionalContextLimit`: `0` passes full context. — [Codex config reference](https://learn.chatgpt.com/docs/config-file/config-reference)
  - Claude Code: `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT=0` disables the idle check, and `DISABLE_AUTO_COMPACT` turns compaction off. — [Claude Code env vars](https://code.claude.com/docs/en/env-vars.md)

### Inferences
Proposed classification for the agk settings design. These are inferences from the findings above, not sourced recommendations.

1. **Model output cap.** Default to "model maximum", resolved at runtime from the model registry or the provider Models API.
   - Anthropic: send that number.
   - OpenAI, Gemini, OpenRouter: either omit the field or send the registry maximum. Sending the maximum is more predictable through OpenRouter.
   - Require streaming whenever the cap is large.
2. **Context budget and compaction trigger.** Express as a percentage of the resolved context window, with "off" allowed. When off, surface the provider's 400 overflow error clearly.
3. **Per-tool output size.** The data must land somewhere bounded, so "uncapped" should mean "full output written to a spill file, with a bounded preview in context", not unbounded in-context text.
   - Express the in-context preview as a fraction of the context window, or in bytes, with head+tail elision and an explicit truncation notice.
   - The no-pagination evidence argues for a generous preview.
4. **Stream timeouts.** No total limit by default. Keep a default idle timeout of about 5 minutes (the convention across the Anthropic SDK, Claude Code and Codex), user-settable, including "none".
5. **Tool and MCP call timeouts.** Default to an idle/no-progress timeout plus a large maximum. "None" is allowed as an explicit user choice, but it departs from the MCP SHOULD.
6. **Retries.** Keep a finite default, following `retry-after` and `x-should-retry`. Allow 0. "Unlimited retries" is unsafe given spend-cap 429s.
7. **ACP permission waits.** Unlimited by default. Any configured timeout resolves to cancelled, never allowed.

### Gaps
- Provider tool-name length and character rules (OpenAI, Anthropic, Gemini function-name constraints) were not researched. They can matter when MCP names (up to 128 characters) are forwarded to providers.
- Per-provider rate-limit header formats beyond Anthropic's `retry-after` / `x-should-retry` were not researched.
