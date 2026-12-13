# opencode (anomalyco/opencode, formerly sst/opencode): limits, limit settings, and truncation

Sources read for these notes:

- **Current source.** Shallow clone of `https://github.com/sst/opencode.git`, which redirects to `anomalyco/opencode`. The default branch is `dev`, at commit **`ea5c269094dd28e5269497f21c37d666747f0b41`** (2026-12-12). The newest release tag is `v2.5.1`. Links below use `H` = `https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41`.
- **Older code.** Tag **`v1.19.6`**, commit **`f4e363c8295fa90a03dddc451882fffe8fbce357`** (2026-11-17), the last V1 release. Links use `V1` = `https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357`. Anything marked **[V1 only]** was seen only there.
- **Docs and issues.** The live docs at opencode.ai/docs, whose text matches `services/site/src/docs/content/*.mdx` at HEAD; the published schema at https://opencode.ai/config.json, fetched 2026-12-12; and GitHub issues and PRs.

The big structural fact: **opencode is now "V2"**. The agent lives in `packages/core`, and `packages/opencode` no longer exists at HEAD. The config is snake_case, with `providers`, `agents`, `permissions` and `mcp.servers`. V1 config is still accepted and normalized in memory ([migrate-v1 docs](https://opencode.ai/docs/migrate-v1)). `packages/opencode/src/tool/truncate.ts` exists only in V1. Its V2 equivalent is `packages/core/src/tool-output.ts`.

## Tool output truncation (the generic module, defaults, head/tail, spill file, model message, `tool_output`)

### Takeaway
V2 applies one generic limiter, `ToolOutput.truncate`, to every tool result and tool error after execution. It defaults to 2,000 lines or 50 KiB, whichever comes first, and **keeps only the head**. It saves the full text to `~/.local/share/opencode/tool-output/tool_<id>` and keeps that file for 7 days. It appends the bracketed marker `[showing lines 1-N of T; full output saved to <path>]`.

- **Who opts out.** A tool that reports its own truncation state skips the generic limiter. `read`, `grep`, `glob` and `shell` all do this.
- **How shell differs.** Shell does its own **head+tail** cut, using the same `tool_output` numbers.
- **The only knobs.** `tool_output.max_lines` and `tool_output.max_bytes`, both positive integers. There is no setting that disables truncation or picks the direction.

### Cited Findings
**Module and defaults**
- The module is `packages/core/src/tool-output.ts`. Its constants are `MAX_LINES = 2_000`, `MAX_BYTES = 50 * 1024`, `RETENTION = Duration.days(7)` and `DIRECTORY = "tool-output"` — [H/packages/core/src/tool-output.ts#L13-L16](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L13-L16)
- The spill directory is `path.join(global.data, "tool-output")` ([L71](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L71)). File names are `"tool_" + Identifier.create(...)` ([L18](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L18)).
- `global.data` is `$XDG_DATA_HOME/opencode`, falling back to `~/.local/share/opencode` — [H/packages/util/src/global-roots.ts#L4-L8](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/util/src/global-roots.ts#L4-L8)

**How the cut is made**
- **Skip rule.** The limiter returns a result untouched when `result.metadata?.truncated !== undefined`. Tools that set `truncated` (`true` or `false`) bypass it — [tool-output.ts#L84](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L84)
- **Joining parts.** Text parts are joined with a newline unless the previous part already ends in one ([L86-L95](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L86-L95)). File (image or PDF) parts pass through untouched ([L130-L133](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L130-L133)).
- **No cut needed.** If `lines <= maxLines` and `bytes <= maxBytes`, the result comes back with `metadata.truncated = false` — [L98-L99](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L98-L99)
- **Single head cut.** The limiter cuts once, at `min(afterLines(maxLines), byteBoundary(maxBytes))`, so the head is kept. It does not cut inside a UTF-8 character or a grapheme cluster (it uses `Intl.Segmenter`), and the preview never ends on a newline — [L101-L104](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L101-L104), [L228-L241](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L228-L241)

**What the model sees**
- **Marker text.** The exact marker is `[showing lines 1-${shownLines} of ${totalLines}${lastLineCut ? " (last line cut)" : ""}; full output saved to ${file}]`. If nothing fits, `range` is `0 lines`. If saving fails, the tail becomes `full output could not be saved: <first line of the OS error, e.g. ENOSPC...>` — [L114-L124](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L114-L124)
- **Marker placement.** The marker is pushed as its own text part right after the cut ([L125-L146](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L125-L146)). Metadata becomes `{truncated: true, outputPath: file}` ([L147-L151](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L147-L151)).
- **Binary saves.** `save(bytes, ext)` writes binary payloads that the model cannot take inline, such as MCP binary resources, into the same directory — [L154-L159](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L154-L159)

**Cleanup**
- One sweep runs at startup. After that, an **hourly** sweep runs only while retained files exist, and a write wakes it. The sweep deletes `tool_[0-9a-f]{12}*` files older than 7 days through `FileRetention.cleanup` — [L42-L57](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L42-L57), [L171-L191](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L171-L191)

**Where it is applied**
- The session runner applies it after every tool execution, via `Effect.flatMap(toolOutput.truncate)`. It also applies it to **tool error messages**, with the comment "A failed tool's message reaches the model like its output does, so it gets the same limits" — [H/packages/core/src/session/runner/step.ts#L164-L181](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/runner/step.ts#L164-L181)
- The tool architecture notes say: "Built-ins return complete tool responses... Generic output bounding is applied by the Session runner after execution" — [H/packages/core/src/tool/AGENTS.md](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/AGENTS.md)

**Config keys**
- **Schema.** `tool_output: { max_lines?: PositiveInt, max_bytes?: PositiveInt }` — [H/packages/schema/src/config/tool-output.ts#L6-L9](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/tool-output.ts#L6-L9). It is declared at the top level of the config with the description "Tool output truncation thresholds" ([H/packages/schema/src/config.ts#L87-L89](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config.ts#L87-L89)).
- **Published schema.** It shows `exclusiveMinimum: 0`, with descriptions "Maximum lines of tool output before it is truncated and saved to disk (default: 2000)" and "...bytes... (default: 51200)" — [opencode.ai/config.json](https://opencode.ai/config.json)
- **Runtime wiring.** The config observer reads `Config.latest(entries, "tool_output")` and calls `configure({maxLines, maxBytes})` for whichever fields are set — [H/packages/core/src/config/plugin/observers.ts#L79-L91](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/plugin/observers.ts#L79-L91)
- **Docs.** "Set the maximum number of lines and bytes retained from a tool result", with the example `{"tool_output":{"max_lines":2000,"max_bytes":51200}}` — [opencode.ai/docs/config](https://opencode.ai/docs/config)

**V1 for comparison [V1 only]**
- **Constants and directions.** `packages/opencode/src/tool/truncate.ts` had `MAX_LINES = 2000`, `MAX_BYTES = 50*1024` and `RETENTION = 7 days` ([V1 truncate.ts#L12-L16](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/truncate.ts#L12-L16)). It supported `direction: "head" | "tail"` and cut on whole lines ([L85-L126](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/truncate.ts#L85-L126)).
- **Message format.** The V1 message was `${preview}\n\n...${removed} ${unit} truncated...\n\n${hint}`. The hint was either:
  - "The tool call succeeded but the output was truncated. Full output saved to: ${file}\nUse Grep to search the full content or Read with offset/limit to view specific sections.", or
  - when the agent could use `task`: "...Use the Task tool to have explore agent process this file with Grep and Read (with offset/limit). Do NOT read the full file yourself - delegate to save context."

  Sources: [V1 truncate.ts#L129-L137](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/truncate.ts#L129-L137)
- **Directory and cleanup.** The V1 spill directory was `Global.Path.data/tool-output` ([V1 truncation-dir.ts#L4](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/truncation-dir.ts#L4)). Cleanup ran every hour, starting after a 1-minute delay ([L143-L148](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/truncate.ts#L143-L148)).
- **Opt-out rule.** V1 had the same skip rule: tools that set `metadata.truncated` are left alone ([V1 tool/tool.ts#L131-L142](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/tool.ts#L131-L142)).

**History**
- `tool_output` became configurable in PR #23770, "feat(truncate): allow configuring tool output truncation limits", merged 2026-04-23 — [PR #23770](https://github.com/anomalyco/opencode/pull/23770). It went undocumented until the V2 config docs added it; issue #45232 was closed 2026-10-20 with a link to the new section — [issue #45232](https://github.com/anomalyco/opencode/issues/45232)
- **Open complaint.** "v2: generic tool output truncation drops the tail (skills, MCP results)". It says the model "often continues without reading" the spill file. It was opened 2026-11-08 and is still open — [issue #62718](https://github.com/anomalyco/opencode/issues/62718). The related MCP report "Figma MCP ... output truncated at 50KB" was closed as not planned — [issue #35661](https://github.com/anomalyco/opencode/issues/35661)

### Inferences
- **Whole-object override.** `tool_output` is resolved with `Config.latest`, which takes the whole object from the highest-precedence document that sets it. A project file that sets only `max_bytes` would therefore reset `max_lines` to the default instead of inheriting the global value. Compaction and MCP timeouts, by contrast, merge per field across documents (see below). This is a design detail to copy or avoid deliberately.
- **No way to turn it off.** The schema demands positive integers (`exclusiveMinimum: 0`), and there is no `false` or `null` form. The closest workaround is a very large integer.
- **The opt-out contract is worth copying.** A tool that returns `metadata.truncated` (bool) owns its own paging and is never double-truncated. Everything else gets the generic head cut plus a spill file.

### Gaps
- I did not trace whether the generic truncation also covers subagent results returned to a parent, beyond the runner and codemode paths seen here.
- Issue #69510 claims `tool_output.max_bytes` "does not bound what lands in the transcript" (32,831 chars stored with a 32,768 limit). The maintainer reply attributes most findings to third-party plugins, so this is unverified — [issue #69510](https://github.com/anomalyco/opencode/issues/69510)

## File reads (read tool)

### Takeaway
`read` pages its own output and does not go through the generic limiter. A page holds at most 2,000 lines **and** 50 KiB. `offset` is 1-based and `limit` defaults to, and is capped at, 2,000. Each line is prefixed `N: `, and an `[Output truncated. Continue reading with offset: N]` footer appears when more remains.

- **Oversized lines.** In code, only a single line larger than 50 KiB is cut, to a 2,000-character excerpt. The docs say lines are "shortened after 2,000 characters", which differs from this commit.
- **Media.** Images (PNG, JPEG, GIF, WebP) and PDFs up to 20 MiB are attached. Audio and video are detected too. Any other file containing a NUL byte is rejected as binary.
- **Directories.** The same tool lists directories with the same paging. There is no separate `ls` or `list` tool in V2.

### Cited Findings
**Limits and input**
- **Constants.** `MAX_READ_LINES = 2_000`, `MAX_READ_BYTES = 50 * 1024`, `MAX_MEDIA_INGEST_BYTES = 20 * 1024 * 1024`, `FIRST_CHUNK = 256 * 1024`, `MAX_SCAN_CHUNK = 4 MiB`, `TAIL_LINES = 100`, `EXCERPT_CHARS = 2_000`, and `MEDIA_MIMES` = png, jpeg, gif, webp, pdf — [H/packages/core/src/tool/read-filesystem.ts#L12-L21](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L12-L21)
- **Input schema.** `offset` is "The line or directory entry to start reading from (1-based)". `limit` is "The maximum number of lines or directory entries to read (defaults to and capped at 2000)" — [H/packages/core/src/tool/plugin/read.ts#L19-L27](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L19-L27). In the filesystem layer `offset` is any integer and `limit` is a non-negative integer ([read-filesystem.ts#L68-L71](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L68-L71)).
- **Clamping.** `limit = Math.min(page.limit || MAX_READ_LINES, MAX_READ_LINES)` — [read-filesystem.ts#L185](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L185). An explicit `limit: 0` fails with "Limit must be a positive integer" — [read.ts#L70](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L70)
- **Whole-file fast path.** A file is returned whole when it is no larger than 50 KiB, has at most 2,000 lines, and no offset or limit was given. Otherwise it is paged — [read-filesystem.ts#L148-L159](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L148-L159)

**Binary and media**
- **Binary detection.** A NUL byte in the content raises `BinaryFileError`, "Cannot read binary file: …" — [read-filesystem.ts#L23-L27](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L23-L27), [L150](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L150)
- **Media sniffing.** Media is detected from the bytes (`Mime.detectMedia`). Over 20 MiB raises `MediaIngestLimitError` — [read-filesystem.ts#L134-L146](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L134-L146)
- **Media output.** The model gets `"<Image|PDF|Audio|Video> read successfully"` plus a `data:` URI file part — [read.ts#L388-L397](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L388-L397)
- **Image limits.** Images are further bounded by `media.image`. The defaults are `auto_resize: true`, `max_width: 2000`, `max_height: 2000` and `max_base64_bytes: 5 MiB` — [H/packages/core/src/image.ts#L90-L93](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/image.ts#L90-L93), [opencode.ai/docs/attachments](https://opencode.ai/docs/attachments)
- **Request-level media budget.** Images are dropped from a request once they pass 25 MiB in total, back down to 15 MiB. Audio and video keep 30 MiB and 2 items once past 60 MiB or 4 items. A placeholder says "[This image was removed to reduce the request size...]" — [H/packages/core/src/session/model-request.ts#L53-L60](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-request.ts#L53-L60)

**Oversized lines**
- A line longer than `MAX_READ_BYTES` is never returned whole. The page carries only `TextBoundary.head(text, EXCERPT_CHARS)`, and the following line becomes `next` — [read-filesystem.ts#L230-L256](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L230-L256)
- The model sees `"<line>: [line N is X KB; only its first 2,000 characters are shown below]"`. In Code Mode the read fails instead, with "Line N is X, more than the 50 KB one read returns, so it isn't shown. Continue reading with offset: M." — [read.ts#L178-L180](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L178-L180), [L372-L374](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L372-L374), [L414-L425](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L414-L425)
- **Doc/code conflict.** The docs say "Text reads contain numbered lines and are limited to 2,000 lines and 50 KiB per page. Individual lines are shortened after 2,000 characters... up to 20 MiB of source data. Other binary files fail" — [opencode.ai/docs/tools](https://opencode.ai/docs/tools). The code at HEAD only excerpts lines larger than 50 KiB; ordinary lines are not cut at 2,000 characters.

**Page format and paging**
- Text pages read `Read file <path>, lines S-E`, then `S: <line>` per line, then `[Output truncated. Continue reading with offset: N]` when `next` exists. An offset past the end returns the file's tail (`TAIL_LINES = 100`) with "(offset X is past the end; the file has N lines)". Directories read `Read directory <path>, entries S-E` — [read.ts#L399-L437](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L399-L437)
- `read` sets `metadata.truncated = (next !== undefined || oversized)`, so the generic limiter skips it — [read.ts#L181-L188](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/read.ts#L181-L188)

**V1 for comparison [V1 only]**
- V1 `read.ts` had `DEFAULT_READ_LIMIT = 2000`, `MAX_LINE_LENGTH = 2000` with the suffix `"... (line truncated to 2000 chars)"`, `MAX_BYTES = 50 KB` and `SAMPLE_BYTES = 4096` — [V1 tool/read.ts#L13-L19](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/read.ts#L13-L19). The docs sentence about 2,000-character lines matches this older behavior.
- **Data-loss report (closed).** A V1 issue described the 50 KB read cap combined with compaction pruning as a cause of data loss. It was closed as not planned ("V1 only gets critical fixes"); a commenter noted the V2 design deliberately makes `read` own its structured page — [issue #59321](https://github.com/anomalyco/opencode/issues/59321)

### Inferences
- The read design is a good template: a hard per-page cap in lines **and** bytes, a numbered-line prefix, an explicit continuation offset, a special case for single huge lines, and an opt-out of the generic limiter.
- None of the read limits are configurable. `tool_output` does not affect `read`.

### Gaps
- I did not check whether there is a per-session cap on total bytes read, or what happens to SVG files (SVG is not in `MEDIA_MIMES`, so it is presumably read as text).

## Bash/shell tool (timeouts, kill, output cap, background)

### Takeaway
The V2 `shell` tool has a foreground timeout of **2 minutes by default, capped at 10 minutes**, and the model may pass `timeout` in milliseconds. A foreground command that hits its timeout is **not killed**: it moves to the background and the session is notified when it ends.

- **Background runs.** With `background: true` the command returns immediately and has **no timeout** unless one is given. An explicit timeout stops it with SIGTERM, then SIGKILL after 3 seconds.
- **Output.** Shell output streams to a file under `data/shell/<project>`, kept for 7 days. The model gets the **first half and last half** of the output under the `tool_output` limits, with a marker such as `[lines a-b of T cut (X KB); full output saved to <file>]`.
- **Code Mode.** Defaults are 10 minutes, with a 2-hour maximum behind a flag.

### Cited Findings
**Timeout constants and clamping**
- **Constants.** `DEFAULT_TIMEOUT_MS = 2*60*1_000`, `MAX_TIMEOUT_MS = 10*60*1_000`, `CODEMODE_TIMEOUT_MS = 10*60*1_000`, `CODEMODE_MAX_TIMEOUT_MS = 2*60*60*1_000` and `INTERRUPT_WAIT = "500 millis"` — [H/packages/core/src/tool/plugin/shell.ts#L34-L40](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L34-L40)
- **What the model is told.** "Optional timeout in milliseconds. The foreground wait defaults to 120000 and is capped at 600000 (10 minutes). After that, the command moves to the background and you will be notified when it finishes. With background: true, an explicit timeout stops the command." — [shell.ts#L93-L96](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L93-L96)
- **Clamping logic.** In Code Mode with the `codemode_shell_timeout` flag, the timeout is `min(requested || 600000, 7200000)`. A background run uses `requested ?? 0`, where 0 means no timeout. A foreground run uses `min(requested || 120000, 600000)`. The comment reads: "A foreground or Code Mode timeout of 0 falls back to the default, so it can't block until the command exits." `timeoutBackgrounds` is false for automations, where a timeout stops the command and fails the call — [shell.ts#L548-L564](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L548-L564)

**What happens at the timeout**
- **Foreground.** The model reads "Command moved to the background (shell ID: …)" and "The command did not finish within its timeout of N seconds and was moved to the background. Do not start another copy while it is running." — [shell.ts#L210-L221](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L210-L221)
- **Background instruction.** "You will be notified when the command finishes, with its output... call `wait`... Don't poll, sleep, or re-read its output while waiting." — [shell.ts#L42-L55](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L42-L55)
- **Stopped commands.** When a timeout does stop the command, the notice is "Command timed out after N seconds. If it needs longer and isn't waiting for input, rerun with a larger timeout.\nExit code: X". A signal is shown as 128+n followed by its name — [H/packages/core/src/shell/result.ts#L54-L67](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell/result.ts#L54-L67)
- **Kill sequence.** A graceful stop sends SIGTERM, then SIGKILL after `STOP_GRACE = 3s` — [H/packages/core/src/shell.ts#L56-L63](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L56-L63), [L390-L406](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L390-L406)
- **User interrupt.** The model gets the output so far plus "Command interrupted by the user (shell ID: …)" and `[full output saved to <file>]` — [shell/result.ts#L40-L52](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell/result.ts#L40-L52)

**Output capture and cut**
- **Shell limits.** The shell result reads the `tool_output` limits: `maxLines = tool_output.max_lines ?? 2000` and `maxBytes = min(tool_output.max_bytes ?? 51200, ShellCapture.MAX_RESULT_BYTES)`. `MAX_RESULT_BYTES = 64 * 1024 * 1024` — [shell.ts#L877-L880](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L877-L880), [H/packages/core/src/shell/capture.ts#L20](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell/capture.ts#L20)
- **Head+tail.** Output within the limits is returned whole. Otherwise only the two ends are read, with `ceil(maxBytes/2)` bytes and `ceil(maxLines/2)` lines for the head and `floor(maxBytes/2)` bytes and `floor(maxLines/2)` lines for the tail — [shell.ts#L884-L923](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L884-L923), [keepEnds L1290-L1300](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L1290-L1300)
- **Join and redaction.** The final output is `start + "\n\n" + cutNote + "\n\n" + end`. Env-secret redaction is applied across the cut boundaries — [shell.ts#L924-L955](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L924-L955)
- **Cut note.** The note is `[${partly ? "part of " : ""}lines F-L of TOTAL cut (SIZE); full output saved to ${file}]`. When the line count is unknown it is `[SIZE cut; full output saved to ${file}]` — [shell.ts#L1303-L1312](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L1303-L1312)
- **No output.** The model reads "(no output, exit code 0)" or "(no output)" — [shell/result.ts#L15-L16](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell/result.ts#L15-L16)

**Files and retention**
- **Location and limits.** Shell output files live in `path.join(global.data, "shell", project.id)` and are retained for `Duration.days(7)`. `EXITED_LIMIT = 25` exited processes stay observable in memory. Evicting one keeps its file until the time-based sweep — [shell.ts#L53-L58](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L53-L58), [L656](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L656)
- **Opt-out.** The shell tool sets `metadata.truncated` itself, so the generic limiter skips it — [tool/plugin/shell.ts#L173-L189](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L173-L189), [shell/result.ts#L69-L76](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell/result.ts#L69-L76)

**Waiting on background commands**
- The `wait` tool blocks up to `MAX_WAIT_MS = 270_000` (4.5 minutes). Inline job output in its result is capped at `INLINE_MAX_LINES = 150` and `INLINE_MAX_CHARS = 8_000`, with `[output truncated to preview; full output saved to <path>]` — [H/packages/core/src/tool/plugin/wait.ts#L16-L19](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/wait.ts#L16-L19), [L63-L77](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/wait.ts#L63-L77)

**Docs and flags**
- **Docs.** "set `timeout` in milliseconds when the default two-minute foreground timeout is not suitable... Background calls return immediately and notify the session when they finish; they have no timeout unless one is supplied. Large output is shortened and the complete output is retained in a managed file." — [opencode.ai/docs/tools](https://opencode.ai/docs/tools)
- **Flag.** `codemode_shell_timeout`: "Give the shell tool in Code Mode a `timeout` (default 10 minutes, max 2 hours)..." — [H/packages/schema/src/config/flag.ts#L23-L24](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/flag.ts#L23-L24)

**V1 for comparison [V1 only]**
- **Timeout.** The default was `flags.bashDefaultTimeoutMs ?? 2*60*1000`, overridable with the env var `OPENCODE_EXPERIMENTAL_BASH_DEFAULT_TIMEOUT_MS`. There was no max cap ([V1 tool/shell.ts#L347](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/shell.ts#L347), [V1 effect/runtime-flags.ts#L53](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/effect/runtime-flags.ts#L53)). A negative timeout raised an error ([L615-L618](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/shell.ts#L615-L618)).
- **Kill on timeout.** A timed-out command **was killed** (`forceKillAfter: "3 seconds"`) with the message "shell tool terminated command after exceeding timeout N ms. If this command is expected to take longer and is not waiting for interactive input, retry with a larger timeout value in milliseconds." — [V1 shell.ts#L540-L565](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/shell.ts#L540-L565)
- **Output.** V1 kept the **tail only**, prefixed with `...output truncated...\n\nFull output saved to: <file>` — [V1 shell.ts#L225-L255](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/shell.ts#L225-L255), [L579](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/shell.ts#L579)

**Issues**
- "Bash timeout kills background processes" (60-second timeout killed `npm run dev`; closed 2026-04-04) — [issue #20403](https://github.com/anomalyco/opencode/issues/20403)
- "Bash tool 10min timeout kills long-running crit review wait" (closed: filed in the wrong repo) — [issue #51832](https://github.com/anomalyco/opencode/issues/51832)
- "Long-running bash commands with large outputs cause truncation and agent retry loops" (closed 2026-08-19) — [issue #11313](https://github.com/anomalyco/opencode/issues/11313)

### Inferences
- The V2 answer to the "timeout kills long jobs" complaints was to **move timed-out foreground commands to the background** instead of killing them, plus a `wait` tool. Background runs have no timeout unless the model asks for one. This is the design to copy if agk wants to avoid kill-on-timeout loops.
- **Asymmetric directions.** Shell output is head+tail while all other generic output is head-only. Issue #62718 asks for head+tail everywhere.
- **No user knob.** There is no user-facing config for shell default or maximum timeout in V2. The V1 env var is gone, and none of the `OPENCODE_*` env vars read at HEAD relate to shell timeouts (I grepped core, cli and util for `process.env.OPENCODE_*`).

### Gaps
- I did not find the default cap on the number of concurrent background shells, other than the in-memory `EXITED_LIMIT = 25` for exited ones.

## Grep/glob/list tools (result caps, paging)

### Takeaway
`grep` and `glob` default to **100 results**. The model can raise this with a positive integer `limit`, and the code has no upper bound. Both have a **30-second search timeout**.

- **Grep.** Output is also bounded by `tool_output.max_bytes`, by stopping at whole matches. Lines longer than 2,000 characters are shown as a window around the first match.
- **Truncation notice.** "(Results are truncated: showing first N results. Consider using a more specific path or pattern.)" There is no offset paging.
- **Directory listing.** This is done by `read` (paged with offset and limit). There is no separate list tool in V2.

### Cited Findings
- **Constants.** `DEFAULT_SEARCH_LIMIT = 100` and `DEFAULT_SEARCH_TIMEOUT_MS = 30_000`. `limit` is an optional `PositiveInt` in both `GlobInput` and `GrepInput` — [H/packages/core/src/filesystem.ts#L68-L85](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/filesystem.ts#L68-L85)
- **Bounded search.** The search fetches `limit + 1` items to detect truncation. On timeout it fails with "Search timed out after 30 seconds. Consider using a more specific path or pattern." — [H/packages/core/src/tool/search.ts#L21-L34](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/search.ts#L21-L34)
- **Grep rendering.** Grep renders whole matches up to `maxBytes` (from `tool_output.max_bytes`, default 50 KiB), less room for the notice. The notice is `(Results are truncated: showing first N results. ...)` — [H/packages/core/src/tool/plugin/grep.ts#L52-L75](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/grep.ts#L52-L75), [L140-L160](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/grep.ts#L140-L160)
- **Long lines.** Ripgrep match lines are capped at `MAX_LINE_CHARS = 2_000`, shown as a window around the match with `...`. `MAX_SUBMATCHES = 100` — [H/packages/core/src/ripgrep.ts#L20-L22](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/ripgrep.ts#L20-L22), [L50-L70](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/ripgrep.ts#L50-L70)
- **Glob notice.** Glob uses the same notice text. Both tools set `metadata.truncated`, so the generic limiter skips them — [H/packages/core/src/tool/plugin/glob.ts#L35-L41](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/glob.ts#L35-L41), [L100-L112](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/glob.ts#L100-L112)
- **Docs.** "The default limit is 100 files and the search timeout is 30 seconds" (glob). "The default limit is 100 matching lines and the search timeout is 30 seconds" (grep) — [opencode.ai/docs/tools](https://opencode.ai/docs/tools)
- **V1 [V1 only].** Grep and glob used a **fixed** `limit = 100` that the model could not change — [V1 tool/grep.ts#L80](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/grep.ts#L80), [V1 tool/glob.ts#L49](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/glob.ts#L49)

### Inferences
- In V2 the model controls result count, but grep's byte rendering is still bounded by `tool_output.max_bytes`. A large `limit` can therefore still be cut, and the cut is reported with the same notice.
- None of these values are user-configurable, except grep's byte budget through `tool_output.max_bytes`.

### Gaps
- I did not verify whether glob's rendered output is byte-bounded the way grep's is. Glob opts out of the generic limiter, so a huge `limit` could produce large output.

## MCP (timeouts, output caps, schema handling)

### Takeaway
MCP has three timeouts, each in positive-integer milliseconds:

| Timeout | Default | Covers |
| --- | --- | --- |
| `startup` | 30 s | Connecting and initializing the server |
| `catalog` | 30 s | `tools/list` and other discovery calls |
| `execution` | **12 hours** | Tool calls, prompts, resource reads |

Defaults go under `mcp.timeout` and per-server overrides under `mcp.servers.<name>.timeout`, merged field by field. MCP tool results have no MCP-specific size cap: they pass through the generic 2,000-line / 50 KiB head truncation. Binary non-media resources are saved to the tool-output directory and replaced with a pointer line. The server's `outputSchema` is deliberately not enforced.

### Cited Findings
**Timeouts**
- **Schema.** `Mcp.TimeoutConfig` has `startup`, `catalog` and `execution`, each a `PositiveInt` described as "Maximum time in milliseconds…". It is accepted both per server and globally — [H/packages/schema/src/mcp.ts#L7-L17](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/mcp.ts#L7-L17), [L37](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/mcp.ts#L37), [L70](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/mcp.ts#L70), [H/packages/schema/src/config/mcp.ts#L19-L22](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/mcp.ts#L19-L22)
- **Constants.** `DEFAULT_STARTUP_TIMEOUT = 30_000`, `DEFAULT_CATALOG_TIMEOUT = 30_000`, `DEFAULT_EXECUTION_TIMEOUT = 12*60*60*1_000` ("12 hours"), `ATTACHED_EXECUTION_TIMEOUT = 10 min` (for "attached" targets) and `TERMINATE_TIMEOUT = 1_000` — [H/packages/core/src/mcp/client.ts#L79-L83](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/mcp/client.ts#L79-L83), [L389-L390](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/mcp/client.ts#L389-L390), [L668-L670](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/mcp/client.ts#L668-L670)
- **Progress does not extend the deadline.** The source comment reads: "The SDK timeout does not reset on progress; execution is the hard wall" — [client.ts#L978-L983](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/mcp/client.ts#L978-L983)
- **Merge.** "Global timeout defaults merge in config order; each server can override them": `Object.assign({}, ...every document's mcp.timeout)`, then `{...timeout, ...server.timeout}` — [H/packages/core/src/config/plugin/mcp.ts#L41-L54](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/plugin/mcp.ts#L41-L54)
- **Docs.** The table gives `startup` 30 seconds, `catalog` 30 seconds and `execution` 12 hours. "Timeouts are positive integer milliseconds. Set defaults under `mcp.timeout`; a server's `timeout` object overrides matching defaults." — [opencode.ai/docs/mcp-servers](https://opencode.ai/docs/mcp-servers)

**V1 migration**
- A V1 per-server numeric `timeout: N` becomes `{startup: N, catalog: N, execution: N}` ([H/packages/core/src/v1/config/migrate.ts#L86-L88](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/v1/config/migrate.ts#L86-L88)).
- V1 `experimental.mcp_timeout` becomes only `catalog` and `execution` ("V1 never applied this to connecting") — [H/packages/core/src/config/normalize.ts#L276-L289](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/normalize.ts#L276-L289); docs at [opencode.ai/docs/migrate-v1](https://opencode.ai/docs/migrate-v1)
- V1 used `DEFAULT_TIMEOUT = 30_000` for connecting and listing — [V1 mcp/index.ts#L38](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/mcp/index.ts#L38)

**Output handling**
- **Errors.** `isError` results become a ToolFailure with the joined text, or "MCP tool returned an error" — [H/packages/core/src/tool/mcp.ts#L126-L133](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/mcp.ts#L126-L133)
- **Content conversion.**
  - Text passes through.
  - Media types that `read` accepts (png, jpeg, gif, webp, pdf) are sent inline as `data:` URIs.
  - Textual resources are inlined as `[Resource <uri> (<mime>)]\n<text>`.
  - Other binaries are saved via `toolOutput.save` and replaced with `[Binary resource <label> (<mime>, N bytes) saved to <file>]`.

  Source: [tool/mcp.ts#L292-L307](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/mcp.ts#L292-L307)
- **No MCP-specific cap.** MCP results carry no `metadata.truncated`, so the runner's generic `ToolOutput.truncate` (2,000 lines / 50 KiB, head) applies — [step.ts#L164](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/runner/step.ts#L164), [tool-output.ts#L84](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L84)
- **Schemas.** The server's `inputSchema` is passed through as the tool's input schema ([tool/mcp.ts#L101](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/mcp.ts#L101)). The source comments explain:
  - The `outputSchema` is left out of the SDK call so the SDK skips its output check: "servers return results that miss or break their own schema (Zoom answers a 204 with nothing)".
  - A JSON-looking text result is parsed into an object when the server declares no schema.

  Sources: [client.ts#L983-L990](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/mcp/client.ts#L983-L990), [tool/mcp.ts#L136-L143](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/mcp.ts#L136-L143)

**Other MCP limits**
- **Reconnect backoff.** 1 s base, 10 s maximum; cold start uses 2 s for 6 retries. Saved tool catalogs have a TTL of 30 days — [H/packages/core/src/mcp/resilience.ts#L24-L46](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/mcp/resilience.ts#L24-L46)
- **Claude Agent provider.** It sets `MAX_MCP_OUTPUT_TOKENS: "200000"` in the env it passes to the Claude Agent SDK. This is specific to that provider — [H/packages/core/src/plugin/provider/claude-agent/claude/query-options.ts#L23](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/plugin/provider/claude-agent/claude/query-options.ts#L23)

**Issue**
- "Figma MCP: get_design_context output truncated at 50KB → generated frontend code silently drops design data" (closed not planned, 2026-09-06) — [issue #35661](https://github.com/anomalyco/opencode/issues/35661)

### Inferences
- **Generous by default.** A 12-hour execution default means MCP calls rarely time out. Splitting startup, catalog and execution lets users tighten discovery without killing slow tools.
- **Truncation applies with no per-server override.** MCP result size is governed only by the global `tool_output` numbers, and the cut keeps the head.

### Gaps
- I did not trace MCP tool-name length limits or JSON-schema sanitization for strict providers such as Gemini or OpenAI strict mode. `tool/runtime.ts` and `ai/src/protocols/*` were not read in depth.

## Provider requests (timeouts, retries, max output tokens, Anthropic max_tokens)

### Takeaway
**Timeouts.** There are three provider timeouts under `providers.<id>.settings`, each a positive number of ms or `false` to disable:

| Setting | Default | What it bounds |
| --- | --- | --- |
| `headerTimeout` | 300 s (600 s for Gemini/DeepSeek families) | Waiting for response headers |
| `chunkTimeout` | 900 s | Gap between SSE chunks |
| `timeout` | none | Whole request |

WebSocket idle defaults to 30 minutes.

**Retries.** Exponential backoff from 2 s, capped at 10 s per gap, for 10 retries, with jitter. `retry-after` is honored up to 15 minutes. Timeouts retry at most 3 times. "Unreachable" network errors retry for up to 1 hour with gaps capped at 30 s.

**Max output tokens.** `maxTokens` is `min(limit.output || 32,000, 256,000)`, then fitted to the room left in the context window (1% headroom, a 15% estimate margin, a floor of 1,024). Anthropic requests with no `maxTokens` default to 32,000. Retries and output caps are hard-coded.

### Cited Findings
**Timeouts**
- **Schema.** Provider `Settings` names `timeout`, `headerTimeout` and `chunkTimeout` as `Finite | false`. Every other key is passed through as a provider option — [H/packages/schema/src/provider.ts#L80](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/provider.ts#L80), [L90-L104](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/provider.ts#L90-L104)
- **Validation.** `HttpTimeout = Number > 0 | false` — [H/packages/ai/src/schema/options.ts#L63-L73](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/ai/src/schema/options.ts#L63-L73). `Provider.timeout()` drops invalid values, so `0` falls back to the default: "One timeout setting without a default; invalid values are dropped" — [H/packages/core/src/provider.ts#L101-L104](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/provider.ts#L101-L104)
- **Defaults.** `DEFAULT_TIMEOUT_MS = 300_000` (headers), `LONG_HEADER_TIMEOUT_MS = 600_000` for model families starting `gemini` or `deepseek`, and `DEFAULT_CHUNK_TIMEOUT_MS = 900_000` ("DeepSeek have specifically asked clients to allow at least 15 minutes"). `timeout` (whole request) has no default — [H/packages/core/src/provider.ts#L84-L118](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/provider.ts#L84-L118)
- **Request wiring.** Values are passed per request as `timeout: { total, headers, chunk }` — [H/packages/core/src/aisdk.ts#L304](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/aisdk.ts#L304), [H/packages/core/src/model-resolver.ts#L293](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/model-resolver.ts#L293)
- **WebSocket idle.** `IDLE_TIMEOUT_MS = 30 * 60 * 1000` ("Reasoning models can stream nothing for several minutes"), used as `idleTimeout: model.chunkTimeout ?? IDLE_TIMEOUT_MS` — [H/packages/core/src/session/model-transport.ts#L14-L15](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-transport.ts#L14-L15), [model-request.ts#L636](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-request.ts#L636)
- **Docs.** "HTTP requests wait up to five minutes for response headers (ten minutes for Gemini and DeepSeek models) and up to fifteen minutes between streamed response chunks... to `false` to disable it. `settings.timeout`... has no default. These configuration settings apply provider-wide, not per model or variant... OpenCode retries a timed-out request up to three times" — [opencode.ai/docs/providers#timeouts](https://opencode.ai/docs/providers#timeouts)

**V1 timeouts [V1 only]**
- V1 defaults were `chunkTimeout ?? 300_000` and `headerTimeout ?? 300_000` — [V1 provider/provider.ts#L94-L99](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/provider/provider.ts#L94-L99)
- **Conflict.** The published schema still carries the V1 `ProviderConfig.options` descriptions "(default: 300000)" for both `headerTimeout` and `chunkTimeout` ([opencode.ai/config.json](https://opencode.ai/config.json)). That contradicts V2's 900,000 ms chunk default in code and docs.

**Retries**
- **Policy.**
  - `RETRY_AFTER_MAX = 15 minutes`.
  - The general schedule is `min(exponential 2s, spaced 10s)` for `recurs(10)`, jittered. The comment notes "about 84s of waiting when every attempt fails".
  - Unreachable codes (`ENOTFOUND`, `EAI_AGAIN`, `ENETUNREACH`, `EHOSTUNREACH`, `ENETDOWN`) retry for up to 1 hour, with gaps capped at 30 s.
  - Certificate failures never retry.
  - `MAX_TIMEOUT_RETRIES = 3`.

  Source: [H/packages/core/src/model-retry.ts#L11-L98](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/model-retry.ts#L11-L98)
- **One-shot calls.** Title, image and decision calls retry at most `ONE_SHOT_RETRIES = 3`, and only when the provider clearly did not run the request (429, 503/529, not-sent network errors, `x-should-retry`) — [model-retry.ts#L113-L144](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/model-retry.ts#L113-L144)
- **Plugin hook.** Plugins can override each retry decision and delay through a `session.retry` hook — [H/packages/core/src/session/runner/retry.ts#L30-L53](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/runner/retry.ts#L30-L53)
- **V1 [V1 only].** `RETRY_INITIAL_DELAY = 2000`, `BACKOFF_FACTOR = 2`, `JITTER 0.25`, `MAX_DELAY_NO_HEADERS = 30_000`, `RETRY_MAX_RETRIES = 5` — [V1 session/retry.ts#L26-L31](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/session/retry.ts#L26-L31)

**Max output tokens**
- **Constants.** `OUTPUT_TOKEN_FALLBACK = 32_000` (no catalog output limit), `OUTPUT_TOKEN_MAX = 256_000` ("No reply needs more"), `ESTIMATE_ERROR = 0.15`, `WINDOW_HEADROOM = 0.01`, `OUTPUT_TOKEN_MIN = 1_024` — [H/packages/core/src/session/model-request.ts#L61-L72](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-request.ts#L61-L72)
- **Formula.** `outputLimit = min(limit.output>0 ? limit.output : 32000, 256000)`, then `min(requested, max(1024, floor(context*(1-headroom)) - measured - ceil(estimated*1.15)))` — [model-request.ts#L104-L113](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-request.ts#L104-L113)
- **Which requests get it.** Primary requests get `outputLimit(..., WINDOW_HEADROOM)`. Compaction gets it without headroom. "Titles and generate keep the provider default." Plugin hooks may change or remove `maxTokens` — [model-request.ts#L480-L494](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-request.ts#L480-L494)
- **Anthropic.** `DEFAULT_MAX_TOKENS = 32_000`, with `max_tokens: request.maxTokens ?? DEFAULT_MAX_TOKENS`. The thinking budget is fitted below `max_tokens` ("Anthropic also requires an explicit thinking budget below `max_tokens`") — [H/packages/ai/src/protocols/anthropic-messages.ts#L40](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/ai/src/protocols/anthropic-messages.ts#L40), [L930-L982](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/ai/src/protocols/anthropic-messages.ts#L930-L982). The thinking-budget variant maximum for Claude is `ANTHROPIC_OUTPUT_TOKEN_MAX = 32_000` — [H/packages/core/src/variant.ts#L47](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/variant.ts#L47), [L455-L462](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/variant.ts#L455-L462)
- **Per-model config.** Users set `providers.<p>.models.<m>.limit: {context, input, output}` ([H/packages/schema/src/config/provider.ts#L54-L58](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/provider.ts#L54-L58)). The docs list fallback assumptions for unknown models: "A 200,000-token context limit and 32,000-token output limit" ([opencode.ai/docs/models](https://opencode.ai/docs/models)). `compatibility.maxTokensField` selects `max_tokens` or `max_completion_tokens` for OpenAI-chat-style providers (same page).

**V1 max tokens [V1 only]**
- `OUTPUT_TOKEN_MAX = 32_000` and `maxOutputTokens = min(model.limit.output, outputTokenMax) || outputTokenMax`, overridable with the env var `OPENCODE_EXPERIMENTAL_OUTPUT_TOKEN_MAX` — [V1 provider/transform.ts#L18](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/provider/transform.ts#L18), [L1481-L1483](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/provider/transform.ts#L1481-L1483), [V1 runtime-flags.ts#L52](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/effect/runtime-flags.ts#L52)

**Issues**
- "`limit.output` in config is silently capped at 32k; `OPENCODE_EXPERIMENTAL_OUTPUT_TOKEN_MAX` is a poor workaround". A maintainer replied "fixed in latest v2 release" when closing it on 2026-10-01 — [issue #29363](https://github.com/anomalyco/opencode/issues/29363)
- "v2: context-window ceilings are inverted on large models — request ceiling (context − 256k) below compaction ceiling (context − 15%)" (closed completed 2026-10-28) — [issue #58463](https://github.com/anomalyco/opencode/issues/58463). The current `outputLimit` fits output to the room left in the window, which addresses this shape.
- "Provider requests hang silently forever in long-running `opencode serve`". The maintainer cited the 5-minute header and 15-minute chunk defaults and 3 timeout retries, and closed it as not planned — [issue #67626](https://github.com/anomalyco/opencode/issues/67626)

### Inferences
- **Header vs chunk vs total.** This three-way split is the design to copy. `false` disables a timeout and `0` is invalid (falls back to the default), which keeps "unset = default" unambiguous.
- **Output budget.** The cap was raised from 32k to 256k and paired with window fitting so input plus output never exceeds the context window by opencode's own estimate. That replaces the V1 env-var escape hatch.

### Gaps
- `timeout` and `chunkTimeout` are provider-wide only. I did not confirm whether model-level `settings` can override them; the docs say provider-wide.
- I did not read the AI SDK path in `aisdk.ts` in depth for npm-package providers.

## Compaction and context management (trigger, reserve, pruning, settings)

### Takeaway
Automatic compaction is on by default. It triggers when the estimated prompt reaches `window − buffer`.

- **The window.** It is `min(limit.input, limit.context)`, or whichever of the two is set.
- **The buffer.** The default is `max(15% of window, 16k)`, where the 16k floor applies only if the window is at least 32k. `compaction.buffer` accepts `"N%"` or a token count.
- **The summary.** It keeps about 15,000 tokens of recent conversation verbatim (`compaction.keep.tokens`) and can be written in the background about 60k tokens before the threshold (`compaction.background`, default `true`).
- **Pruning is gone.** V1's tool-output pruning (`PRUNE_MINIMUM 20_000` / `PRUNE_PROTECT 40_000`, `[Old tool result content cleared]`) **was removed**. `compaction.prune` and `tail_turns` are now ignored with a warning.

### Cited Findings
**Settings**
- **Schema.** `compaction: { auto?: boolean, background?: boolean, keep?: {tokens?: NonNegativeInt}, buffer?: Percent | NonNegativeInt }`, where `Percent` matches `^([1-9]\d?(\.\d+)?)%$` ("1%" to <100%) — [H/packages/schema/src/config/compaction.ts#L6-L27](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/compaction.ts#L6-L27)
- **Initial state.** `{ auto: true, keep: 15_000, background: true }` — [H/packages/core/src/session/compaction.ts#L273-L281](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L273-L281). The config observer applies each field per document, in order — [observers.ts#L62-L77](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/plugin/observers.ts#L62-L77)

**Constants**
- `RESERVE_MIN = 16_000`, `RESERVE_SHARE = 0.15`, `UNKNOWN_WINDOW = 200_000`, `SUMMARY_OUTPUT_FLOOR = 32_000`, `TRANSCRIPT_CLIP = 2_000` characters (head and tail of tool I/O in summary transcripts), `PRECOMPUTE_LEAD = 60_000`, `CACHE_LIFETIME = 5 min`, `CACHE_MARGIN = 30 s`, `PRECOMPUTED_TAIL_SHARE = 0.4`, `PRECOMPUTE_MAX_FAILURES = 2`, `SHRINK_STEPS = [0.85, 0.7, 0.5, 0.35]` (after "too long" rejections) — [compaction.ts#L122-L173](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L122-L173)

**Trigger math**
- **Ceiling.**
  - `window = inputWindow(limit)`; if the window is ≤ 0, the ceiling is infinite and automatic compaction never runs.
  - The buffer is a percentage of the window or a token count. A buffer that is at least as large as the window is ignored.
  - With no usable buffer setting, the reserve is `max(floor(window*0.15), window >= 32k ? 16k : 0)`.

  Sources: [compaction.ts#L1224-L1237](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L1224-L1237), [L1251-L1252](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L1251-L1252)
- **When it fires.** `due` fires when `measured + estimated >= ceiling`. "Measured" is the last provider-reported usage, input+cache+output+reasoning; "estimated" covers the text added since. With `auto: false`, only the user compacts, "overflow included" — [compaction.ts#L307-L317](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L307-L317), [L468-L477](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L468-L477), [L1192-L1222](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L1192-L1222)
- **Docs.** The settings table gives `auto` true, `background` true, `keep.tokens` 15000 and `buffer` "15%, at least 16k". The page adds: "`"20%"` compacts at 80% full"; "A token count at least as large as the model's window is ignored"; "A model with neither has no automatic compaction; OpenCode compacts once when the provider rejects a request as too long" — [opencode.ai/docs/compaction](https://opencode.ai/docs/compaction)

**Kept tail after compaction**
- Kept messages are rendered by `recent-text.ts`, which cuts each tool result to `TOOL_OUTPUT_MAX_CHARS = 1_250` (head) plus `\n[truncated]` — [H/packages/core/src/session/recent-text.ts#L6](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/recent-text.ts#L6), [L73-L84](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/recent-text.ts#L73-L84). This is the subject of the open issue "compaction: the kept recent part cuts every tool result at 1,250 chars, dropping the tail and the spill-file path" — [issue #69519](https://github.com/anomalyco/opencode/issues/69519)

**Removed V1 keys**
- `compaction.tail_turns` and `compaction.prune` are flagged unsupported. `preserve_recent_tokens` maps to `keep.tokens` and `reserved` maps to `buffer` — [H/packages/core/src/config/normalize.ts#L389-L447](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/normalize.ts#L389-L447)
- Docs: "V2 has no native `tail_turns` or `prune` field; both legacy fields are ignored with a warning" — [opencode.ai/docs/migrate-v1](https://opencode.ai/docs/migrate-v1)
- The published schema still lists `prune` ("Enable pruning of old tool outputs (default: false)", deprecated), plus `tail_turns`, `preserve_recent_tokens` and `reserved`, all deprecated — [opencode.ai/config.json](https://opencode.ai/config.json)

**V1 pruning [V1 only]**
- **Constants.** `PRUNE_MINIMUM = 20_000`, `PRUNE_PROTECT = 40_000`, `PRUNE_PROTECTED_TOOLS = ["skill"]`, `MIN/MAX_PRESERVE_RECENT_TOKENS = 2_000/15_000` — [V1 session/compaction.ts#L28-L35](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/session/compaction.ts#L28-L35)
- **Algorithm.** Prune ran only if `cfg.compaction?.prune`. It walked backwards, skipping the last 2 user turns, and marked completed tool outputs beyond 40k tokens of protected output as compacted, if more than 20k would be freed — [V1 compaction.ts#L270-L317](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/session/compaction.ts#L270-L317)
- **Placeholder.** Pruned outputs were replaced with `"[Old tool result content cleared]"` — [V1 session/message-v2.ts#L309](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/session/message-v2.ts#L309)
- **Overflow math.** `COMPACTION_BUFFER = 20_000`. Usable space was `limit.input − (compaction.reserved ?? min(20k, maxOutputTokens))`, or `context − maxOutputTokens` — [V1 session/overflow.ts#L6-L31](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/session/overflow.ts#L6-L31)
- **Complaint.** "Prune is too aggressive for long-context models and should scale with model context", against the fixed 40k/20k thresholds (closed in favour of #11930) — [issue #16285](https://github.com/anomalyco/opencode/issues/16285)

**Other**
- Subagent nesting is `experimental.subagent_depth` (default 1) — [H/packages/schema/src/config/experimental.ts#L61-L63](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/experimental.ts#L61-L63), [H/packages/core/src/session/subagent-depth.ts#L14](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/subagent-depth.ts#L14)
- Agent `steps` is an optional positive integer with no default limit — [H/packages/schema/src/config/agent.ts#L23](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/agent.ts#L23), [H/packages/core/src/session/runner/llm.ts#L309](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/runner/llm.ts#L309)

### Inferences
- **Zero values.** `buffer: 0` is valid (`NonNegativeInt`) and puts the ceiling at the full window. `keep.tokens: 0` keeps no verbatim tail. The only "off" switch is `auto: false`.
- **Percent buffer.** A percentage buffer with an absolute floor is a model-agnostic default worth copying. V2 moved from "prune old tool outputs" to "summarize plus keep a token budget", which avoids the stale-read data-loss reports (#59321).

### Gaps
- I did not read the summary prompt template or the native (OpenAI) compaction path in detail.

## Permissions/approvals: timeout on a pending prompt?

### Takeaway
There is **no timeout** on a pending permission prompt. `Permission.assert` waits on a Deferred indefinitely, until the user decides or the scope closes. For unattended work, such as automations, a separate `Unattended` ruleset settles requests that would otherwise ask, and anything it does not allow is denied.

### Cited Findings
- **No deadline.** `assert` creates a pending request and `return yield* restore(Deferred.await(item.deferred))` with no timeout. Pending items are failed with `DeclinedError` when the scope ends, and once the service is closed any new request is declined at once — [H/packages/core/src/permission.ts#L351-L375](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/permission.ts#L351-L375), [L211](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/permission.ts#L211), [L353](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/permission.ts#L353)
- **Unattended rules.** "Rules that settle a request which would otherwise ask, for work nobody is present to answer, such as a schedule's check. A request they do not allow is denied. Configured denies still win" — [permission.ts#L68-L73](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/permission.ts#L68-L73)
- **Docs.** `ask`: "Wait for a decision from the client" — [opencode.ai/docs/permissions](https://opencode.ai/docs/permissions)
- **Forms.** Form/question requests keep a pending entry forever (`Duration.infinity`) and retain answered ones for 10 minutes — [H/packages/core/src/form.ts#L10](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/form.ts#L10), [L116](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/form.ts#L116)

### Inferences
- For a headless or automated agk mode, the opencode pattern is a separate deny-by-default "unattended" ruleset rather than a prompt timeout.

### Gaps
- I did not check whether the TUI or desktop clients add their own client-side timeout.

## Web fetch tool (size and timeout)

### Takeaway
`webfetch` defaults to a **30-second** timeout. The model may pass `timeout` in **seconds**, up to 120. The response body is capped at **5 MiB**, and a larger response fails with "Response too large", so nothing is returned. It follows up to 10 redirects and rejects images and non-text types. Its converted output then goes through the generic 2,000-line / 50 KiB head truncation. None of this is configurable.

### Cited Findings
- **Constants.** `MAX_RESPONSE_BYTES = MAX_MARKDOWN_BYTES`, `DEFAULT_TIMEOUT_SECONDS = 30`, `MAX_TIMEOUT_SECONDS = 120`. The `timeout` input is `Finite > 0, ≤ 120`, described as "Optional timeout in seconds (maximum: 120)" — [H/packages/core/src/tool/plugin/webfetch.ts#L14-L30](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/webfetch.ts#L14-L30)
- **Byte cap.** `MAX_MARKDOWN_BYTES = 5 * 1024 * 1024` — [H/packages/core/src/tool/html-markdown.ts#L50](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/html-markdown.ts#L50)
- **Redirects and size.** `MAX_REDIRECTS = 10`, failing with "Too many redirects (more than 10)". The size error is "Response too large (exceeds 5242880 byte limit)", checked against `content-length` and while streaming — [webfetch.ts#L75-L113](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/webfetch.ts#L75-L113), [H/packages/core/src/tool/http-body.ts#L4-L30](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/http-body.ts#L4-L30)
- **Timeout and content types.** A timeout fails with "Request timed out". Images and non-textual MIME types are rejected — [webfetch.ts#L168-L180](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/webfetch.ts#L168-L180)
- **Generic truncation applies.** The result carries only `metadata: { contentType }` with no `truncated` field, so the runner's generic truncation applies — [webfetch.ts#L186](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/webfetch.ts#L186)
- **Docs.** "Markdown is the default; `timeout` accepts up to 120 seconds" — [opencode.ai/docs/tools](https://opencode.ai/docs/tools)
- **V1 [V1 only].** The same numbers: `MAX_RESPONSE_SIZE = 5MB`, `DEFAULT_TIMEOUT = 30s`, `MAX_TIMEOUT = 120s` — [V1 tool/webfetch.ts#L9-L11](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/tool/webfetch.ts#L9-L11)

### Inferences
- The tool layers two caps: a hard download cap that fails, then display truncation with a spill file.
- The model passes webfetch timeouts in seconds but shell timeouts in milliseconds. That unit inconsistency is worth avoiding in agk.

### Gaps
- I did not read the `websearch` tool's limits (result counts, provider rate limits).

## Config architecture (file locations, precedence, env vars, CLI, schema, unset/0/false conventions)

### Takeaway
**Files.** Config is JSON or JSONC (`opencode.json` or `opencode.jsonc`).

**Precedence, lowest to highest:**
1. Managed policies.
2. Integration and well-known documents.
3. Global `~/.config/opencode/` (or `$OPENCODE_CONFIG_DIR`).
4. `$OPENCODE_CONFIG` (an explicit file).
5. Direct project `opencode.json(c)` files, from the farthest ancestor to the closest.
6. `.opencode/opencode.json(c)` files, in the same order.
7. An optional per-project overlay.
8. `OPENCODE_CONFIG_CONTENT` (inline JSON).
9. Managed settings: the system directory `/etc/opencode`, macOS MDM plist, or Windows HKLM registry. These win.

**Schema and env.** The schema is published at `https://opencode.ai/config.json` and still contains both V1 and V2 keys. Only a few `OPENCODE_*` env vars affect config; none tune limits in V2.

**Unset and disable conventions.** Unset means the code default. Positive-integer fields reject 0. Network timeouts accept `false` to disable. A few experimental settings accept `false`.

### Cited Findings
**Files and directories**
- File names are `["opencode.json", "opencode.jsonc"]`. The system directory is `/Library/Application Support/opencode` (macOS), `/etc/opencode` (Linux) or `C:\ProgramData\opencode`. MDM plists are `/Library/Managed Preferences[/<user>]/ai.opencode.managed.plist`, and the registry key is `HKLM\SOFTWARE\Policies\opencode`. Project discovery walks up from the current directory to the root and collects `.claude`, `.agents`, `.opencode` and the config files — [H/packages/core/src/config/discovery.ts#L13-L192](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/discovery.ts#L13-L192)

**Load order**
- The load order is assembled as:
  - `below = [managedPolicies, integrations, wellknown, globalSupplementary, explicit, direct, projectSupplementary]`
  - `above = [content (OPENCODE_CONFIG_CONTENT), managedSettings]`
  - `configs = [...below, overlay?, ...above]`

  The comment reads: "Managed settings load last so they override everything" — [H/packages/core/src/config.ts#L334-L450](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config.ts#L334-L450)
- **Lookup.** `Config.latest(entries, key)` returns the value from the last, highest-priority document that sets `key` — [config.ts#L34-L37](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config.ts#L34-L37)

**Environment variables**
- `OPENCODE_CONFIG_DIR` replaces the global config dir. `OPENCODE_CONFIG_PROJECT_DISABLE` (or the legacy `OPENCODE_DISABLE_PROJECT_CONFIG`) disables project config. `OPENCODE_CONFIG` names an explicit file and `OPENCODE_CONFIG_CONTENT` supplies inline config — [H/packages/cli/src/server-process.ts#L119-L135](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/cli/src/server-process.ts#L119-L135), [H/packages/util/src/global.ts#L79](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/util/src/global.ts#L79)
- **Code at HEAD has no limit env vars.** No `process.env.OPENCODE_*` read in core, cli or util relates to tool output, shell timeout, or output tokens. My grep found config, paths, flags (`OPENCODE_FLAGS`), log level and similar only.
- The V1 env vars `OPENCODE_EXPERIMENTAL_OUTPUT_TOKEN_MAX` and `OPENCODE_EXPERIMENTAL_BASH_DEFAULT_TIMEOUT_MS` existed only in V1 — [V1 runtime-flags.ts#L52-L53](https://github.com/anomalyco/opencode/blob/f4e363c8295fa90a03dddc451882fffe8fbce357/packages/opencode/src/effect/runtime-flags.ts#L52-L53)

**Docs**
- Global config lives at `~/.config/opencode/opencode.json(c)`; project config at `<project>/opencode.json(c)` or `<project>/.opencode/opencode.json(c)`.
- "every discovered `.opencode` config overrides every direct config"; "The system config overrides all of them."
- "Use the schema as the source of truth" (`$schema: https://opencode.ai/config.json`).

Source: [opencode.ai/docs/config](https://opencode.ai/docs/config)

**V1 compatibility**
- V1 and V2 read the same locations. V2 "normalizes supported V1 and native V2 fields in memory without rewriting the source file." When both forms set the same value, "a valid native V2 value takes precedence regardless of JSON key order" — [opencode.ai/docs/migrate-v1](https://opencode.ai/docs/migrate-v1)

**Validation**
- Decoding uses `onExcessProperty: "ignore"` ([config.ts#L31-L32](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config.ts#L31-L32)). Normalization emits `conflict`, `invalid`, `removed` or `unsupported` diagnostics instead of failing the whole file ([H/packages/core/src/config/normalize.ts#L31-L35](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/normalize.ts#L31-L35)).
- Docs: "malformed values, unsupported legacy fields, and conflicting V1/V2 values produce warnings while unrelated valid settings continue to load" — [opencode.ai/docs/migrate-v1](https://opencode.ai/docs/migrate-v1)

**Published schema**
- It is draft 2020-12 with `$id` `https://opencode.ai/config.json`. Top-level properties include both V1 keys (`agent`, `provider`, `permission`, `tools`, `mode`, `small_model`, `autoupdate`…) and V2 keys (`agents`, `providers`, `permissions`, `tool_output`, `compaction`, `mcp`, `media`…) — [opencode.ai/config.json](https://opencode.ai/config.json). An earlier issue noted the schema "still documents removed v1 compaction keys; missing documented v2 keys"; it was closed 2026-09-16 — [issue #49132](https://github.com/anomalyco/opencode/issues/49132)

**Disable conventions**
- **`false` disables:**
  - provider `timeout`, `headerTimeout` and `chunkTimeout` ([schema provider.ts#L80](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/provider.ts#L80));
  - `experimental.location_idle_timeout` ("Set to false to never unload", default "60 minutes");
  - `experimental.machine_relays` ([experimental.ts#L64-L75](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/experimental.ts#L64-L75)).
- **`0` is rejected** for positive-integer limits: `tool_output.*`, `mcp.timeout.*`, `media.image.*` ([tool-output.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/tool-output.ts#L6-L9), [mcp.ts#L7-L17](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/mcp.ts#L7-L17), [media.ts#L6-L11](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/media.ts#L6-L11)).
- **`0` is allowed** for `compaction.keep.tokens` and `compaction.buffer` (`NonNegativeInt`) ([compaction.ts](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/schema/src/config/compaction.ts#L6-L27)).

**Precedence of the merge itself**
- `mcp.timeout` merges per field across all documents with `Object.assign` ([config/plugin/mcp.ts#L41-L45](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/plugin/mcp.ts#L41-L45)).
- Compaction applies each document's fields in order ([observers.ts#L62-L77](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/plugin/observers.ts#L62-L77)).
- `tool_output` uses `Config.latest`, taking the whole object from the top document ([observers.ts#L79-L91](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/config/plugin/observers.ts#L79-L91)).

### Inferences
- **Patterns to copy.**
  - A layered stack where managed settings sit on top.
  - "Unset = default" via optional fields.
  - `false` as the explicit disable for timeouts, with 0 invalid.
  - Warnings, not hard failures, for bad or legacy keys.
  - Typed schema docs that state each default in the description.
- **Pitfall.** Merge semantics differ by key: some merge per field and `tool_output` replaces the whole object. A Rust port should pick one rule and document it.
- **CLI flags.** There are no CLI flags for limits. CLI and server options cover config file and content, not individual limits.

### Gaps
- I did not enumerate every CLI flag of `opencode run` / `serve` for limit overrides.
- I did not verify the published schema against HEAD field by field; it may lag behind HEAD.

## Hard-coded limits with no setting, and GitHub history of limit complaints

### Takeaway
Most V2 limits are hard-coded constants. The only user-tunable limits are:

- `tool_output.max_lines` and `tool_output.max_bytes`, which also feed shell and grep;
- `compaction.auto`, `background`, `keep.tokens` and `buffer`;
- MCP `startup`, `catalog` and `execution` timeouts;
- provider `timeout`, `headerTimeout` and `chunkTimeout`;
- per-model `limit.context`, `limit.input` and `limit.output`;
- `media.image.*`;
- agent `steps` and `experimental.subagent_depth`.

User complaints were mostly resolved by redesign in V2, not by adding knobs:

- The 32k output cap was raised to 256k and fitted to the window.
- Shell timeouts now background the command instead of killing it.
- Pruning was replaced by summary plus `keep.tokens`.
- `tool_output` was documented.

Head-only generic truncation remains an open complaint.

### Cited Findings
**Hard-coded at HEAD (no config key found)**

| Area | Value | Source |
| --- | --- | --- |
| `read` | 2,000 lines / 50 KiB per page, 2,000-character excerpt for lines over 50 KiB, 20 MiB media ingest | [read-filesystem.ts#L12-L21](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/read-filesystem.ts#L12-L21) |
| `shell` | foreground 2 min default / 10 min max, Code Mode 10 min / 2 h, SIGKILL grace 3 s, 64 MiB capture cap, 7-day retention, 25 exited shells kept | [tool/plugin/shell.ts#L34-L40](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/shell.ts#L34-L40), [shell.ts#L53-L66](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/shell.ts#L53-L66) |
| `grep` / `glob` | default 100 results, 30 s search timeout, 2,000-character match lines | [filesystem.ts#L68-L69](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/filesystem.ts#L68-L69), [ripgrep.ts#L20-L22](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/ripgrep.ts#L20-L22) |
| `webfetch` | 5 MiB, 30 s / 120 s, 10 redirects | [webfetch.ts#L14-L16](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/webfetch.ts#L14-L16) |
| `wait` | 270 s; inline 150 lines / 8,000 chars | [wait.ts#L16-L19](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool/plugin/wait.ts#L16-L19) |
| Tool-output files | 7-day retention, hourly sweep | [tool-output.ts#L15](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/tool-output.ts#L15) |
| Output tokens | 32k fallback / 256k max / 1,024 min; Anthropic 32k default `max_tokens`; Claude 32k thinking-budget maximum | [model-request.ts#L61-L72](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-request.ts#L61-L72), [anthropic-messages.ts#L40](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/ai/src/protocols/anthropic-messages.ts#L40) |
| Retries | 10 retries, 2–10 s gaps, 3 timeout retries, 1 h unreachable window, retry-after max 15 min, 3 one-shot retries | [model-retry.ts#L11-L115](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/model-retry.ts#L11-L115) |
| WebSocket idle | 30 min (overridable via `chunkTimeout`) | [model-transport.ts#L15](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-transport.ts#L15) |
| Compaction internals | 16k minimum reserve, 15% share, 60k background lead, 1,250-char kept tool results, 2,000-char transcript clip | [compaction.ts#L122-L173](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/compaction.ts#L122-L173), [recent-text.ts#L6](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/recent-text.ts#L6) |
| Request media budget | 25→15 MiB images; 60 MiB / 4 → 30 MiB / 2 audio and video | [model-request.ts#L53-L58](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/session/model-request.ts#L53-L58) |
| Permission prompts | no timeout (by design) | [permission.ts#L363](https://github.com/anomalyco/opencode/blob/ea5c269094dd28e5269497f21c37d666747f0b41/packages/core/src/permission.ts#L363) |

**GitHub history**

| Complaint | Resolution |
| --- | --- |
| `tool_output` limits not configurable | PR #23770 "allow configuring tool output truncation limits", merged 2026-04-23 ([PR #23770](https://github.com/anomalyco/opencode/pull/23770)) |
| `tool_output` undocumented | Issue #45232; documented in the V2 config docs, closed 2026-10-20 ([issue #45232](https://github.com/anomalyco/opencode/issues/45232)) |
| `limit.output` silently capped at 32k (V1 `OUTPUT_TOKEN_MAX`, env-var workaround) | Issue #29363, "fixed in latest v2 release", closed 2026-10-01 ([issue #29363](https://github.com/anomalyco/opencode/issues/29363)) |
| Inverted ceilings on 1M models (`context − 256k` output reservation vs 15% compaction buffer) | Issue #58463, closed completed 2026-10-28 ([issue #58463](https://github.com/anomalyco/opencode/issues/58463)) |
| V1 prune thresholds (40k/20k) too aggressive on long-context models | Issue #16285, closed in favour of #11930 ([issue #16285](https://github.com/anomalyco/opencode/issues/16285)); prune later removed in V2 ([docs](https://opencode.ai/docs/migrate-v1)) |
| Pruned "[Old tool result content cleared]" read results plus the 50 KB read cap causing stale edits | Issue #59321, closed not planned as a V1 issue ([issue #59321](https://github.com/anomalyco/opencode/issues/59321)) |
| Bash timeout killing background dev servers | Issue #20403, closed 2026-04-04 ([issue #20403](https://github.com/anomalyco/opencode/issues/20403)); V2 now backgrounds commands at the timeout |
| Generic truncation keeps only the head (skills, MCP results) | Issue #62718, **open** ([issue #62718](https://github.com/anomalyco/opencode/issues/62718)) |
| Compaction kept-part cuts tool results at 1,250 chars, head only | Issue #69519, **open** ([issue #69519](https://github.com/anomalyco/opencode/issues/69519)) |
| MCP output truncated at 50 KB (Figma) | Issue #35661, closed not planned ([issue #35661](https://github.com/anomalyco/opencode/issues/35661)) |
| Provider hangs in long-running serve | Issue #67626, closed not planned, citing the documented 5 min / 15 min defaults ([issue #67626](https://github.com/anomalyco/opencode/issues/67626)) |

### Inferences
- **The pattern across opencode's history.** Keep a few global knobs (`tool_output`, compaction, timeouts) and solve the rest with smarter defaults: window-fitted output tokens, backgrounding instead of killing, percentage buffers, and spill files with explicit continuation hints. A Rust harness can copy this with a small, typed config surface.
- **Open-issue lessons.** Two head-only cuts still draw complaints: generic truncation and the compaction kept-text cut. agk could keep head and tail by default, as opencode's shell does, and always carry the spill-file path through compaction.

### Gaps
- I did not check every GitHub issue. The search covered the queries "tool_output", "chunkTimeout", "bash timeout", "OUTPUT_TOKEN_MAX", "prune compaction" and "truncated output saved".
- I did not find the specific PR that changed shell output from V1 tail-only to V2 head+tail. Issue #62718 (2026-11-08) describes shell as keeping the end, so the head+tail change may be newer than that issue.
