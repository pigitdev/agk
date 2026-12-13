# agk current state: hard-coded limits and configuration architecture (as of 2026-12-12)

Sources are the repo itself. Every citation is a repo-relative `file:line`. The starting point was the 338-row inventory at `/tmp/claude-1000/s/712735385771/scratchpad/limits-inventory.md`, which covers non-test code under `crates/` except `crates/agenkitty/src/tools/provider_web.rs`. About 45 of its entries were checked against the source and all matched. Category counts below come from my own regrouping of the inventory rows. They are approximate, and a few rows fit more than one category. Inventory totals by kind are 202 product, 64 safety, 58 timing and 14 protocol. 297 rows are not configurable, 30 partly and 11 by the user.

## Q1. The hard-coded limits, grouped into the categories a settings system would need

### Takeaway
agk has about 340 fixed limits. Only the skill budgets (`[skills]`), the MCP per-server timeouts (`mcp.json`), and since today the web-tool budgets (`[web]`) can be set by a user. The limits users are most likely to hit share two traits: they are fixed, and they cut silently or return a clamped value. These are the process.run output caps and its 10-minute maximum, fs.read's 200 lines, the MCP result caps, code.run's 20 s, Anthropic's 4096-token reply cap, and the 4 KiB ACP preview.

### Cited Findings

**A. Provider requests and the agent loop (about 21 rows)**
- `crates/agk-anthropic/src/lib.rs:64` sets `DEFAULT_MAX_TOKENS = 4096`. The wire layer applies it when the request has no `max_tokens`, adds the thinking room, then clamps to the model's `max_output` from the registry (`crates/agk-anthropic/src/wire.rs:402-413`). agenkitty's `AgentConfig` never sets `max_tokens`: the builder calls are model, system, tools, code_mode_tools, thinking, the step limit and provider_option (`crates/agenkitty/src/supervisor/runtime.rs:665-686`). So 4096 plus the thinking budget is the real reply cap for Anthropic. When hit, the reply stops with `FinishReason::Length` (`crates/agk-anthropic/src/wire.rs:982`). The builder `with_default_max_tokens()` exists (`crates/agk-anthropic/src/lib.rs:183-184`) but is not exposed.
- OpenAI-compatible providers send `max_tokens` or `max_completion_tokens` only when the request sets one (`crates/agk-oai/src/wire.rs:76,180-182`). Without it, the provider's own default applies.
- Non-streaming request timeout is 120 s for Anthropic (`crates/agk-anthropic/src/lib.rs:67`; streams are uncapped) and for OpenAI-compatible providers (`crates/agk-oai/src/lib.rs:63`; for streams it covers the wait for headers). Both allow 2 retries on 429, 5xx and network errors (`crates/agk-anthropic/src/lib.rs:70`, `crates/agk-oai/src/lib.rs:66`). Builders `with_request_timeout()` and `with_max_retries()` exist, but agenkitty does not expose them (inventory).
- Connect timeout is 15 s (`crates/agk-anthropic/src/lib.rs:151`, `crates/agk-oai/src/lib.rs:160`). The longest `Retry-After` honoured is 30 s, and backoff is 250 ms × 2^min(attempt,5) (`crates/agk-anthropic/src/lib.rs:753,755`; `crates/agk-oai/src/lib.rs:605,607`).
- Thinking budget tokens per level are 1024/4096/8192/16384/24576 for Anthropic (`crates/agk-anthropic/src/wire.rs:128-132`) and 24576/8192/1024 for Gemini and OpenRouter (`crates/agk-oai/src/wire.rs:55-57`). The level can be chosen; the amounts are fixed.
- Steps per turn: `AgentConfig` defaults to 8 (`crates/agk/src/server/runtime.rs:254`), and `[agent] max_steps_per_turn` defaults to 8 (`crates/agenkitty-core/src/config.rs:39-40,163-165`). The CLI passes `max_steps_per_turn: 0` (`crates/agenkitty/src/args.rs:873`), which maps to `without_step_limit()` (`crates/agenkitty/src/supervisor/runtime.rs:676-677`). In practice, agk turns have no step limit (see Q2).

**B. Tool output into the model's context (about 61 rows, plus 6 fixed and 3 configurable in provider_web.rs)**
- process.run (`crates/agenkitty/src/tools/process/run.rs:27-31`):
  - stdout is capped at 64 000 bytes and stderr at 32 000 bytes, at most 400 lines per stream.
  - Both are cut head 200 / tail 200 with a `…(truncated)…` marker (`crates/agenkitty/src/tools/process/common.rs:407-450`).
  - Only the first 1 MiB per stream is buffered (`CAPTURE_HARD_CAP_BYTES`, run.rs:30), so the "tail" shown is the tail of the first 1 MiB. `finish_stream` sets `truncated` (run.rs:384-395).
  - An 8 KiB real-tail ring supplies `failure_tail`: the last 3 non-empty lines, each at most 480 bytes (inventory run.rs:31,452).
  - No argument overrides any of these. The `DEFAULT_` prefix in the names is misleading.
  - The output struct carries `truncated`, `omitted_bytes` and `omitted_lines` (`crates/agenkitty/src/tools/process/common.rs:416-421`).
