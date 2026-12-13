# agk max-performance proposal

Performance here means **tasks finished correctly per minute, at a sane token cost**. Three things decide it:

1. **Never lose work.** Cut-off replies, killed commands and discarded output all force the model to redo steps.
2. **Never block the loop.** Waiting on one call at a time, or on a long command, adds wall time and model round trips.
3. **Keep the context lean and cached.** Every token in context is re-sent on every step; cached tokens are fast and cheap, a long context is slow and makes the model worse.

The numbers come from **the model's own limits**, not from constants: the same settings give a 200K model and a 1M model each the sizes that suit it. A setting is a share of a model limit, and a fixed number is only a fallback for a model nobody has described.

This builds on the research report (`reports/Agent harness limit settings.md`). Max performance does **not** mean "everything unlimited": tool output in context, retries and dead-connection timers stay bounded, because unbounded there makes turns slower or hang.

## What costs agk performance today

Each item was checked in the source on 2026-12-12.

| # | Today | Effect | Where |
|---|---|---|---|
| 1 | Claude replies stop at 4,096 tokens | Long edits and tool calls are cut off; extra turns to continue | `crates/agk-anthropic/src/lib.rs:64` |
| 2 | Tool calls in one step run one at a time | Five file reads take five times as long | `crates/agk/src/server/loop_core.rs:340` |
| 3 | `fs.read` returns 80 lines by default, 200 at most | A 2,000-line file takes 10+ calls, each a full model round trip | `crates/agenkitty/src/tools/fs/read.rs:14-15` |
| 4 | `fs.search` returns 20 results (max 100); `fs.list` 80 entries (max 300) | More round trips to find things | `fs/search.rs:24-25`, `fs/list.rs:16-17` |
| 5 | `process.run` kills a command at 30 s by default, 600 s at most | Builds and test runs die; the work and its output are lost | `crates/agenkitty/src/tools/process/run.rs:25-26` |
| 6 | Command output cut to 64 KB / 400 lines from the first 1 MiB, the rest discarded | The model re-runs commands with `grep` to recover what was cut | `process/run.rs:27-30` |
| 7 | Compaction keeps 2,048 recent tokens and writes a 4,096-token summary | The model loses its working state and re-reads files after compaction | `crates/agk/src/server/agent.rs:645`, `:731` |
| 8 | `code.run` runs at most 4 nested calls at once | Slower code-mode fan-out | `loop_core.rs:597` |
| 9 | Old tool output is never cleared | The context fills faster, so compaction comes sooner | — |

Already good, keep it: Anthropic prompt caching is on by default with a 5-minute lifetime (`crates/agk-anthropic/src/lib.rs:84`).

## Model limits decide the numbers

The limits come from **Models.dev**, not from each provider's own model list. The provider's list only says which models your key can use. Models.dev describes every provider in one schema; providers' own lists don't. An OpenAI-compatible `/models` reply has no limits at all, and Qwen's has no context sizes.

What Models.dev gives, checked against `https://models.dev/api.json` on 2026-12-12 (330 providers, 10,085 models, 6.9 MB):
- **Limits:** `limit.context` and `limit.output` for every model, and `limit.input` for 2,053 of them.
- **Modalities and reasoning:** `modalities.input` (image, pdf, audio), `reasoning`, `reasoning_options` (budget, effort levels, on/off), `tool_call` and `structured_output`.
- **Prices:** `cost.input`, `output`, `cache_read` and `cache_write`, and long-context prices in `context_over_200k` (870 models) or `tiers` (1,067).

agk already stores most of these in `ModelInfo` (`crates/agk/src/server/model.rs:13-37`). Today it ranks Models.dev **below** the provider's own list and uses it only to fill gaps (`crates/agk/src/server/model_sources.rs:389`), which is backwards for limits.

### One Models.dev cache, refreshed optimistically

