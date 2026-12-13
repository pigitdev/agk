# OpenAI Codex CLI (codex-rs): limits and the settings that control them (source snapshot 640a5d9, 2026-12-12)

All source links point at commit `640a5d9e2442628656617620ff45059c2c2aacc2` (committed 2026-12-12 08:40 UTC), read from a local shallow clone. "B/" below stands for `https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/`. Each link is written out in full.

## 1. Config architecture: layers, documentation of defaults, conventions, validation, ceilings

### Takeaway
Codex has one serde `ConfigToml` struct whose doc comments are the source of truth for defaults. They are exported to a generated JSON Schema. Layers are merged by a numeric precedence: packaged defaults < MDM < system < enterprise cloud < user < user profile < project < session flags < legacy managed config. Requirements (`requirements.toml`) form a separate constraint system on top. Most numeric limits are `Option<T>`, and the default is applied in one resolver (`core/src/config/mod.rs`). Validation is sparse but deliberate: non-zero types, range checks on percentages, "must be at least 1" checks, overflow checks on durations, silent clamps (`.max()` / `.min()`) on a few values, and hard ceilings of 100 on retry counts.

### Cited Findings
- **Base struct.** `ConfigToml` is the "Base config deserialized from ~/.codex/config.toml" — [config/src/config_toml.rs:174](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L174). MCP server entries are `McpServerConfig`, deserialized through `RawMcpServerConfig`. The `TryFrom` impl destructures the raw struct exhaustively "so new TOML fields cannot be added here without updating the validation/mapping logic" — [config/src/mcp_types.rs:386-394](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L386).
- **Layer precedence** comes from `ConfigLayerSource::precedence()`: PackagedDefaults -10, Mdm 0, System 10, EnterpriseManaged 15, User 20 (21 with a selected profile), Project 25, SessionFlags 30, LegacyManagedConfigTomlFromFile 40, LegacyManagedConfigTomlFromMdm 50. Higher wins — [config/src/config_layer_source.rs:78-97](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_layer_source.rs#L78).
- **Loader README.** It restates the order "top overrides bottom": legacy managed MDM > legacy managed file > SessionFlags (CLI overrides as dotted-path TOML writes) > Project `.codex/config.toml` > User profile > User `config.toml` > EnterpriseManaged > System `/etc/codex/config.toml`. Layers with a `disabled_reason` are shown in the UI but ignored for the effective config. The stack also tracks per-key origins and per-layer fingerprints for conflict detection — [config/src/loader/README.md:5-48](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/loader/README.md#L26).
- **`-c key=value` is now deprecated.** Its help text reads: "Deprecated. Override a legacy configuration key. Prefer a dedicated flag or set the key in `config.toml`. Use dotted paths for nested keys. Values are parsed as TOML or, if parsing fails, as literal strings" — [utils/cli/src/config_override.rs:15-33](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/cli/src/config_override.rs#L15). Accepted `-c` keys are a frozen vocabulary: "Do not regenerate with new config fields" — [utils/cli/src/legacy_fields.rs:1-4](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/cli/src/legacy_fields.rs#L1). That vocabulary still includes `background_terminal_max_timeout`, `mcp_optional_startup_grace_ms`, `model_auto_compact_token_limit`, `project_doc_max_bytes`, and similar keys.
- **Profiles.** Named profiles live under `profiles` and are selected with `profile` — [config/src/config_toml.rs:377-382](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L377).
- **Requirements (`requirements.toml`, managed)** are a separate `ConfigRequirements` type. Fields are `Sourced<T>` or `ConstrainedWithSource<T>`, covering approval_policy, permission_profile, web_search_mode, mcp_servers, plugins, exec_policy, network, filesystem, model_providers, feature_requirements, and others — [config/src/config_requirements.rs:174-219](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_requirements.rs#L174). No numeric limit (output tokens, timeouts) is a requirements field. One exception is indirect: plugin and MCP policy can tighten per-tool `output_token_limit` (see section 2).
- **How defaults are documented.** Doc comments on `ConfigToml` fields state the default and the "0 disables" rule. A `codex-write-config-schema` binary turns them into `core/config.schema.json` — [config-schema/src/main.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config-schema/src/main.rs). For example, the schema carries "Overall Guardian review budget in milliseconds ... Defaults to 90,000. Set to 0 to wait without a review deadline" — [core/config.schema.json:458](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/config.schema.json#L458). The repo's own docs/config.md only points to developers.openai.com — [docs/config.md](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/docs/config.md).
- **"0 disables / 0 = no deadline" convention.** This exact wording appears in several places:
  - `mcp_optional_startup_grace_ms`: "Defaults to 1000. Set to 0 to disable the shared grace and wait for each server's configured `startup_timeout_sec` instead" — [config_toml.rs:335-339](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L335).
  - `auto_review.timeout_ms`: "Defaults to 90,000. Set to 0 to wait without a review deadline; cancellation and independent transport timeouts still apply" — [config_toml.rs:606-609](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L606). The resolver implements it as `(timeout_ms != 0).then(...)` — [core/src/config/mod.rs:5037-5043](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L5037).
  - `model_post_turn_compact_threshold_percent`: "Omitted or zero disables turn-end compaction; valid values are 0–100" — [config_toml.rs:198-202](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L198).
  - `thread_unload_delay_secs`: "Defaults to 60 seconds. Zero unloads immediately" — [config_toml.rs:361-367](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L361).
  - `project_doc_max_bytes = 0` skips project docs entirely — [core/src/agents_md.rs:74](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/agents_md.rs#L74).
  - `code_mode.heartbeat_interval_s`: "Idle seconds between gRPC stream heartbeats. Zero (the default) disables them" — [config_toml.rs:738-740](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L739).
- **Where 0 is forbidden, the type says so.** Per-tool `output_token_limit`, `tool_input_schema_max_bytes`, `goals.max_goal_token_budget`, `auto_review.conversation_history_max_output_tokens`, and `skills.max_context_tokens` are `NonZeroUsize`/`NonZeroU64` — [mcp_types.rs:91](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L91), [mcp_types.rs:264](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L264), [config_toml.rs:804](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L804), [config_toml.rs:621](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L621), [config/src/skills_config.rs:54-57](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/skills_config.rs#L54).
- **Explicit validation errors:**
  - `model_post_turn_compact_threshold_percent > 100` → "must be between 0 and 100" — [core/src/config/mod.rs:3624-3628](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L3624).
  - `agents.max_concurrent_threads_per_session == 0` → "must be at least 1" — [mod.rs:4427-4436](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L4427).
  - `thread_unload_delay_secs` → "is too large" if `Instant + delay` overflows — [mod.rs:4459-4469](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L4459).
  - `goals.max_goal_token_budget` → error if it exceeds i64 — [mod.rs:4988-4996](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L4988).
  - multi_agent_v2: wait timeouts are range-checked, and min ≤ default ≤ max is enforced — [mod.rs:4385-4420](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L4385). The hard bounds are 0 and 1 h (`HARD_MAX_MULTI_AGENT_V2_TIMEOUT_MS = 3600*1000`) — [mod.rs:289-296](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L289).
- **Silent clamps (no error):**
  - `background_terminal_max_timeout` is raised to at least `MIN_EMPTY_YIELD_TIME_MS` (5,000 ms) — [mod.rs:4455-4458](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L4455).
  - `model_context_window` is lowered to the model's `max_context_window` — [models-manager/src/model_info.rs:20-28](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/models-manager/src/model_info.rs#L20).
  - `request_max_retries` / `stream_max_retries` are capped at 100 (see section 5).
- **Strict mode** for unknown keys exists: "Strict config validation built on top of serde's ignored-field tracking" — [config/src/strict_config.rs:1](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/strict_config.rs#L1). Some structs use `#[schemars(deny_unknown_fields)]`, for example `ModelProviderInfo` — [model-provider-info/src/lib.rs:150-153](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L150).
- **Settings kept only for compatibility:** `agents.job_max_runtime_seconds` is a "Removed agent-job setting retained as a no-op", and `ghost_snapshot.ignore_large_untracked_files` is a "Legacy no-op" — [config_toml.rs:824-826](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L824), [config_toml.rs:862-869](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L862).
- **Other exposed budgets with defaults:**
  - `agents.max_concurrent_threads_per_session` (alias `max_threads`) defaults to 6 in v1 and 4 in multi_agent_v2. `agents.max_depth` defaults to 1. multi_agent_v2 wait timeouts are min 10 s, default 30 s, max 1 h — [core/src/config/mod.rs:287-297](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L287).
  - `history.max_bytes` drops the oldest entries; it is unset by default — [config/src/types.rs:244-251](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/types.rs#L244).
  - `rollout_trace.max_payload_bytes` defaults to 64 MiB and `max_bytes` to 256 MiB — [config_toml.rs:164-171](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L164).
  - `skills.max_context_tokens` "Defaults to 2% of the model context window and is capped at 10,000 tokens when set" — [config/src/skills_config.rs:54-57](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/skills_config.rs#L54).
  - `features.code_mode.default_exec_yield_time_ms` defaults to 30,000 — [core/src/config/mod.rs:1306](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L1306), [features/src/feature_configs.rs:62-67](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/features/src/feature_configs.rs#L62).
  - `features.code_mode.tool_input_schema_max_bytes` is the maximum UTF-8 bytes per rendered tool input type, "with a 16,000-byte minimum and default" — [features/src/feature_configs.rs:73-76](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/features/src/feature_configs.rs#L73).

### Inferences
- The pattern worth copying has three parts: `Option<T>` in TOML, a doc comment that names the default and the meaning of 0, and one resolver that applies the default plus clamp or validate. `NonZero*` types remove the "is 0 off or unlimited?" ambiguity for budgets where 0 makes no sense.
- Codex is moving away from generic `-c` overrides toward dedicated flags. The frozen vocabulary suggests it wants a stable surface for overrides.

### Gaps
- I did not read `requirements_layers/*` in depth. It is possible that managed layers can pin numeric values indirectly through the legacy `managed_config.toml` layer (precedence 40/50), which would override user values. That follows from the precedence table, but I did not test it.

## 2. Tool output truncation

### Takeaway
Every model has a `truncation_policy` in its metadata: `{mode: bytes|tokens, limit}`. The bundled catalog uses tokens/10,000 for every current model. Unknown models fall back to bytes/10,000. `tool_output_token_limit` replaces that limit and keeps the mode. An MCP tool's `output_token_limit` replaces it per tool. A blanket ×1.2 "serialization allowance" is then applied when the output is stored in history. Truncation keeps the head and tail, split 50/50, and inserts an inline marker such as `…N tokens truncated…`. Exec and MCP outputs also get a header with `Original token count`. Full output is not saved: exec keeps at most 1 MiB in memory, and rollouts persist at most 64 KiB per command or MCP result.

### Cited Findings
- **Policy types.** `TruncationPolicy` is an enum `Bytes(usize) | Tokens(usize)` with `token_budget()` / `byte_budget()` conversions and `Mul<f64>` — [protocol/src/protocol.rs:3936-3990](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/protocol/src/protocol.rs#L3936). The model-metadata form is `TruncationPolicyConfig { mode: TruncationMode (bytes|tokens), limit: i64 }`, described as "Server-provided truncation policy metadata for a model" — [protocol/src/openai_models.rs:359-405](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/protocol/src/openai_models.rs#L359).
- **Token estimate.** Tokens are estimated as bytes/4 (`APPROX_BYTES_PER_TOKEN = 4`, rounded up) — [utils/string/src/truncate.rs:6](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/string/src/truncate.rs#L6), [truncate.rs:94-106](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/string/src/truncate.rs#L94).
- **Per-model values.**
  - The bundled `models-manager/models.json` gives every listed model (gpt-5.5 through gpt-6.3-astra, codex-auto-review) `truncation_policy {mode: tokens, limit: 10000}`. Context windows are 272k–500k, with `max_context_window` up to 872k — [models-manager/models.json](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/models-manager/models.json). I extracted these fields with a script.
  - The fallback for an unknown slug is `TruncationPolicyConfig::bytes(10_000)`, `context_window 272_000`, `effective_context_window_percent 95`, `shell_type UnifiedExec` — [models-manager/src/model_info.rs:98-135](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/models-manager/src/model_info.rs#L98).
- **`tool_output_token_limit` override.** The doc reads "Token budget applied when storing tool/function outputs in the context manager" — [config_toml.rs:354-355](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L354). It replaces the model's limit and keeps the model's mode. For bytes-mode models the value is converted to `approx_bytes_for_tokens(limit)` (×4) — [model_info.rs:32-44](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/models-manager/src/model_info.rs#L32). There is no ceiling or validation: it is `Option<usize>` passed straight through — [core/src/config/mod.rs:4981](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L4981).
- **20% serialization allowance.** `with_serialization_allowance(policy) = policy * 1.2`, documented as "Adds the existing 20% allowance for serialization and headers. Saved history budgets already include this allowance" — [utils/output-truncation/src/lib.rs:48-51](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/output-truncation/src/lib.rs#L48). It is applied when every function or custom tool output is recorded into the context manager, unless the item already carries a `history_truncation_token_limit` override — [core/src/context_manager/history.rs:910-920](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/context_manager/history.rs#L910). The same ×1.2 is pre-stamped into each tool output's metadata at record time — [core/src/session/mod.rs:4437-4448](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/session/mod.rs#L4437).
- **Per-MCP-tool `output_token_limit`.**
  - The field is `[mcp_servers.<id>.tools.<tool>] output_token_limit`, documented as "Token budget for this tool's output, before the standard 20% serialization allowance" (`NonZeroUsize`) — [config/src/mcp_types.rs:81-98](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L81).
  - When set, it replaces the model policy for that tool as `TruncationPolicy::Tokens(limit)`, so it can be larger or smaller than the model default — [core/src/tools/handlers/mcp.rs:344-348](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/mcp.rs#L344), [codex-mcp/src/binding.rs:404-414](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/binding.rs#L404).
  - When plugin policy and user config both set it, the stricter value wins: `restrict_output_token_limit` takes the `min` — [mcp_types.rs:95-98](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L95), [core-plugins/src/loader.rs:985-991](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core-plugins/src/loader.rs#L985), [loader.rs:1500-1526](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core-plugins/src/loader.rs#L1500).
- **Shape of a truncated result.** `split_budget` gives half the budget to the head and half to the tail — [utils/string/src/truncate.rs:148-151](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/string/src/truncate.rs#L148).
  - Token mode inserts `…{removed_tokens} tokens truncated…` — [truncate.rs:28-41](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/string/src/truncate.rs#L28).
  - Byte mode inserts `…{removed_chars} chars truncated…` — [truncate.rs:47-54](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/string/src/truncate.rs#L47).
  - The marker sits outside the budget. A variant `truncate_middle_with_marker` exists for hard byte caps that must include the marker — [truncate.rs:56-74](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/string/src/truncate.rs#L56).
  - `formatted_truncate_text` adds a header: `Warning: truncated output (original token count: N)\nTotal output lines: M\n\n` — [utils/output-truncation/src/lib.rs:53-78](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/output-truncation/src/lib.rs#L53).
  - Mixed text, image, and audio outputs are charged in order, and images are kept — [lib.rs:193-202](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/output-truncation/src/lib.rs#L193).
- **MCP output to the model.** The result is prefixed `Wall time: X seconds\nOutput:` and then truncated with `with_serialization_allowance(policy)`. Code Mode keeps the raw result — [core/src/tools/context.rs:261-292](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/context.rs#L261). A byte-bounded `truncate_mcp_tool_result` also exists: it replaces an oversize serialized result with a `Truncated tool output:` text preview, keeps `is_error`, drops structured content, and shrinks the budget iteratively to absorb JSON escaping — [utils/output-truncation/src/lib.rs:97-160](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/output-truncation/src/lib.rs#L97).
- **Error details** have their own fixed budget: 256 bytes per detail and 512 bytes total per fragment (`ErrorContextBudget`) — [lib.rs:21-46](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/output-truncation/src/lib.rs#L21).
- **Full output is not saved for the model to fetch later.**
  - Unified exec keeps at most 1 MiB, head plus tail (section 3).
  - Durable rollouts cap each command's `aggregated_output` at `PERSISTED_COMMAND_OUTPUT_MAX_BYTES = 64 KiB` with the marker `"... command output truncated for persistence ..."`. MCP results and errors are capped at 64 KiB as well — [rollout/src/policy.rs:20-28](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/rollout/src/policy.rs#L20), [policy.rs:269-284](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/rollout/src/policy.rs#L269).
  - `ExecCommandEnd` events are "Transient, non-durable" — [policy.rs:177-181](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/rollout/src/policy.rs#L177).
  - Logging uses a separate budget: "The telemetry budget must not inherit the model's output-token limit" — [core/src/tools/context.rs:497-503](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/context.rs#L497).

### Inferences
- The effective default history budget is 10,000 tokens × 1.2 = 12,000 estimated tokens, about 48,000 bytes, per tool output for current OpenAI models.
- Codex never writes a spill file and never gives the model a handle to the full output. Truncation is final, and the model can only re-run with a narrower command. A harness that wants a "full output saved to path" design would be departing from Codex.
- Keeping the policy as model metadata (bytes vs tokens) lets the server tune truncation per model without a client release. The user override keeps the mode and changes only the size.

### Gaps
- I did not verify whether any shipped model uses `mode: bytes` today. All entries in the bundled catalog use tokens. The remote `/models` catalog may differ.

## 3. Shell / exec (unified exec and the legacy one-shot path)

### Takeaway
The default is unified exec: feature `unified_exec` is Stable and default-on, and every model's `shell_type` maps to `UnifiedExec`. `exec_command` runs a command (PTY when `tty: true`), waits up to `yield_time_ms` (default 10 s, clamped to 250 ms–30 s), and returns either an exit code or a numeric session ID. `write_stdin` writes or polls. An empty poll waits 5 s–`background_terminal_max_timeout` (default 300 s). Up to 64 processes are kept, with LRU pruning that protects the 8 most recent. Each process keeps a 1 MiB head/tail buffer. Model output defaults to 10,000 tokens via `max_output_tokens`, which can only lower the model's truncation policy. A one-shot `exec_command` with `timeout_ms` (default 10 s; the process is killed on timeout and reports exit code 124) is used only when managed requirements disable unified exec.

### Cited Findings
- **Constants:**
  - `MIN_YIELD_TIME_MS = 250`
  - `WINDOWS_INITIAL_EXEC_YIELD_TIME_FLOOR_MS = 10_000`
  - `MIN_EMPTY_YIELD_TIME_MS = 5_000`
  - `MAX_YIELD_TIME_MS = 30_000`
  - `DEFAULT_MAX_BACKGROUND_TERMINAL_TIMEOUT_MS = 300_000`
  - `DEFAULT_MAX_OUTPUT_TOKENS = 10_000`
  - `UNIFIED_EXEC_OUTPUT_MAX_BYTES = 1 MiB`
  - `UNIFIED_EXEC_OUTPUT_MAX_TOKENS = 1 MiB/4`
  - `MAX_UNIFIED_EXEC_PROCESSES = 64`
  - Source: [core/src/unified_exec/mod.rs:69-78](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/mod.rs#L69).
- **Clamps.**
  - `clamp_yield_time` clamps the initial `exec_command` yield to [250, 30,000] ms, with a 10 s floor on Windows. `resolve_max_tokens` defaults to 10,000 — [unified_exec/mod.rs:212-223](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/mod.rs#L212).
  - In `write_stdin`, a non-empty write is capped at 30 s. An empty poll is clamped to [5,000, `max_write_stdin_yield_time_ms`]. The comment: "Empty polls use configurable background timeout bounds. Non-empty writes keep a fixed max cap so interactive stdin remains responsive" — [unified_exec/process_manager.rs:1155-1163](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/process_manager.rs#L1155).
  - The manager raises the configured maximum to at least 5,000 — [mod.rs:168-176](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/mod.rs#L168).
- **Argument defaults.**
  - `exec_command` `yield_time_ms` defaults to 10,000. `write_stdin` `yield_time_ms` defaults to 250. `tty` defaults to false. `timeout_ms` and `max_output_tokens` are optional — [core/src/tools/handlers/unified_exec.rs:67-120](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/unified_exec.rs#L67).
- **Model-facing descriptions state the limits:**
  - `max_output_tokens`: "Output token budget. Defaults to 10000 tokens; larger requests may be capped by policy."
  - `yield_time_ms`: "Wait before yielding output. Defaults to 10000 ms; effective range is 250-30000 ms."
  - `write_stdin`: "Non-empty writes default to 250 ms and cap at 30000 ms; empty polls wait 5000-300000 ms by default."
  - `chars`: "Defaults to empty, which polls without writing."
  - Source: [core/src/tools/handlers/shell_spec.rs:19-30](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/shell_spec.rs#L19), [shell_spec.rs:36-41](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/shell_spec.rs#L36), [shell_spec.rs:114-150](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/shell_spec.rs#L114).
- **Model-provided `max_output_tokens` can only reduce the budget.** `model_output_policy()` uses `Tokens(resolve_max_tokens(max_output_tokens))` only if its byte budget is smaller than the model's `truncation_policy`; otherwise it keeps the model policy — [core/src/tools/context.rs:584-591](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/context.rs#L584).
- **Output shape.** The header lines are `Chunk ID: …`, `Wall time: X seconds`, `Process exited with code N` or `Process running with session ID N`, `Original token count: N`, then `Output:` — [context.rs:601-625](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/context.rs#L601). `response_text` shrinks the output policy in a loop so that header + output fits the ×1.2 history budget and history "does not truncate an already-truncated output a second time" — [context.rs:627-650](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/context.rs#L627). The JSON output schema has `chunk_id, wall_time_seconds, exit_code, session_id, original_token_count, output` — [shell_spec.rs:204-236](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/shell_spec.rs#L204).
- **1 MiB HeadTailBuffer** is "A capped buffer that preserves a stable prefix ('head') and suffix ('tail'), dropping the middle once it exceeds the configured maximum ... 50% ... head and 50% ... tail" — [utils/head-tail-buffer/src/lib.rs:1-20](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/head-tail-buffer/src/lib.rs#L1). Live UI output deltas are capped at 8,192 bytes per event (`UNIFIED_EXEC_OUTPUT_DELTA_MAX_BYTES`) — [core/src/unified_exec/async_watcher.rs:33-41](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/async_watcher.rs#L33).
- **Process cap and pruning.** At 64 processes, Codex prunes the least-recently-used process. It prefers exited processes, protects the 8 most recently used, and never prunes a process whose interaction lock is held. The cap is described as "soft" — [process_manager.rs:1851-1918](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/process_manager.rs#L1851).
- **`background_terminal_max_timeout`**: "Maximum poll window for background terminal output (`write_stdin`), in milliseconds. Default: `300000` (5 minutes)" — [config_toml.rs:357-359](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L357).
- **Which path is default.**
  - `Feature::UnifiedExec` (key `unified_exec`): Stage::Stable, `default_enabled: true`. `unified_exec_tty` is also default-on — [features/src/lib.rs:1359-1370](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/features/src/lib.rs#L1359).
  - `ConfigShellToolType` has only `UnifiedExec` (aliases `default`, `local`, `shell_command`) and `Disabled` — [protocol/src/openai_models.rs:335-339](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/protocol/src/openai_models.rs#L335).
  - If the feature is off, Codex registers `ExecCommandHandler::one_shot`. The comment: "Managed requirements are the only configuration path that can keep unified exec disabled" — [core/src/tools/spec_plan.rs:1532-1540](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/spec_plan.rs#L1532).
- **One-shot / legacy exec.**
  - The one-shot spec rewrites the description to "Runs a command to completion ... terminated on timeout or cancellation and cannot be resumed", removes `tty`/`yield_time_ms`/`session_id`, and adds `timeout_ms` ("Defaults to 10000 ms") — [exec_command.rs:363-390](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/unified_exec/exec_command.rs#L363).
  - The default comes from `DEFAULT_EXEC_COMMAND_TIMEOUT_MS = 10_000` — [preparation.rs:280](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/unified_exec/preparation.rs#L280), [core/src/exec.rs:68](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L68).
  - The only ceiling on model-supplied `timeout_ms` is Instant overflow ("timeout_ms is too large") — [core/src/unified_exec/oneshot.rs:64-68](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/oneshot.rs#L64).
- **What happens on timeout (legacy `exec.rs`).**
  - The process group is killed with SIGKILL via `kill_child_process_group`, and the exit status is synthesized as 128+64 — [exec.rs:1008-1016](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L1008).
  - It is then mapped to `exit_code = EXEC_TIMEOUT_EXIT_CODE (124)` and `Err(SandboxErr::Timeout{output})` — [exec.rs:70-75](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L70), [exec.rs:778-806](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L778).
  - The model receives the formatted captured output as a tool error — [core/src/tools/events.rs:423-429](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/events.rs#L423). The UI shows "error: command timed out after N ms" — [protocol/src/error.rs:1132-1138](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/protocol/src/error.rs#L1132).
  - Cancellation, by contrast, sends SIGTERM to the group and waits for `CANCELLATION_TERMINATION_GRACE_PERIOD` before SIGKILL — [exec.rs:1017-1046](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L1017).
  - Pipe drain is bounded by `IO_DRAIN_TIMEOUT_MS = 2_000`, so grandchildren holding the pipes cannot hang the agent. Legacy output is hard-capped at 1 MiB (`DEFAULT_OUTPUT_BYTES_CAP`) "so a single runaway command cannot OOM the process". Live deltas are capped at 10,000 events per call — [exec.rs:81-98](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L81), [utils/pty/src/lib.rs:39](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/pty/src/lib.rs#L39).
- **Sandbox-denial snippets** are formatted with `TruncationPolicy::Tokens(UNIFIED_EXEC_OUTPUT_MAX_TOKENS)` — [core/src/unified_exec/process.rs:410-418](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/process.rs#L410).

### Inferences
- The design separates three things: how long the tool call blocks (yield, bounded at 30 s), how long a process may live (no wall-clock limit; it is bounded by the 64-process LRU and session end), and how much output reaches the model (the token policy). Background commands therefore never hit a "timeout". The model polls with empty `write_stdin` calls.
- The user can set only the empty-poll maximum (`background_terminal_max_timeout`). The yield bounds, process count, and buffer size are fixed safety bounds.

### Gaps
- I found no explicit idle timeout for an abandoned unified-exec session other than pruning and turn or session teardown (`terminate_all_processes`). I did not trace thread unload behavior in detail.

## 4. File reading, apply_patch, and search tools

### Takeaway
Codex has no built-in `read_file`, `list_dir`, or `grep` tool. File reading goes through the shell and is bounded by the exec output policy. `apply_patch` has no size caps. The built-in search-like tool is `tool_search` (deferred tool discovery), which returns 8 results by default.

### Cited Findings
- The handler directory has apply_patch, view_image, tool_search, mcp_resource, unified_exec, sleep, and others, but no read_file or grep handler — [core/src/tools/handlers/](https://github.com/openai/codex/tree/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers). The only `"read_file"` string in core is in MCP tests and an extension-tool name list — [core/src/tools/handlers/extension_tools.rs:125](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/extension_tools.rs#L125).
- A search for MAX/LIMIT constants in `apply-patch/src` found none (my grep).
- `TOOL_SEARCH_DEFAULT_LIMIT = 8`, and `limit` must be > 0 — [tools/src/tool_discovery.rs:6](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/tools/src/tool_discovery.rs#L6), [core/src/tools/handlers/tool_search.rs:253-258](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/tool_search.rs#L253). `MAX_TOOL_SEARCH_SOURCE_DESCRIPTION_BYTES = 512 KiB` — [tool_search_spec.rs:8](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/tool_search_spec.rs#L8).
- **Images (view_image and prompt images).** These are fixed safety bounds — [utils/image/src/lib.rs:24-35](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/image/src/lib.rs#L24):
  - Resize to `MAX_DIMENSION = 2048` px.
  - `MAX_PROMPT_IMAGE_INPUT_BYTES = 1 GiB`, described as a "high sanity guard against pathological inputs".
  - `MAX_SANITIZED_IMAGE_BYTES = 79 MiB`.
  - Image cache 64 MiB.
  - Decoded pixels capped at 10,240,000 — [utils/image/src/sanitizer.rs:23](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/image/src/sanitizer.rs#L23).
- **Filesystem walk caps** (used by the exec-server filesystem API): `MAX_WALK_DEPTH = 64`, `MAX_WALK_DIRECTORIES = 10_000`, `MAX_WALK_ENTRIES = 50_000`, `MAX_WALK_RESPONSE_BYTES = 4 MiB` — [file-system/src/lib.rs:53-59](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/file-system/src/lib.rs#L53).
- **Sleep tool**: `MAX_SLEEP_DURATION_MS = 12 h` — [core/src/tools/handlers/sleep.rs:29](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/sleep.rs#L29).
- **History.** Older non-codex model prompts hard-coded "Read files in chunks with a max chunk size of 250 lines" and "Command line output will be truncated after 10 kilobytes or 256 lines". These were removed in PR #7941 on 2025-12-12 because they contradicted `tool_output_token_limit` — [GitHub issue #7867](https://github.com/openai/codex/issues/7867).

### Inferences
- Codex does all reads through the shell, so one output-budget mechanism covers reads, greps, and builds. The lesson from #7867: do not repeat numeric limits in the system prompt, because they drift from the configured limit.

### Gaps
- I did not check whether `apply_patch` input size is limited indirectly, for example by the Responses message cap (`MAX_RESPONSE_MESSAGE_BYTES = 15 MiB`, [codex-api/src/common.rs:36-37](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-api/src/common.rs#L36)).

## 5. Provider: retries, timeouts, backoff, max output tokens

### Takeaway
Each `[model_providers.<id>]` entry has four transport knobs: `request_max_retries` (default 4), `stream_max_retries` (default 5), `stream_idle_timeout_ms` (default 300,000), and `websocket_connect_timeout_ms` (default 15,000). Both retry counts are silently capped at 100. HTTP retries use 200 ms exponential backoff with ±10% jitter, retry 5xx and transport errors, and do not retry 429. Server `Retry-After` overrides the backoff timing but not the retry count. There is no total request timeout, only the stream idle timeout. With the stable `unbounded_connection_retries` feature (default on), pure connection failures retry indefinitely with 5 s→60 s backoff. Codex does not send `max_output_tokens` on sampling requests, and only the Responses wire API exists. Chat Completions support was removed.

### Cited Findings
- **Constants:** `DEFAULT_STREAM_IDLE_TIMEOUT_MS = 300_000`, `DEFAULT_STREAM_MAX_RETRIES = 5`, `DEFAULT_REQUEST_MAX_RETRIES = 4`, `DEFAULT_WEBSOCKET_CONNECT_TIMEOUT_MS = 15_000`, `MAX_STREAM_MAX_RETRIES = 100` ("Hard cap for user-configured `stream_max_retries`"), `MAX_REQUEST_MAX_RETRIES = 100` — [model-provider-info/src/lib.rs:75-84](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L75).
- **Field docs:** `request_max_retries` "Maximum number of times to retry a failed HTTP request"; `stream_max_retries` "Number of times to retry reconnecting a dropped streaming response"; `stream_idle_timeout_ms` "Idle timeout ... before treating the connection as lost"; `websocket_connect_timeout_ms` — [lib.rs:218-227](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L218).
- **Effective getters** `unwrap_or(DEFAULT).min(MAX)` for retries and `unwrap_or(DEFAULT)` for timeouts. No error is raised above 100 — [lib.rs:558-584](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L558).
- **HTTP retry policy:** `ApiRetryConfig { max_attempts: request_max_retries, base_delay: 200ms, retry_429: false, retry_5xx: true, retry_transport: true }` — [lib.rs:514-520](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L514). `backoff()` is base × 2^(attempt-1) × jitter[0.9, 1.1], and a `Retry-After` delay is used instead when present. `ResponseTooLarge`, `Policy`, and `Build` errors are not retried — [codex-client/src/retry.rs:22-51](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-client/src/retry.rs#L22), [retry.rs:88-110](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-client/src/retry.rs#L88).
- **Stream-level retries** (sampling and compaction) use `stream_max_retries`. Remote compaction after a turn is capped at `MAX_POST_TURN_REMOTE_COMPACTION_RETRIES = 2`. When retries run out, Codex may fall back from WebSockets to HTTPS and reset the count — [core/src/responses_retry.rs:32-35](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/responses_retry.rs#L32), [responses_retry.rs:177-200](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/responses_retry.rs#L177). The delay is `err.retry_delay()`: server-directed for overload, 429 retry-limit, and capacity errors; otherwise `backoff(retry_count)` = 200 ms doubling ±10% — [protocol/src/error.rs:518-584](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/protocol/src/error.rs#L518), [async-utils/src/backoff.rs:7-17](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/async-utils/src/backoff.rs#L7). Many errors are never retried, including ContextWindowExceeded, QuotaExceeded, UsageLimitReached, InvalidRequest, and Sandbox — [error.rs:531-576](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/protocol/src/error.rs#L531). The module comment: "Server advice controls timing without extending configured retry limits" — [responses_retry.rs:1-4](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/responses_retry.rs#L1).
- **Unbounded connection retries.** With `Feature::UnboundedConnectionRetries` (Stable, default true), `ConnectionFailed` errors on user turns retry without limit. The delay starts at 5 s and doubles up to 60 s, with the message "Reconnecting... waiting for network". This is not applied to post-turn work, internal sessions, or Bedrock — [responses_retry.rs:148-176](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/responses_retry.rs#L148), [features/src/lib.rs:1831-1836](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/features/src/lib.rs#L1831).
- **No total request timeout.** The client builder sets only `connect_timeout` when configured — [http-client/src/client_builder.rs:418-419](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/http-client/src/client_builder.rs#L418). The only provider-level time knobs are the stream idle timeout and the websocket connect timeout — [core/src/client.rs:1733-1736](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/client.rs#L1733). This was established by a grep for `.timeout(` in codex-api, codex-client, and core client; only the file-upload endpoints set a fixed 60 s / 5 min timeout — [codex-api/src/files.rs:20-25](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-api/src/files.rs#L20).
- **Max output tokens.** The only `max_output_tokens` in codex-api is on the standalone web-search endpoint (`Some(2500)`) — [codex-api/src/endpoint/search.rs:212](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-api/src/endpoint/search.rs#L212). Sampling requests leave it unset.
- **Wire APIs.** `WireApi` has only `Responses` — [model-provider-info/src/lib.rs:122-126](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L122). `wire_api = "chat"` now errors with "is no longer supported" — [lib.rs:115](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L115). Built-in providers are openai, amazon-bedrock, amazon-bedrock-runtime, gcp, ollama, and lmstudio (IDs reserved) — [config/src/config_toml.rs:68-75](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L68). I found no Anthropic-style wire API.
- **Outgoing message cap.** `MAX_RESPONSE_MESSAGE_BYTES = 15 MiB` ("Maximum outgoing Responses message size for attaching optional tool observations") — [codex-api/src/common.rs:36-37](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-api/src/common.rs#L36).
- The official config reference lists the same defaults: request_max_retries 4, stream_max_retries 5, stream_idle_timeout_ms 300000 — [learn.chatgpt.com config reference](https://learn.chatgpt.com/docs/config-file/config-reference) (redirected from developers.openai.com/codex/config-reference).

### Inferences
- Retry counts are user-tunable but capped at 100 so a typo cannot loop forever. Pure connectivity loss is a separate, explicitly unbounded case gated by a feature flag. Agk could copy this split: bounded retries for errors, unbounded with capped backoff for "no network".
- Codex relies on the model's own output limit and never sets `max_output_tokens`. A harness that targets Anthropic must set `max_tokens`, so Codex is no guide there.

### Gaps
- Codex supports no Anthropic or Chat Completions provider, so the "how max output tokens are set for Chat/Anthropic" question has no answer in this codebase.

## 6. MCP limits

### Takeaway
Per server: `startup_timeout_sec` (code default 30 s; `startup_timeout_ms` is an accepted alias), `tool_timeout_sec` (code default 300 s), `tool_input_schema_max_bytes` (default 5,000 bytes), per-tool `output_token_limit`, `enabled_tools`/`disabled_tools`, `required`, and `startup_readiness`. Globally, `mcp_optional_startup_grace_ms` (default 1,000; 0 = wait for each server's own startup timeout). Oversize input schemas are compacted best-effort, not rejected: descriptions are stripped first, then definitions dropped, then deep objects collapsed below depth 3, then compositions pruned. Timeouts combine as stricter-wins (`min`).

### Cited Findings
- **Code defaults:** `DEFAULT_STARTUP_TIMEOUT = 30s`, `DEFAULT_TOOL_TIMEOUT = 300s` — [codex-mcp/src/rmcp_client.rs:127-128](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/rmcp_client.rs#L127). They apply when unset — [codex-mcp/src/connection_manager.rs:607-614](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/connection_manager.rs#L607). The official config reference still says "Override the default 10s startup timeout" and "Override the default 60s per-tool timeout" — [learn.chatgpt.com config reference](https://learn.chatgpt.com/docs/config-file/config-reference). The 300 s tool default is confirmed by release rust-v0.141.0 (18 Jun): "[mcp] Increase default tool timeout to 300 seconds" (#28234) — [GitHub release rust-v0.141.0](https://github.com/openai/codex/releases/tag/rust-v0.141.0). **The documentation conflicts with the source; the source is authoritative for this snapshot.**
- **Config fields:** `startup_timeout_sec` ("Startup timeout in seconds for initializing MCP server & initially listing tools"), `tool_timeout_sec` ("Default timeout for MCP tool calls initiated via this server"), both parsed from f64 seconds — [config/src/mcp_types.rs:275-285](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L275). `startup_timeout_ms` is accepted, and `startup_timeout_sec` wins if both are set — [mcp_types.rs:513-519](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L513).
- **Timeout composition.** The effective tool timeout is `min(server tool_timeout, requested_timeout)` when both exist — [codex-mcp/src/binding.rs:466-471](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/binding.rs#L466). A startup timeout produces an actionable error: "MCP client for `{server}` timed out after N seconds. Add or adjust `startup_timeout_sec` in your config.toml" — [codex-mcp/src/connection_manager/startup.rs:139](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/connection_manager/startup.rs#L139).
- **Optional startup grace.** `DEFAULT_OPTIONAL_MCP_STARTUP_GRACE = 1s` — [codex-mcp/src/mcp/mod.rs:238](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/mcp/mod.rs#L238). Non-required servers get one shared deadline while the initial tool catalog is built. If a server is not ready, its cached tools (if any) are used, or it is omitted ("omitting pending optional MCP server"). When the grace is 0, Codex waits for the client — [codex-mcp/src/connection_manager/tool_catalog.rs:409-452](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/connection_manager/tool_catalog.rs#L409). Made configurable in v0.151.0 (#41199) — [GitHub release rust-v0.151.0](https://github.com/openai/codex/releases/tag/rust-v0.151.0).
- **Input schema size.** `tool_input_schema_max_bytes`: "UTF-8 byte threshold for compacting each ordinary MCP tool input schema. Defaults to 5,000 bytes ... Larger limits preserve more parameter descriptions" — [mcp_types.rs:448-453](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L448). The implementation is `DEFAULT_COMPACT_TOOL_SCHEMA_BYTES = 5_000`, `MAX_COMPACT_TOOL_SCHEMA_DEPTH = 3`. It is "best-effort rather than a hard cap" and runs passes while still over budget: `strip_schema_descriptions → drop_schema_definitions → collapse_deep_schema_objects_from_root → prune_schema_compositions` — [tools/src/json_schema/compaction.rs:16-46](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/tools/src/json_schema/compaction.rs#L16), [tools/src/json_schema.rs:80-95](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/tools/src/json_schema.rs#L80).
- **Per-tool output limit:** see section 2 — [mcp_types.rs:81-98](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L81).
- **Other per-server fields:** `required` (codex exec fails if init fails), `startup_readiness` (live vs cached catalog), `supports_parallel_tool_calls`, `enabled_tools`, `disabled_tools` — [mcp_types.rs:243-297](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/mcp_types.rs#L243).
- **Codex Apps reconnect backoff** is fixed at 1 s initial and 30 s max — [codex-mcp/src/rmcp_client.rs:130-131](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/rmcp_client.rs#L130). Plugin provenance notes are capped at 1,024 bytes — [rmcp_client.rs:121-122](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-mcp/src/rmcp_client.rs#L121).

### Inferences
- Schema budgets are applied by compaction, not rejection. That keeps tools usable while bounding prompt cost. For agk this means a lossy ladder (descriptions → defs → depth → unions) plus a per-server override.
- The docs/code mismatch on startup and tool timeouts shows that duplicated documentation drifts. Generating docs from the doc comments (as config.schema.json does) is the safer pattern.

### Gaps
- I could not find which release changed the startup default from 10 s to 30 s. Third-party sources only mention that v0.118.0 "increased the MCP startup timeout for local servers" without a number (search snippet only, unverified).

## 7. Compaction and context window

### Takeaway
The context window comes from model metadata and can be overridden (clamped to `max_context_window`). The auto-compact limit defaults to 90% of the context window. A configured `model_auto_compact_token_limit` is `min`'d with that 90% in `total` scope but used as-is in `body_after_prefix` scope. A hard cap at `effective_context_window_percent` (default 95%) of the window always forces compaction. Optional turn-end compaction triggers at a configurable percentage (0 = off). After compaction, retained user messages are capped at 20,000 tokens. The summary itself is bounded only by the prompt ("Be concise").

### Cited Findings
- **Config fields:** `model_context_window`, `model_auto_compact_token_limit`, `model_auto_compact_token_limit_scope` ("applies to the full context or only to tokens after the carried prefix"), `model_post_turn_compact_threshold_percent` (0–100, 0/omitted disables) — [config/src/config_toml.rs:188-202](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L188).
- `model_context_window` is clamped to the model's `max_context_window`. `model_auto_compact_token_limit` overrides the model's value — [models-manager/src/model_info.rs:20-31](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/models-manager/src/model_info.rs#L20).
- **Limit formulas.** `ModelInfo::auto_compact_token_limit()` = `min(config_limit, context_window*9/10)`, or 90% when no limit is set. `usable_context_window()` = `context_window * effective_context_window_percent / 100`, with a default percent of 95 — [protocol/src/openai_models.rs:597-621](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/protocol/src/openai_models.rs#L597), [openai_models.rs:410-412](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/protocol/src/openai_models.rs#L410).
- **Trigger logic** in `context_window_token_status`:
  - **Total scope:** used tokens are compared with `model_info.auto_compact_token_limit()`.
  - **BodyAfterPrefix scope:** used = active − prefill baseline, compared with `config.model_auto_compact_token_limit` or the model limit.
  - **Full-window cap:** the "model's full context window is a hard cap, independent of the auto-compaction scope" (95%).
  - **Fallback buffer:** an optional token-budget buffer is added to the scope limit.
  - **Turn-end trigger:** fires when post_turn_percent > 0 and (limit reached or active ≥ percent% of the full limit).
  - Source: [core/src/session/context_window.rs:57-123](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/session/context_window.rs#L57).
- **Async compaction threshold** default: `DEFAULT_ASYNC_COMPACTION_THRESHOLD_PERCENT = 65`, configurable through `features.async_compaction.model_async_compact_threshold_percent` — [core/src/config/mod.rs:257](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L257), [mod.rs:3630-3636](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L3630).
- **Bounding after compaction (fixed constants):**
  - `COMPACT_USER_MESSAGE_MAX_TOKENS = 20_000`. The most recent user messages are kept, newest first, until the budget runs out — [core/src/compact.rs:73](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/compact.rs#L73), [compact.rs:757-800](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/compact.rs#L757).
  - Remote compaction v2: `RETAINED_MESSAGE_TOKEN_BUDGET = 64_000` — [core/src/compact_remote_v2.rs:101](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/compact_remote_v2.rs#L101).
  - `MAX_RETAINED_AGENT_MESSAGE_TOKENS = 10_000` — [core/src/compact_pending_input.rs:10](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/compact_pending_input.rs#L10).
  - Outputs that exceed the context are replaced with "Output exceeded the available model context and was truncated" — [core/src/compact_remote_history.rs:19-20](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/compact_remote_history.rs#L19).
- **Summary size:** the prompt asks the model to "Create a handoff summary ..." and to "Be concise, structured, and focused". I found no token cap on the summary — [prompts/templates/compact/prompt.md](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/prompts/templates/compact/prompt.md). The compact prompt can be replaced with `compact_prompt` or `experimental_compact_prompt_file` — [config_toml.rs:288-289](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L288). Template overrides for the token-budget and fallback prompts are capped at 2,000 bytes each — [core/src/config/mod.rs:1337-1339](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L1337).
- The official reference states the scope default is `total` and that turn-end compaction is disabled when omitted or 0 — [learn.chatgpt.com config reference](https://learn.chatgpt.com/docs/config-file/config-reference).

### Inferences
- Codex uses three thresholds: a soft auto-compact limit (90%, user-lowerable in total scope), a hard limit (95%), and an optional earlier turn-end trigger. The configured soft limit cannot exceed 90% in total scope, which is a quiet safety clamp.

### Gaps
- I did not trace whether `model_auto_compact_token_limit` above the window in `body_after_prefix` scope is prevented. The code does not `min` it, but the 95% full-window cap still forces compaction.

## 8. Approvals and auto-review (guardian)

### Takeaway
Human approval prompts have no timeout: I found no Duration or timeout in the approval paths. The automatic reviewer has an overall budget `auto_review.timeout_ms` (default 90,000; 0 = no deadline). A timeout counts as a **denial** (fail closed) and returns model-facing `timeout_instructions`. A circuit breaker interrupts after repeated denials.

### Cited Findings
- `REVIEW_TIMEOUT = 90s` ("Default overall review budget when `auto_review.timeout_ms` is omitted") and `MAX_REVIEW_ATTEMPTS = 3` — [ext/guardian-reviewer/src/lib.rs:93-95](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/ext/guardian-reviewer/src/lib.rs#L93). The config resolver maps 0 to `None` (no deadline) — [core/src/config/mod.rs:5037-5043](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L5037).
- **On timeout:** "Automatic approval review timed out while evaluating the requested approval." The decision is `Denied` and the status `TimedOut` — [ext/guardian-reviewer/src/completion.rs:112-118](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/ext/guardian-reviewer/src/completion.rs#L112). `ReviewDecision::TimedOut` becomes `ToolError::Rejected(model_messages.auto_review().timeout_instructions)` — [core/src/tools/approvals.rs:514-519](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/approvals.rs#L514). In the recorded-tool-call path it maps to `CodexErr::RequestTimeout` — [core/src/guardian/recorded_tool_call.rs:447-450](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/guardian/recorded_tool_call.rs#L447).
- **Circuit breaker (fixed):** at most 3 consecutive denials per turn (1 for cyber), at most 10 recent auto-review denials per turn (1 for cyber), over a window of 50 — [ext/guardian-reviewer/src/circuit_breaker.rs:3-7](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/ext/guardian-reviewer/src/circuit_breaker.rs#L3). `auto_review.circuit_break_action` only controls whether a structured error is included — [config_toml.rs:610-613](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L610).
- **Reviewer context:** `auto_review.conversation_history_max_output_tokens` defaults to 4,000 ("before the standard serialization allowance ... stricter parent tool limits still apply") — [config_toml.rs:619-621](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L619). Fixed evidence caps include `GUARDIAN_MAX_ROOT_MESSAGE_TOKENS = 900` and `MAX_REVIEW_EVIDENCE_BYTES = 4 MiB` — [core/src/guardian/mod.rs:85-90](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/guardian/mod.rs#L85), [ext/guardian-reviewer/src/review_evidence.rs:27-30](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/ext/guardian-reviewer/src/review_evidence.rs#L27).
- **No human-approval timeout:** `rg 'Duration|timeout|sleep'` over `core/src/tools/approvals.rs`, `core/src/session/command_approval.rs`, `core/src/tools/orchestrator.rs`, and the `request_user_input` handlers matched only the `timeout_instructions` string. This is a negative result from my grep — [core/src/tools/approvals.rs](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/approvals.rs).
- In v0.152.0, Guardian message limits were raised: "Automatic approval reviews can keep longer messages and a larger transcript" (#41931) — [GitHub release rust-v0.152.0](https://github.com/openai/codex/releases/tag/rust-v0.152.0).

### Inferences
- The automated approver needs a deadline and must fail closed. A human prompt waits indefinitely and is ended only by cancellation or interrupt.

### Gaps
- The official config reference page I fetched did not show `auto_review.timeout_ms`. Its documented status outside the schema is unclear.

## 9. Project instructions (AGENTS.md)

### Takeaway
`project_doc_max_bytes` defaults to 32 KiB total across all selected environments and files. 0 disables project docs. When a file exceeds the remaining budget, its head is kept and a user-visible warning names the file and the setting. Discovery and reads share a fixed 5-minute deadline.

### Cited Findings
- `DEFAULT_PROJECT_DOC_MAX_BYTES = 32 * 1024`, applied by serde default — [config/src/config_toml.rs:76-84](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L76), [config_toml.rs:346-348](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/config/src/config_toml.rs#L346). `AGENTS_MD_MAX_BYTES`'s comment says larger files "are *silently truncated*" — [core/src/config/mod.rs:283-286](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/config/mod.rs#L283). That comment is stale, because the current loader does warn (next item).
- **Loader behavior.**
  - The budget is skipped entirely for untrusted projects or `project_doc_max_bytes == 0`. `remaining` is shared across environments.
  - An oversize file is cut with `data.truncate(remaining)` (head kept) and the warning "Loaded only {remaining} of {size} bytes from `path` ... under the N-byte project instruction budget. Trim your project instructions to fit the budget. If you need to keep them all, increase `project_doc_max_bytes`."
  - Later files are skipped with a similar warning.
  - `PROJECT_INSTRUCTIONS_TIMEOUT = 5 min`.
  - Source: [core/src/agents_md.rs:57-200](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/agents_md.rs#L57).

### Inferences
- The pattern worth copying is a total budget, not a per-file one, with an actionable warning that names the knob.

### Gaps
- None material.

## 10. Hard-coded limit constants: count and categories

### Takeaway
A rough grep finds about 1,168 non-test `const …(MAX|LIMIT|TIMEOUT|CAP|BUDGET)…:` declarations in codex-rs. Most are in the TUI, core, exec-server, ext, and app-server. Only about 25–30 user-facing config knobs expose limits. The exposed knobs control product tradeoffs (output budget, poll window, doc budget, compaction, MCP timeouts and schema size, provider retries and timeouts, reviewer budget, agent concurrency). The fixed constants are memory, DoS, and correctness bounds.

### Cited Findings
- **Method:** `rg -t rust -g '!*test*' -g '!**/tests/**' -g '!vendor/**' 'const [A-Z_]*(MAX|LIMIT|TIMEOUT|CAP|BUDGET)[A-Z_]*:'` in codex-rs at 640a5d9 returned **1,168** lines.
  - By name: about 788 contain MAX, 236 TIMEOUT, 88 LIMIT, 65 CAP, 21 BUDGET (names can overlap). About 233 are typed `Duration`.
  - Top crates: tui 185, core 143, exec-server 92, ext 89, app-server 57, core-plugins 31, cli 31, codex-mcp 27, network-proxy 24, guardian-context 24, app-server-transport 23, rmcp-client 20.
  - This is my own count. It over-counts metric-name strings that contain those words and under-counts limits whose names lack them, such as `DEFAULT_MAX_OUTPUT_TOKENS`, `IO_DRAIN_TIMEOUT_MS`, and `TOOL_SEARCH_DEFAULT_LIMIT`.
- **Deliberately fixed safety bounds (representative):**
  - Exec retained output 1 MiB, "so a single runaway command cannot OOM the process" — [core/src/exec.rs:81-85](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L81).
  - `IO_DRAIN_TIMEOUT_MS = 2s`, which guards against grandchildren keeping pipes open — [exec.rs:91-98](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/exec.rs#L91).
  - Unified exec yield 250 ms–30 s, 64 processes, 1 MiB buffer, 8 KiB delta events — [unified_exec/mod.rs:69-78](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/mod.rs#L69), [async_watcher.rs:35-41](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/unified_exec/async_watcher.rs#L35).
  - Retry ceilings of 100 — [model-provider-info/src/lib.rs:81-84](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/model-provider-info/src/lib.rs#L81).
  - Connection retry delay capped at 60 s; post-turn compaction retries capped at 2 — [core/src/responses_retry.rs:32-35](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/responses_retry.rs#L32).
  - Error-detail budget of 256/512 bytes — [utils/output-truncation/src/lib.rs:27-29](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/output-truncation/src/lib.rs#L27).
  - Rollout persistence of 64 KiB per command or MCP result — [rollout/src/policy.rs:20-28](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/rollout/src/policy.rs#L20).
  - Image limits (2048 px, 79 MiB, 10.24 MP) — [utils/image/src/lib.rs:24-35](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/utils/image/src/lib.rs#L24).
  - Filesystem walk caps (depth 64, 50k entries, 4 MiB) — [file-system/src/lib.rs:53-59](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/file-system/src/lib.rs#L53).
  - Compaction retention budgets (20k, 64k, 10k tokens) — [core/src/compact.rs:73](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/compact.rs#L73).
  - Guardian circuit breaker 3/10 denials — [circuit_breaker.rs:3-7](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/ext/guardian-reviewer/src/circuit_breaker.rs#L3).
  - Sleep at most 12 h — [sleep.rs:29](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/sleep.rs#L29).
  - Outgoing request at most 15 MiB — [codex-api/src/common.rs:36-37](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/codex-api/src/common.rs#L36).
  - exec-server pending process events capped at 256 / 1 MiB, with 10 s connect and initialize timeouts — [exec-server/src/client.rs:178-187](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/exec-server/src/client.rs#L178).
  - Project-instruction discovery deadline of 5 min — [core/src/agents_md.rs:65](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/agents_md.rs#L65).
  - Schema compaction depth 3 — [tools/src/json_schema/compaction.rs:18](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/tools/src/json_schema/compaction.rs#L18).
- **Exposed (config key → default):**

| Config key | Default |
|---|---|
| `tool_output_token_limit` | model policy, 10k tokens |
| `background_terminal_max_timeout` | 300,000 ms |
| `project_doc_max_bytes` | 32 KiB |
| `model_context_window` | model value |
| `model_auto_compact_token_limit` (+ `_scope`) | 90% of window |
| `model_post_turn_compact_threshold_percent` | 0 (off) |
| `mcp_optional_startup_grace_ms` | 1,000 |
| `mcp_servers.*.startup_timeout_sec` | 30 s |
| `mcp_servers.*.tool_timeout_sec` | 300 s |
| `mcp_servers.*.tool_input_schema_max_bytes` | 5,000 |
| `mcp_servers.*.tools.*.output_token_limit` | (unset) |
| `model_providers.*.request_max_retries` | 4 |
| `model_providers.*.stream_max_retries` | 5 |
| `model_providers.*.stream_idle_timeout_ms` | 300,000 |
| `model_providers.*.websocket_connect_timeout_ms` | 15,000 |
| `auto_review.timeout_ms` | 90,000 |
| `auto_review.conversation_history_max_output_tokens` | 4,000 |
| `agents.max_concurrent_threads_per_session` | 6 / v2 4 |
| `agents.max_depth` | 1 |
| `features.multi_agent_v2.*_wait_timeout_ms` | 10 s / 30 s / 1 h |
| `goals.max_goal_token_budget` | (unset) |
| `thread_unload_delay_secs` | 60 |
| `history.max_bytes` | (unset) |
| `rollout_trace.max_payload_bytes` / `max_bytes` | 64 / 256 MiB |
| `skills.max_context_tokens` | 2% of window, capped at 10k |
| `features.code_mode.default_exec_yield_time_ms` | 30,000 |

  Sources are in sections 1–9 above.
- **Model-controlled limits** (set per call by the model, within fixed bounds): `yield_time_ms`, `max_output_tokens` (can only lower the budget), `timeout_ms` (one-shot), `tool_search.limit` — [shell_spec.rs:19-41](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/codex-rs/core/src/tools/handlers/shell_spec.rs#L19).

### Inferences
- The rule Codex appears to follow: expose a knob when users legitimately disagree about the tradeoff (cost vs completeness, latency vs patience). Keep a constant fixed when exceeding it risks OOM, hangs, runaway loops, or unbounded persistence. When a knob is exposed, it still has a silent ceiling or floor (retries ≤ 100, background poll ≥ 5 s, context ≤ max window, auto-compact ≤ 90%).
- A three-tier hierarchy is visible: model metadata default → user config override → model per-call request that can only tighten. Agk could adopt it directly.

### Gaps
- The 1,168 count is approximate. I did not classify all of them by hand.

## 11. History: limits made configurable over time

### Takeaway
Several limits became configurable or were raised after user complaints:
- `tool_output_token_limit`, with the Codex-model default raised to 10k tokens in v0.60.0, about 4× the old cap.
- Hard-coded "10 KB / 256 lines" prompt text removed in December 2025.
- MCP default tool timeout raised to 300 s in v0.141.0 (June 2026).
- Optional MCP startup grace made configurable in v0.151.0 (Aug 2026).
- Per-tool MCP `output_token_limit` added in v0.152.0 (Sep 2026).

### Cited Findings
- Issue #7867 (opened 2025-12-11) quotes maintainer aibrahim-oai in #6426: in v0.60.0 "we pumped the default for Codex models to 10k tokens. Almost 4x the previous limit." It reports that non-codex model prompts still said output "will be truncated after 10 kilobytes or 256 lines", which made models chunk reads needlessly. The fix was PR #7941 "Remove truncation details", merged 2025-12-12 — [GitHub issue #7867](https://github.com/openai/codex/issues/7867).
- rust-v0.141.0 (18 Jun): "[mcp] Increase default tool timeout to 300 seconds" (#28234). It also bounded prompt-image caching to 64 MiB (#28294) — [release rust-v0.141.0](https://github.com/openai/codex/releases/tag/rust-v0.141.0).
- rust-v0.151.0 (29 Aug): "Added a configurable grace period for discovering tools from optional MCP servers" (#41199) — [release rust-v0.151.0](https://github.com/openai/codex/releases/tag/rust-v0.151.0).
- rust-v0.152.0 (1 Sep):
  - "Individual MCP tools support an `output_token_limit` setting, with consistent truncation across session resumes" (#41421).
  - "Let the history backend enforce tool output budgets" (#41260).
  - Guardian message limits raised (#41931).
  - Configurable `thread/shellCommand` timeouts for app-server clients, including deadlines longer than one hour (#41384).
  - Source: [release rust-v0.152.0](https://github.com/openai/codex/releases/tag/rust-v0.152.0).
- A third-party write-up describes v0.152.0's per-tool limit as taking precedence over the global `tool_output_token_limit` for that tool. This matches the source behavior in section 2 — [codex.danielvaughan.com v0.152.0 post](https://codex.danielvaughan.com/2026/09/01/codex-cli-v0152-stable-per-tool-mcp-output-limits-app-server-timeouts-compaction-fixes/) (secondary).
- `CHANGELOG.md` in the repo only points to the releases page and has an "Unreleased" stub — [CHANGELOG.md](https://github.com/openai/codex/blob/640a5d9e2442628656617620ff45059c2c2aacc2/CHANGELOG.md).

### Inferences
- The progression runs from fixed small caps, to a global knob with a bigger default, to per-tool knobs. The data model was built to allow that: per-model metadata plus override plus per-tool `min` merge.

### Gaps
- The local clone is shallow, so I could not see git history for when the MCP startup default moved from 10 s to 30 s, when `request_max_retries`/`stream_max_retries` gained the 100 ceiling, or when `auto_review.timeout_ms` was added. I did not fetch the v0.60.0 release notes or issue #6426 directly; the 10k/4× claim is quoted second-hand via #7867.