- process.spawn, process.read and process.kill: a 256 KiB ring per stream evicts the oldest bytes. Each read returns at most 64 000 bytes and 400 lines (`crates/agenkitty/src/tools/process/handle.rs:31-33`, inventory).
- fs.read defaults to 80 lines, allows at most 200, and scans only the first 1 MiB. Lines past 1 MiB cannot be read at any `start_line` (`crates/agenkitty/src/tools/fs/read.rs:14-16`). `max_lines` is clamped silently (read.rs:40).
- fs.list defaults to 80 entries, maximum 300 (`crates/agenkitty/src/tools/fs/list.rs:16-17,41`). fs.search defaults to 20 hits, maximum 100 (`crates/agenkitty/src/tools/fs/search.rs:24-25`). fs.exists accepts at most 100 paths (`crates/agenkitty/src/tools/fs/exists.rs:12`). None of these page.
- MCP tool results:
  - Each text block is cut at 8 KiB. `structuredContent` over 16 KiB is dropped and replaced with an elided marker. At most 64 blocks are returned (`crates/agenkitty/src/tools/mcp/adapter.rs:48-53`).
  - Resources: 64 KiB of text each and at most 32 contents. Prompts: 16 KiB per message and at most 64 messages (`crates/agenkitty/src/tools/mcp/resources.rs:45-51`).
  - Tool descriptions and server instructions are cut at 16 KiB (`crates/agenkitty/src/tools/mcp/client.rs:64-65`).
  - A schema over 32 KiB is replaced with `{"type":"object"}`, so the model loses the argument schema (`crates/agenkitty/src/tools/mcp/common.rs:272`).
- patch: input over 256 KiB, more than 50 files, or more than 200 hunks is rejected. The diff returned is cut at 16 KiB or 400 lines (`crates/agenkitty/src/tools/patch/operation.rs:21-25`).
- code.run (`crates/agk/src/server/code_mode.rs:18-21`):
  - At most 24 nested calls per cell.
  - Source over 64 KiB is rejected.
  - Nested call arguments are limited to 32 KiB.
  - The cell result and each nested result are limited to 64 KiB, with the message "request fewer results".
  - At most 4 nested calls run at once (`crates/agk/src/server/loop_core.rs:597`).
- session.events and session.search default to 20, allow at most 100, and cap output at 64 KiB (`crates/agenkitty/src/tools/session/events.rs:14-16`, `crates/agenkitty/src/tools/session/search.rs:23-25`).
- artifact.read returns at most 64 KiB per window and pages by offset. artifact.list returns at most 100 (`crates/agenkitty/src/tools/artifacts/common.rs:37,39`).
- Skills: the index is 16 KiB, each entry 1536 B, and the `skill.use` body 64 KiB. All three are configurable in `[skills]` (`crates/agenkitty-core/src/config.rs:149-160`). Still fixed are `SKILL.md` at 1 MiB, resource reads (64 KiB default, 256 KiB maximum) and 512 resources per skill (`crates/agenkitty-skills/src/server/meta.rs:148-154`). `limits_from_config` maps only 3 of the 7 limits (`crates/agenkitty/src/tools/skills/common.rs:255-262`).
- The session catalog in the prompt lists 256 skills or MCP tools, with ids cut at 256 and descriptions at 512 (`crates/agenkitty/src/supervisor/runtime.rs:1119-1144`, inventory).
- provider_web.rs:
  - Fixed: query must be 1–4096 bytes, else a validation error (`crates/agenkitty/src/tools/provider_web.rs:228-230`).
  - Fixed and silently dropped: more than 64 sources, URLs over 4096 bytes, and non-http(s) URLs or URLs carrying credentials (provider_web.rs:308-318). Titles are cut at 256 chars (provider_web.rs:325).
  - Fixed: research interaction id at most 256 bytes, otherwise "invalid research interaction ID" (provider_web.rs:384). At most 16 research jobs per connection, otherwise "research job limit reached for this connection" (provider_web.rs:435-438).
  - Configurable via `[web]`: `max_reply_bytes` fails the call when exceeded (provider_web.rs:147-152). `max_output_tokens` and `max_searches` are mapped per API (provider_web.rs:160-195).
- net.* is a library API that the CLI does not register. Defaults: fetch window 5000 chars (maximum 50 000), download 4 MiB, response 5 MiB (`crates/agenkitty/src/tools/network/fetch.rs:28,30`, `download.rs:86`, `policy.rs:21`).

**C. Tool timeouts (about 15 rows)**
- process.run defaults to 30 s, and the model can pass `timeout_ms`. The value is clamped silently to 1..600 000 ms (`crates/agenkitty/src/tools/process/run.rs:25-26,196-197`). After that the process is killed with a 2 s SIGTERM→SIGKILL grace (run.rs:32), and `timed_out` is set in the output (run.rs:523).
- code.run has 20 s of wall clock per cell (`crates/agk/src/server/code_mode.rs:23`), a 32 MiB QuickJS heap (:22) and a 256 KiB stack (:166).
- MCP init defaults to 30 000 ms and requests to 60 000 ms. Both are per-server settings (`crates/agenkitty/src/tools/mcp/config.rs:131-141,170-177`). The HTTP transport also has fixed values: 10 s connect and 60 s total per POST or DELETE (`crates/agenkitty/src/tools/mcp/transport/http.rs:137,140`). Stdio servers have a 2 s close grace (inventory `transport/stdio.rs:37`).
- process.kill grace is 2 s and the reader flush is 1 s (`crates/agenkitty/src/tools/process/handle.rs:34,711`).
- net.* (library) has 5 s connect and 30 s total. The egress proxy has a 10 s head and 5 s dial (inventory `tools/network/http.rs:36-37`, `proxy.rs:37,39`).