- **One file for the whole catalog.** `~/.cache/agk/models.dev/api.json`, with its ETag beside it, is shared by every provider and every agk process. It replaces today's per-provider copies: `~/.cache/agk/models` currently holds 46 files, each with its own filtered slice of the catalog.
- **Startup never waits on the network.** agk reads the cached file and starts at once. Today it can block up to 2 seconds (`crates/agenkitty/src/args/model_catalogue.rs:297`).
- **Refresh in the background, every launch.** It sends a conditional request with `If-None-Match`. Models.dev sends `cache-control: max-age=0, must-revalidate` and an ETag. An unchanged catalog answers `304` with no body (0.7 s in a test); a changed one downloads 6.9 MB (about 2 s). The new file is written to a temp file and renamed into place, and the running session switches to the new data live.
- **Refresh while running too:** hourly by default (a setting), and at once when you pick a model the cache doesn't know.
- **One refresh at a time across processes**, through a lock file beside the cache; the others just read.
- **No short timeout on the download.** Today each request gets 5 s, even for the 6.9 MB file (`crates/agk/src/server/model_registry.rs:18`). Like any other connection it stops only after 5 minutes of silence, and a failed refresh simply keeps the old file.
- **First run, before any cache exists:** agk starts with unknown limits, which means the defaults in the table below, and switches to the real ones when the download lands a few seconds later.
- **A model Models.dev doesn't list** uses your `[models.override."<id>"]` values. Otherwise its limits stay unknown and the fallbacks below apply. Falling back to the provider's own numbers instead could be an opt-in setting, off by default.

**Effective window** below means the smaller of the context window and the first long-context price tier, when the price data has one. Past that boundary the provider charges more, and the request is slower, so it is the provider's own signal of where "long context" starts.

| What | Derived from (Models.dev) | When Models.dev doesn't list the model |
|---|---|---|
| Reply length (`max_tokens`) | `limit.output` | For OpenAI-compatible providers the field is left out; for Anthropic only, 32,000 |
| Thinking | `reasoning_options`: models with effort levels get an effort level, budget models a share of `limit.output`, always below `max_tokens` | No thinking settings sent |
| Inline tool output per result | 10% of the effective window, never more than the room left | 10% of `models.unknown_context_window` (a setting, 128K by default; opencode assumes 200K) |
| Room left before a request | `limit.input` (or `limit.context`) minus the current input minus the reply reserve | As above |
| Compaction trigger | 90% of `limit.context` | Compact when the provider reports the prompt is too long, then retry |
| Tokens kept verbatim after compaction | 10% of the effective window | — |
| Old tool output: clearing threshold and batch size | 50% of the effective window; batches of at least 10% of it | — |
| Compaction summary length | `limit.output` | As for reply length |
| Images and PDFs in attachments and reads | `modalities.input`: send them only to models that accept them | Text only |
| `web.search` offered | Models.dev has no web-search field, so: offered, and disabled for the session after the provider rejects it | Same |
| Cache lifetime | Models.dev lists one cache-write price, not the 5-minute and 1-hour split, so this stays a setting | 5 minutes |
| Retry pacing and parallel calls | The provider's rate-limit headers on each reply (`anthropic-ratelimit-*`, `x-ratelimit-*`, `retry-after`) | 4 retries with backoff |

Three additions make this complete:
- **An input limit.** Some models accept less input than their context window. Read Models.dev's `limit.input` into a new `max_input` field in `ModelInfo`, and use it in the effective window; opencode sizes against `min(limit.input, limit.context)`.
- **Long-context prices.** agk reads only Models.dev's base price today. Also read `context_over_200k` and `tiers`, which give the effective window its price boundary.
- **Rate limits.** They change from request to request, so they come from response headers at run time, not from any catalog. Keep the last values per account so parallel calls and retries slow down before the provider says 429.

What stays a user choice is the share, not the size: "10% of the window per result" is a setting, and so is a fixed cap for someone who wants one.

## The proposal, in order of payoff

### 0. Measure first

Add cache-hit rate and per-turn wall time to the Usage panel and trace. Build a small fixed benchmark: about 10 tasks in scratch copies of real repos, recording success, wall time, steps, and input, output and cached tokens. Run it before and after each change below. Without this, "max performance" is a guess. Manus calls the KV-cache hit rate "the single most important metric for a production-stage AI agent".

### 1. Replies at the model's maximum