**D. Session, compaction and context accounting (about 15 compaction rows and about 25 session-record rows)**
- Compaction:
  - The ACP compaction request times out after 60 s with "Context compaction timed out" (`crates/agenkitty/src/acp/agent.rs:495`).
  - The summary call uses `max_tokens: Some(4096)` (`crates/agk/src/server/agent.rs:731`).
  - The verbatim recent tail is 2048 tokens (agent.rs:645). Folded user messages are carried as 8000 chars in total and 2000 chars each (agent.rs:604-605).
  - Compaction triggers at 90% of the room (`crates/agk/src/server/overflow.rs:117`), with a 256-token margin (:29) and a chars/4 estimate (inventory :62,:66,:110).
  - The output reserve is 4096 when `max_tokens` is unset (`crates/agk/src/server/runtime.rs:862`), and the compaction check assumes 1024 (runtime.rs:1918).
- Live usage snapshots are at least 2 s apart (`crates/agenkitty/src/supervisor/runtime.rs:1651`). The TUI suggests `/compact` at 80% (`crates/agk-tui/src/app/status_line.rs:440`). The gauge turns amber at 70% and alarm at 90% (`crates/agk-tui/src/ui/gauge.rs:20-21`).
- Session records:
  - The event log keeps 4096 B of assistant text, 2048 B per string of tool arguments and output, and 4096 B of errors (`crates/agenkitty/src/supervisor/runtime.rs:1684,1695,1722`; `crates/agenkitty/src/tools/session/common.rs:744,778`).
  - Notes: title 256, body 16 KiB, reason 1024, tag 64 B, 16 tags. Over-limit input is rejected (`crates/agenkitty/src/tools/session/note.rs:16-20`).
  - Checkpoints: name 256, summary 16 KiB, id 256 (`crates/agenkitty/src/tools/session/checkpoint.rs:19-21`).
  - Summaries: title 256, body 32 KiB, marker 512 (`crates/agenkitty/src/tools/session/summary.rs:19-21`).
- Export (`agk session export`): 1000 events (`crates/agenkitty/src/sessions/host.rs:14`), event message 4096, 2048 per string, note body 4096, summary body 8192 (`host.rs:299-337`). `max_events` exists only in the Rust API (inventory).
- `session/list` returns 50 per page (`crates/agenkitty/src/acp/agent.rs:28`). The usage summary counts the 500 most recent sessions (`crates/agenkitty/src/acp/usage.rs:24`).

**E. Approvals (8 rows)**
- A permission prompt is denied after 120 s with "approval was unavailable" (`crates/agenkitty/src/acp/approvals.rs:97`).
- "Remember this choice" is offered only when every string in the request is at most 1 KiB (approvals.rs:44). Prompt titles are cut at 512 B and each input string at 1 KiB (approvals.rs:120,129).
- Each turn buffers at most 32 pending approvals (`crates/agenkitty/src/acp/agent.rs:1160`). The TTY prompt shows strings up to 512 B (`crates/agenkitty/src/policy/approval.rs:74`).
- The TUI dock shows 16 file diffs and is 4–13 rows tall (`crates/agk-tui/src/app/permission.rs:102,279`).
- None of these can be configured.

**F. Client, TUI display and transport (about 80 rows)**
- ACP frames are limited to 1 MiB in both directions:
  - In agenkitty, a larger frame fails with "ACP request exceeds 1 MiB" (`crates/agenkitty/src/acp/rpc.rs:9,44`).
  - In the TUI, a larger outgoing request fails with "ACP request is too large". A larger incoming frame fails with "Invalid ACP frame" and the session disconnects (`crates/agk-tui/src/acp.rs:13`).
- Tool text in a `tool_call` update is cut at `TEXT_PREVIEW_BYTES = 4096` (`crates/agenkitty/src/acp/rpc.rs:10,243-245`).
- Redaction on the turn:
  - Assistant text events are cut at 4096 and flagged truncated (`crates/agenkitty/src/acp/turn.rs:74`).
  - Every JSON string in tool arguments and output is cut at the `Redactor` default of 2048 (`crates/agk-core/src/redact.rs:81,97`).
- `rawInput` over 64 KiB is replaced (`crates/agenkitty/src/acp/rpc.rs:146-147`). Only the first 8 MCP text blocks are shown (rpc.rs:226).
- TUI open timeout is 30 s, which covers initialize, session/new or session/load, and replay. `/export`, `/rename` and `/fork` reuse the same 30 s (`crates/agk-tui/src/acp.rs:14`, inventory :262).
- TUI transcript: 512 entries and 64 KiB per entry, after which "… Text truncated · /export for full text" is shown (`crates/agk-tui/src/transcript.rs:40-41,1287`).
- TUI draft: 64 KiB, after which input is ignored (`crates/agk-tui/src/composer.rs:18`).
- Shutdown waits 5 s, then another 5 s, after ACP stdin closes (`crates/agenkitty/src/acp/agent.rs:343,345`). The TUI exits after 11 s (`crates/agenkitty/src/args/tui.rs:334`).
- At most 8 session opens can run at once; the 9th fails with "Too many sessions are being opened" (`crates/agenkitty/src/acp/agent.rs:371`).
- The agk wire cuts thought summaries at 16 KiB and file-change text at 8 KiB (`crates/agk/src/server/runtime.rs:464,494`).

**G. Attachments (about 10 rows)**
- agenkitty (`crates/agenkitty/src/attachments.rs:13-18`): files are rejected over 64 KiB each, over 256 KiB in total, or above 16 per prompt. At most 4 images per prompt, with 512 KiB of image bytes in total.
- TUI: 4 images and 8 files per draft (`crates/agk-tui/src/app/attachments.rs:25-26`). The `@` mention scan covers 20 000 files and offers 12 matches (inventory `app/mentions.rs:8-9`).

**H. Memory and notes (9 rows)**
- Memory: title 256, body 8 KiB, reason 1024, 16 tags of 48 B, snippet 320. Search returns 20 by default, at most 50 (`crates/agenkitty/src/tools/memory/common.rs:33-47`).
- The memory body over 8 KiB is cut silently with "…" rather than rejected. That is the opposite of session.note, which rejects (inventory).

**I. Model registry and catalogue (about 18 rows)**
- `SOURCE_TIMEOUT = 5 s` (`crates/agk/src/server/model_registry.rs:18`). Other registry limits: refresh every 6 h (:15), 20 000 models (:16), 8 MiB responses (:17), 2 s miss wait (:19), 600 s miss memory (:20), 32 MiB cache (:21).
- The Models.dev download is capped at 32 MiB (`crates/agk/src/server/model_sources.rs:396`).
- agenkitty timings:
  - Per-source budget 29 s (`crates/agenkitty/src/args/model_catalogue.rs:40`).
  - Background child wait 2 s, `refresh_cache` 30 s, startup wait 2 s, key check 20 s (inventory model_catalogue.rs:298,310,326,415).
  - `agk models` refresh 30 s (inventory `args/models.rs:53`).

**J. Session titles (8 rows)**
- Title generation uses `max_tokens(80)` and a 12 s timeout (`crates/agenkitty/src/supervisor/session_title.rs:97,101`). Titles are 60 chars, and at most 2000 bytes of prompt are sent (:8-9).
- Naming reads 3 prompts (`crates/agenkitty/src/acp/agent.rs:236`). At most 4 title generations run at once, and extra ones are skipped silently (agent.rs:450).

**K. Safety bounds (64 rows of kind safety; these should not be user settings)**
- Redactor JSON depth is 64 (`crates/agk-core/src/redact.rs:21`). API keys are limited to 4096 B (inventory `args/auth.rs:15`).
- MCP HTTP: 8 MiB body, 16 MiB SSE event, 5 redirects, https only (inventory `transport/http.rs:53,62,68,740`).
- SSRF guard: URLs at most 250 chars (inventory `network/ssrf.rs:32`).
- MCP servers: 512 tools per server; the host MCP config file is limited to 256 KiB and 16 servers (`crates/agenkitty/src/tools/mcp/native.rs:59-60,81`).
- MCP observer: 8192 log entries (inventory).
- Secret grants: TTL 15 minutes by default and 60 minutes at most, clamped silently (`crates/agenkitty/src/tools/secrets/runtime.rs:18-19,240-242`).
- Code Mode: 32 MiB heap.
- File changes per call: 64 KiB (`crates/agk/src/server/context.rs:171`).
- TUI parser bounds: highlighting stops at 32 KiB, and math is rendered only up to 4096 B and 128 tokens (inventory).

**L. Protocol-mandated (14 rows)**
- Tool names are at most 64 chars for providers (`crates/agk-core/src/tool_name.rs:20`).
- MCP tool ids and names are at most 128 (inventory `mcp/common.rs:46,286`).
- Skill frontmatter: name 64, description 1024, compatibility 500 (inventory `frontmatter.rs:185-240`).
- Decisions API: 400 questions for OpenAI and 1000 for Gemini (`crates/agk-oai/src/decisions.rs:99-100`).
- Images per request: Seedream 15 and gpt-image-1 10 (inventory).

### Inferences
- The categories that most need user settings are B (tool output into context), C (tool timeouts), A (provider max tokens, timeouts and retries) and D (compaction). They contain the limits users hit during normal work. Today they cut silently or clamp silently: process.run, fs.read and timeout_ms all clamp without error.
- F (client display) contains client-side decisions that could live in a user-level TUI settings file. K and L should stay fixed, or at most be raised by an expert-only setting.
- Several values in different crates should probably come from one setting. Examples: 4096 appears as the ACP preview, the Redactor text cap, the Anthropic default max_tokens and the output reserve. 64 KiB appears as the TUI entry size, code.run results and the composer draft.

### Gaps
- I did not check every row of the inventory. Lines not quoted above as verified come from the inventory as written.
- Category counts are my own approximate grouping, not a machine count.

## Q2. Known mismatches, and others found while checking

### Takeaway
All three known mismatches are confirmed in the source. I found four more:
- `[agent] max_steps_per_turn` is parsed but nothing reads it, and the CLI runs turns with no step limit.
- The TUI allows 8 files per draft where agenkitty allows 16.
- The TUI's "/export for full text" message points to an export that leaves out tool output.
- Memory bodies are cut silently while note bodies are rejected.

### Cited Findings
- **MCP HTTP 60 s vs `request_timeout_ms`:**
  - `REQUEST_TIMEOUT = 60 s` is defined at `crates/agenkitty/src/tools/mcp/transport/http.rs:140`. `pinned_client` sets it as the reqwest total timeout whenever `streaming` is false (http.rs:315-330).
  - POST, which carries JSON-RPC requests including `tools/call`, is sent with `streaming=false` (http.rs:490). So is DELETE (http.rs:621). Only the SSE GET uses `streaming=true` (http.rs:655).
  - The per-server value is declared as `McpServerConfig.request_timeout_ms` (`crates/agenkitty/src/tools/mcp/config.rs:173-177`), defaulting to 60 000 (config.rs:139-141).
  - Users set it as camelCase `requestTimeoutMs` in the `mcpServers` JSON (`crates/agenkitty/src/tools/mcp/loader.rs:124-125`), resolved at loader.rs:159-161.
  - It is enforced by `tokio::time::timeout(self.request_timeout, fut)` (`crates/agenkitty/src/tools/mcp/client.rs:609,830`).
  - Result: lowering it works, but raising it above 60 000 has no effect on HTTP servers because reqwest fails at 60 s first. Stdio servers are unaffected.
  - `init_timeout_ms` is used at client.rs:313,491. For HTTP servers it is also bounded by the same 60 s POST timeout. That is my inference from the shared client and was not tested.