Send `max_tokens` from Models.dev's `limit.output` (128K on current Claude models). Unused output tokens cost nothing, and agk already streams. Only for an Anthropic model Models.dev doesn't list, and with no override, send 32,000, as Claude Code and opencode do. Thinking follows the model's `thinking_style` and `effort_levels` instead of agk's fixed table of budgets (1,024 to 24,576), and stays below `max_tokens`. When a reply still hits the limit, say which setting to raise.

### 2. Run read-only tool calls in parallel

When one step asks for several calls, run the read-only ones that need no approval at the same time: `fs.read`, `fs.list`, `fs.search`, `fs.exists`, `fs.stat`, `web.search` and the session readers. Calls that write or need approval keep their order. Results go back in the order the model asked for them.

MCP tools run in parallel only when the user marks the server as safe for it, like Codex's per-server `supports_parallel_tool_calls`. A server's own `readOnlyHint` is untrusted. Raise `code.run`'s nested-call limit of 4 the same way.

### 3. A generous first chunk, with the rest saved

Each tool result gets an inline budget of **10% of the model's effective window**, and never more than the room left. That is 20K tokens on a 200K model, 20K on a 1M model priced higher past 200K, and 100K on a 1M model with one flat price. For comparison, Claude Code caps reads and MCP results at 25,000 tokens and Codex at 10,000.

- **Head and tail:** output over the budget keeps head and tail, biased to the tail (20/80) when the command failed, because errors come last.
- **Nothing is lost:** the full output is saved to the session artifact store, with a marker the model can follow: `[kept lines 1–600 and 9,401–10,000 of 10,000; full output in art_7f3c, read with artifact.read]`.

Why generous: agents almost never ask for a second page, so what is not in the first chunk is effectively lost. Why not unlimited: every inline token is re-sent on every later step.

### 4. Fewer round trips for reading and searching

- **Reads:** `fs.read` returns the whole file when it fits the inline budget. Otherwise it returns a page as large as the budget, ending with "continue at line N". No 200-line maximum.
- **Searches and listings:** `fs.search` defaults to 100 results and `fs.list` to 500 entries, with no maximum. The model can ask for more, and the spill file handles size.

### 5. Commands are never killed for running long

`process.run` waits in the foreground for **2 minutes**. Then it hands the command to a background handle (the existing `process.spawn` machinery) and returns `still running as h_12; read it with process.read`. There is no total timeout; a command ends when it finishes, when the model stops it, or when you press Esc. Output streams to a spill file instead of a memory buffer. Claude Code and opencode both moved to this after users lost dev servers and long builds.

### 6. Fail fast on dead connections, never on slow work

Provider requests get 15 s to connect, 10 minutes to the first byte and 5 minutes of stream silence, with no limit on total time. Retries: 4, honouring `retry-after`. Pacing follows the provider's rate-limit headers: when the remaining tokens or requests run low, agk spaces out parallel calls and retries before the provider has to refuse them.

A dead request then fails in minutes instead of hanging, and a slow but healthy reply is never cut off. Anthropic's SDK, Codex and Claude Code all use the 5-minute silence timer. The same split fixes the MCP HTTP 60-second cutoff: MCP calls get a 5-minute no-progress timer that resets on progress notifications.

### 7. A lean context that keeps the cache warm

- **Clear old tool output in batches.** Once the context passes **50% of the effective window**, replace tool results older than the last 5 tool-using steps with their marker and artifact ID, in batches of at least 10% of the effective window. Each clear rewrites the cached prefix, so it should be worth it; this is the idea behind Anthropic's `clear_at_least`. A JetBrains study found that hiding old tool outputs matched LLM summarization at about half the cost.
- **Compact without stalling.** Prepare the summary in the background from about 80% so the turn doesn't stop at the 90% trigger (opencode does this). Keep **10% of the effective window** verbatim (20K on a 200K model) instead of 2,048 tokens. Give the summary the model's full output limit, and keep artifact IDs in the kept tail.
- **Keep the prompt prefix stable.** Don't change the system prompt or tool list mid-session, so the cache keeps hitting.

## Settings for this profile

These are the defaults; each is still a setting.

| Key | Max-performance default | Today |
|---|---|---|
| `provider.max_output_tokens` | `"model"`: `max_output` (128K on current Claude) | 4,096 |
| `provider.thinking` | `"model"`: from Models.dev `reasoning_options` | fixed budgets, 1,024–24,576 |
| `provider.connect_timeout_ms` / `first_byte_timeout_ms` / `stream_idle_timeout_ms` / `total_timeout_ms` | 15_000 / 600_000 / 300_000 / `"unlimited"` | 120 s total, non-streaming |
| `provider.max_retries` | 4, paced by the provider's rate-limit headers | 2 |
| `tools.parallel_calls` | `"unlimited"` (read-only, no approval) | 1 |
| `tools.output.max_inline_percent` / `max_inline_tokens` | 10 (of the effective window) / `"unlimited"` | 64 KB stdout, 8 KiB per MCP block |
| `tools.output.failure_tail_percent` | 80 | 200 head + 200 tail lines |
| `tools.fs.read_max_lines` | `"unlimited"` (page = inline budget) | 80 default, 200 max |
| `tools.fs.search_default_results` / `list_default_entries` | 100 / 500 | 20 / 80 |
| `tools.process.foreground_wait_ms` / `timeout_ms` | 120_000 / `"unlimited"` | kill at 30 s, 600 s max |
| `tools.code_mode.parallel_calls` | `"unlimited"` | 4 |
| `mcp.idle_timeout_ms` / `tool_timeout_ms` | 300_000 / 43_200_000 (12 h) | 60 s on HTTP |
| `context.clear_tool_results_at_percent` / `keep_recent_tool_steps` / `clear_at_least_percent` | 50 / 5 / 10 (all of the effective window) | never |
| `compaction.trigger_percent` / `prepare_at_percent` / `keep_recent_percent` / `summary_max_output_tokens` | 90 / 80 / 10 / `"model"` | 90 / — / 2,048 tokens / 4,096 |
| `provider.prompt_cache_ttl` | `"5m"`; `"1h"` for people who often leave approvals waiting | 5 min |
| `context.effective_window` | `"model"`: the smaller of `limit.context`, `limit.input` and the first long-context price tier | — |
| `models.refresh_interval_ms` | 3_600_000, plus a conditional refresh at every launch | 6 h; up to 2 s wait at startup |
| `models.fallback_to_provider_limits` | `false` | provider list ranks first |

## Order of work

| Step | Change | Size | Expected gain |
|---|---|---|---|
| 0 | Benchmark, cache-hit rate, per-turn timing | small | makes every later gain measurable |
| 1 | One Models.dev cache with optimistic refresh; Models.dev ranked first for limits; read `limit.input` and long-context prices | medium | startup never waits; one source of limits for every provider |
| 1b | Replies and thinking from Models.dev limits | small | no cut-off edits or tool calls |
| 2 | Parallel read-only calls | medium | multi-read steps drop to the time of the slowest call |
| 3 | Connection timers and retries | medium | no hung turns; no slow replies cut off |
| 4 | Spill store, inline budget, bigger reads and searches | large | far fewer round trips; nothing lost to cuts |
| 5 | Background commands | medium | builds and tests no longer die at 30 s |
| 6 | Tool-result clearing and background compaction | large | longer sessions before compaction; no stall at 90% |

Steps 1 to 3 need the limits list (step 1 of the research report's plan) only for the setting names; their logic can land first.

## Judgement calls to check with the benchmark

- **Thresholds:** the 10% shares, the 50% clearing threshold and "last 5 steps" are reasoned from other tools' defaults, not measured on agk.
- **Effective window:** using the first long-context price tier as the size reference is a judgement call. It keeps per-result output at 20K on 1M models priced that way; a 1M model with one flat price gets up to 100K per result, which the benchmark should confirm is not too slow.
- **Read-only tools:** parallel calls must stay limited to tools agk itself knows are read-only. Parallel MCP calls are opt-in per server.
- **Cache cost:** a bigger first chunk costs cache writes once and cheap cache reads after that. If the benchmark shows cache-hit rates below about 80%, the inline budget should come down.