- **Model registry 5 s vs 29 s:**
  - `SOURCE_TIMEOUT = 5 s` (`crates/agk/src/server/model_registry.rs:18`) is two things: the default per-source budget (model_registry.rs:574, `self.sources.source_timeout.unwrap_or(SOURCE_TIMEOUT)`) and the reqwest `.timeout()` on every `ModelDiscoveryHttp` client (`crates/agk/src/server/model_sources.rs:39-43`).
  - agenkitty calls `.source_timeout(Duration::from_secs(29))` (`crates/agenkitty/src/args/model_catalogue.rs:40`). That raises only the outer budget; each HTTP request still fails at 5 s.
  - This includes the 32 MiB Models.dev download, which uses the same `ModelDiscoveryHttp` (`crates/agk/src/server/model_sources.rs:396-406`).
- **Session summary 32 KiB accepted vs 16 KiB stored:**
  - `session.summary` accepts a body of up to `MAX_SUMMARY_BODY_BYTES = 32 * 1024` (`crates/agenkitty/src/tools/session/summary.rs:20`).
  - `redact_summary` stores `redact_text_to_limit(&summary.body, 16 * 1024)` (`crates/agenkitty/src/tools/session/common.rs:824`). The cut is silent.
  - Session export cuts the body again, to 8192 (`crates/agenkitty/src/sessions/host.rs:323-325`).
- **New: `[agent]` and `[workspace]` keys are parsed but unused:**
  - `AgentConfigSection` has id, model, instructions, tools and max_steps_per_turn (`crates/agenkitty-core/src/config.rs:32-41`). Grepping non-test code finds no reader of `config.agent.*` and none of `workspace.root`, `workspace.include` or `workspace.exclude`. Only `workspace.writable_roots`, `sandbox.network`, `skills`, `web` and `policy` are read (`crates/agenkitty/src/tools/registration.rs:217-243`; `crates/agenkitty/src/args.rs:686-690,789`; `crates/agenkitty/src/supervisor/runtime.rs:304-317,395-417,595`).
  - The CLI's `AgentRunOptions` has `max_steps_per_turn: 0` (`crates/agenkitty/src/args.rs:873`), and 0 means `config.without_step_limit()` (`crates/agenkitty/src/supervisor/runtime.rs:676-677`).
  - The inventory lists `[agent] max_steps_per_turn` as configurable, but in the agk binary the setting has no effect.
- **New: attachment counts differ.** The TUI caps a draft at 8 files (`crates/agk-tui/src/app/attachments.rs:26`), while agenkitty accepts 16 per prompt (`crates/agenkitty/src/attachments.rs:15`). Images are 4 in both.
- **New: "/export for full text" does not export tool output.** The TUI truncation line says "… Text truncated · /export for full text" (`crates/agk-tui/src/transcript.rs:1287`). `export_session_markdown` writes only User and Assistant message text and skips other roles (`crates/agenkitty/src/supervisor/runtime.rs:1391-1399`). A cut tool-output entry therefore cannot be recovered through `/export`.
- **New: inconsistent behaviour on over-limit input.** A memory body over 8 KiB is cut silently with "…" (`crates/agenkitty/src/tools/memory/common.rs:35`, inventory). A session.note body over 16 KiB is rejected (`crates/agenkitty/src/tools/session/note.rs:17`, inventory). Session export also shows a note body of only 4096 B, against the 16 KiB stored (inventory host.rs:313).
- **New: two smaller oddities.**
  - Every JSON string on the ACP path is cut at 2048 B (`crates/agk-core/src/redact.rs:97`) before the 4096 B preview applies (`crates/agenkitty/src/acp/turn.rs:74`).
  - process.run's `DEFAULT_MAX_STDOUT_BYTES` and `DEFAULT_MAX_STDERR_BYTES` are named as defaults but no argument overrides them (`crates/agenkitty/src/tools/process/run.rs:27-28`).

### Inferences
- A settings design should treat the MCP HTTP transport timeout as derived from the per-server `request_timeout_ms`, for example the larger of the two. It should not be a second, separate knob.
- Likewise, the registry's HTTP timeout should follow `source_timeout`.
- The unused `[agent]` keys need a decision before new `[agent]`-level limits are added there: either wire them up or remove them. Otherwise users will expect a limit to work when it does not.

### Gaps
- I did not test the MCP timeout behaviour at runtime (the brief was read-only, with no cargo test). It is inferred from the client construction.

## Q3. Configuration architecture today

### Takeaway
There is one project-level TOML file, `<root>/.agenkitty/config.toml`, parsed into `AgenkittyConfig` with `deny_unknown_fields` on each section. It is re-read with `load_project_config` at about six call sites rather than loaded once and passed down. Only the process sandbox, skills, policy and the new `[web]` section reach the code. The user-level folder `~/.config/agk/` holds TUI preferences, accounts and caches, but no limits. MCP servers have their own JSON file. No CLI flag or environment variable sets a numeric limit.

### Cited Findings
- **Project file:**
  - `load_project_config(root)` reads `root/.agenkitty/config.toml`. A missing file gives `AgenkittyConfig::default()`. A read or parse error is fatal and names the path (`crates/agenkitty/src/project/context.rs:21-33`).
  - `AgenkittyConfig` has the sections `agent`, `workspace`, `policy`, `skills`, `sandbox` and `web`, each `#[serde(default)]` (`crates/agenkitty-core/src/config.rs:10-25`).
  - Every section has `deny_unknown_fields` so that "a misspelled policy key must never silently run under the defaults" (config.rs:7-11,31,58,85,96,118,134). Partial tables are filled from `Default` (config.rs:27-29).
  - The crate keeps these sections as wasm-safe serde data with no behaviour (config.rs:131-133).
  - The project's own git-excluded `.agenkitty/config.toml` sets `[workspace] writable_roots` and `[sandbox] network = true`. That shows the file is meant to be per-machine and per-project.
- **Where it is loaded:**
  - `crates/agenkitty/src/args.rs:592`: `agk tools`, for the policy.
  - `args.rs:685`: `doctor`, which reports `config: INVALID` instead of dying.
  - `args.rs:789`: `SessionOptions::prepare`, which passes `.web` to `web_tools::provider_tools`.
  - `crates/agenkitty/src/supervisor/runtime.rs:304`: in-memory runner.
  - `runtime.rs:395`: `build_durable_runner`, which uses `.policy`, `.skills`, and passes the whole config to tool registration.
  - `runtime.rs:595`: `current_policy`, which re-reads the file each time it is called, so policy edits take effect live.
- **How config reaches tools:**
  - `register_project_tools(builder, root, config, …)` (`crates/agenkitty/src/tools/registration.rs:126-161`) passes config only to `command_sandbox` (registration.rs:217-243). That function maps `workspace.writable_roots` (rejecting `~`) and `sandbox.network` into `ProcessToolConfig`.
  - `ProcessToolConfig` (`crates/agenkitty/src/tools/process/registry.rs:21-48`) is the existing declarative per-tool config struct. Its fields are allow_shell, allowed_prefixes, allow_network, extra_writable_roots, use_bubblewrap, egress_proxy, egress_proxy_uds, egress_shim_path and secret_runtime. It has no output or timeout fields.
  - The fs, patch, session, memory and artifact registrations take no config (registration.rs:137-141).
  - Skills flow through `SkillRuntime::from_config(root, &config.skills)` (runtime.rs:315,417) and then `limits_from_config` (`crates/agenkitty/src/tools/skills/common.rs:255-262`).
  - Web flows through `provider_tools(selection, env, model, tools, limits: WebConfigSection, &registry)` (`crates/agenkitty/src/args/web_tools.rs:39-44`) to `self.limits` in provider_web.rs.
- **The `[web]` pattern (newest precedent):**
  - All fields are `Option`; unset means no limit (`crates/agenkitty-core/src/config.rs:93-108`).
  - Errors name the key and the file: "web tool response is over the {limit}-byte limit set in [web] max_reply_bytes" (`crates/agenkitty/src/tools/provider_web.rs:151`), and "set [web] max_output_tokens in .agenkitty/config.toml" (provider_web.rs:213).
  - When unset, the per-model maximum comes from the registry: `registry.resolve(model).await…max_output` (provider_web.rs:200-216).
- **Runner settings:** `SessionSettings { workspace, models, registry, default_effort, thought_summaries, default_profile, overrides }` is attached in `prepare` (`crates/agenkitty/src/args.rs:856-864`). This is a runtime struct and is not read from a file.
- **User-level folder:**
  - `config_directory()` resolves to `AGK_CONFIG_DIR`, else `$XDG_CONFIG_HOME/agk` (absolute paths only), else `$HOME/.config/agk`, or `%APPDATA%\agk` on Windows (`crates/agenkitty/src/args/preferences.rs:9-22`). Writes are atomic through a temp file (preferences.rs:24-33).
  - `theme.json` (`crates/agenkitty/src/args/tui.rs:53`) is read leniently: a parse failure gives the default (preferences.rs:35-39).
  - `status-line.json` (tui.rs:61-63), `model-history.json` (:70-72), `command-history.json` (:73-75).
  - `workspaces/<sha256(workspace)>.json` holds `SavedSettings {model, effort, tool_profile}` (tui.rs:81-84,432-436). `workspaces/<sha>.prompts.json` holds prompt history (tui.rs:86-88).
  - `accounts.toml` (tui.rs:160): parsed in `crates/agenkitty/src/args/accounts_file.rs:16-45` as `[[account]]` with id, name, provider, base_url and an optional model, without `deny_unknown_fields`. A missing file gives an empty list; an unreadable one is an error. Writes take a `.lock` file (accounts_file.rs:48-66). Keys live in the system keyring, not the file (accounts_file.rs:1-3).
  - `newer-model-notices.json` (tui.rs:185-187), `launch-mode` (`crates/agenkitty/src/args/launcher.rs:49`), and `prices.toml` or `prices.json` (`crates/agenkitty/src/args/model_catalogue.rs:159`).
  - The cache directory can be overridden with `AGK_CACHE_DIR` (model_catalogue.rs:183).
  - None of these files carries a numeric limit. The TUI's public `Options` and `AppearancePreferences` carry no limits either (`crates/agk-tui/src/app.rs:63-110`).
- **MCP server config:**
  - The CLI flag `--mcp-config PATH` (unix only; `crates/agenkitty/src/args.rs:179-182`) is loaded by `native::load`. The file must be a regular file of at most 256 KiB with at most 16 servers. Errors are reported without echoing the source text (`crates/agenkitty/src/tools/mcp/native.rs:58-90`).
  - The format is `{"mcpServers": {name: entry}}` (`crates/agenkitty/src/tools/mcp/loader.rs:61-66`). `McpServerEntry` uses camelCase and `deny_unknown_fields`. Its fields are `type`, `command`, `args`, `env`, `cwd`, `url`, `headers`, `capabilities`, `allowedTools`, `defaultMode`, `trusted`, `scope`, `initTimeoutMs` and `requestTimeoutMs` (loader.rs:73-126).
  - `env` and `headers` values are secret-handle ids. The entry maps to `McpServerConfig` (`crates/agenkitty/src/tools/mcp/config.rs:150-178`).
  - `.agenkitty/mcp.json` (`MCP_CONFIG_PATH`, loader.rs:57) is read only by the library API `McpRuntime::from_config_dir` (`crates/agenkitty/src/tools/mcp/runtime.rs:369-373`). Nothing in non-test CLI code calls it.
  - ACP clients' MCP servers must match the host file (`McpServerNotAllowed`, args.rs:190-201,763).
- **CLI flags and environment:**
  - The flags are `--provider`, `--env-file`, `--model`, `--allow-model`, `--no-models-dev`, `--model-prices`, `--tools`, `--tool-profile`/`--permission-mode`, `--effort`, `--thought-summaries`, `--no-code-mode`, `--agent-id`, `--session-root`, `--mcp-config` and `-y` (`crates/agenkitty/src/args.rs:104-240`). None is a numeric limit.
  - Environment variables read in non-test code: `AGK_CONFIG_DIR`, `AGK_CACHE_DIR`, `AGK_MODELS_DEV`, `AGK_MODEL_PRICES`, `AGK_PROCESS_READ_ONLY` (`crates/agenkitty/src/tools/process/auto.rs:14`), provider keys and base URLs, `XDG_*`, `HOME`, `NO_COLOR`, `COLUMNS` (from grepping `env::var`). None sets a limit.
- **Model registry:**
  - `ModelInfo` has `context_window`, `max_output`, `vision`, `pdf_input`, `tools`, `reasoning`, `thinking_style`, `effort_levels`, `web_search` and more (`crates/agk/src/server/model.rs:14-37`).
  - `max_output` is already used to clamp Anthropic `max_tokens` (`crates/agk-anthropic/src/wire.rs:411-413`) and as the web-search fallback (`crates/agenkitty/src/tools/provider_web.rs:200-216`). `context_window` drives the overflow and compaction trigger (`crates/agk/src/server/overflow.rs`).
  - Sources are the provider `/models` endpoints plus Models.dev, which is on by default and can be turned off with `--no-models-dev` or `AGK_MODELS_DEV=0` (args.rs:225-230).
- **Tool arguments that let the model choose a limit per call:**
  - process.run: `timeout_ms` (clamped silently to 600 000) and `memory_mb` as `RLIMIT_AS` (`crates/agenkitty/src/tools/process/run.rs:508-511,196-197`).
  - fs.read: `start_line` and `max_lines`, clamped silently to 200 (`crates/agenkitty/src/tools/fs/read.rs:39-40`).
  - fs.list: `max_entries`, at most 300 (`list.rs:41`). fs.search: `max_results`, at most 100 (`search.rs:245`).
  - session.events and session.search: `limit`, at most 100. Memory search: `limit`, at most 50. artifact.read: `max_bytes` up to 64 KiB plus an offset. artifact.list: `limit` up to 100 (inventory).
  - Secret grants: `ttl_ms`, clamped to 60 minutes (`crates/agenkitty/src/tools/secrets/runtime.rs:240-242`). net.fetch: `max_length` and `start_index` (library).
  - In every case the maximum is a fixed constant.

### Inferences
- A natural place for new project limits is new `AgenkittyConfig` sections in `crates/agenkitty-core/src/config.rs` that follow the `[web]` pattern. Candidates are `[tools.process]`, `[tools.fs]`, `[mcp]`, `[provider]` and `[compaction]`: Option fields, unset meaning the current default, errors that name the key, and model-registry fallbacks.
- To flow into tools, those sections need to be threaded through `register_project_tools` (registration.rs:126) into each `register_*_tools` call, as `command_sandbox` already does for process tools. Alternatively, `ProcessToolConfig`-style structs could be added for the fs, patch, session and MCP families.
- `prepare` already loads config separately for `[web]` (args.rs:789), and provider builders (`anthropic_provider` and `compatible_provider`, args.rs:792-801) are built there. That is where provider max_tokens, timeout and retries could be applied through the existing builder methods.
- Client display limits (TUI transcript, preview, draft) fit a user-level file in `config_directory()`, next to `theme.json`. They should not go in the project file, because they are about the person's terminal, not the repository.
- The policy config is re-read on every `current_policy` call. Limits could use the same live re-read, but tools registered at build time would need restructuring for that.

### Gaps
- I did not find any documentation of config keys in README.md. I did not open the README.
- I did not check whether the ACP agent path (`crates/agenkitty/src/acp/agent.rs:80` `prepare`) sets `max_steps_per_turn` differently. Grep finds no `max_steps` in `acp/agent.rs`.

## Q4. How tool output reaches the model and the TUI, and whether full output is saved

### Takeaway
Each tool cuts its own output before the model sees it. The model-visible result is what goes into the thread transcript on disk, so the full output is never saved. Three more cuts follow. The session event log keeps 2 KiB per string. ACP and JSONL output keep 2 KiB per JSON string and a 4 KiB preview. The TUI keeps 64 KiB per entry and shows a 3-line collapsed preview. `/export` leaves tool output out.

### Cited Findings
- **Step 1, the tool cut:** process.run buffers the first 1 MiB per stream (`crates/agenkitty/src/tools/process/run.rs:30`). It redacts `secret_env` values, then applies `truncate_output(…, 64 000/32 000, 400)` with head and tail and a `…(truncated)…` marker (`run.rs:384-395`, `crates/agenkitty/src/tools/process/common.rs:407-450`). The result JSON flags `truncated`, `omitted_bytes` and `omitted_lines`. MCP, fs, patch and code.run each cut at the caps listed in Q1-B.
- **Step 2, model history on disk:** the durable runner stores history with `JsonlSessionStore` under `session_root/threads` (`crates/agenkitty/src/supervisor/runtime.rs:400-404`). `session_root` defaults to `<project>/.agenkitty/sessions` (`crates/agenkitty/src/args.rs:990-995`). The transcript therefore holds exactly what the model saw, inline.
- **Step 3, session event log:** stored in `session_root/metadata` (runtime.rs:401,405-407). It keeps assistant text at 4096 and tool arguments and output at 2048 per string (`crates/agenkitty/src/supervisor/runtime.rs:1684,1695`). This is what `session.events` and `session.search` read back.
- **Step 4, the wire to clients:**
  - ACP turns use `Redactor::new().text_limit(4096).secret_classifier(looks_like_secret)` (`crates/agenkitty/src/acp/turn.rs:72-76`). JSON strings are cut at the default 2048 (`crates/agk-core/src/redact.rs:97`).
  - Tool text previews are cut at 4096 (`crates/agenkitty/src/acp/rpc.rs:243-245`).
  - `agk run --format stream-jsonl` uses the default `Redactor` with the same 4096/2048 (`crates/agenkitty/src/args.rs:961-963`).
- **Step 5, the TUI:** 64 KiB per entry and 512 entries (`crates/agk-tui/src/transcript.rs:40-41`). A collapsed tool result shows 3 lines; a failed process.run shows its last 3 (inventory `transcript/tool.rs:198`).
- **Step 6, export:** `/export` writes Markdown of User and Assistant text only (`crates/agenkitty/src/supervisor/runtime.rs:1391-1399`). `agk session export` gives 1000 events at 2048 per string (`crates/agenkitty/src/sessions/host.rs:14,303`).
- **Replay on session load:** message text is replayed up to 256 KiB, tool arguments at 2048 per string (inventory `acp/replay.rs:168,195,241`).

### Inferences
- Because the model-visible tool result is the only copy, raising a tool's output cap raises both context use and transcript size. Spilling the full output to disk with a pointer in the result would separate the two (see Q5).
- The 2048 B per-string Redactor cut makes the TUI's 64 KiB entry cap largely irrelevant for tool output. Any user-facing "show more output" setting needs to change the ACP Redactor JSON limit and `TEXT_PREVIEW_BYTES`, not only the TUI cap.

### Gaps
- I did not trace every TUI rendering path for non-process tool results, such as MCP image blocks.

## Q5. Existing on-disk places for large tool outputs

### Takeaway
Two exist. The artifact store under `.agenkitty/sessions/artifacts` is wired up and lets the model page through content with `artifact.read`. agk also has a blob store, `ExternalizingSessionStore` with `FsBlobStore`, built for "large tool outputs go out-of-line", but agenkitty does not use it.

### Cited Findings
- **Session directory layout:** `session_root/{threads, metadata, memory, artifacts}` (`crates/agenkitty/src/supervisor/runtime.rs:400-415`). `.agenkitty/sessions/**` is in the default workspace excludes (`crates/agenkitty-core/src/config.rs:167-174`).
- **Artifact store:**
  - `LocalArtifactStore::open(session_root.join("artifacts"))` with the workspace root attached (runtime.rs:412-415).
  - Artifacts hold up to 4 MiB (`crates/agenkitty/src/tools/artifacts/common.rs:35`) and are read in 64 KiB windows by offset (common.rs:37).
  - At run end, up to 1000 artifacts are linked into the session (`ARTIFACT_LINK_SCAN_LIMIT`, runtime.rs:1643, inventory).
  - The in-memory runner uses `InMemoryArtifactStore` (runtime.rs:310-312).
- **Blob store:**
  - `crates/agk/src/server/session/blob.rs:1-26` documents `ExternalizingSessionStore` wrapping any `SessionStore` together with a content-addressed `FsBlobStore` (SHA-256 keys, so duplicates are stored once).
  - `DEFAULT_BLOB_THRESHOLD = 8 KiB` (blob.rs:172-174), adjustable with `.with_threshold()` (inventory).
  - agenkitty builds `JsonlSessionStore` directly (runtime.rs:404). Grepping `crates/agenkitty/src` finds no `BlobStore` or `Externalizing` use.
- **What is not saved:**
  - Output past the 1 MiB process capture buffer is discarded (run.rs:30).
  - process.spawn output lives only in a 256 KiB in-memory ring (`crates/agenkitty/src/tools/process/handle.rs:31`).

### Inferences
- A "save full output" setting could write the uncut process.run, MCP or fs output to the artifact store and return the artifact id with the truncated result. The model can already page it with `artifact.read`, so no new tool would be needed.
- Separately, `ExternalizingSessionStore` could be used to keep transcripts small if tool caps are raised.
- To capture beyond 1 MiB, `CAPTURE_HARD_CAP_BYTES` would have to stream to a file rather than to memory.

### Gaps
- I did not check whether `LocalArtifactStore` has retention or cleanup rules, or whether artifacts count against any quota beyond the per-artifact 4 MiB.
