# AGK

AGK is a Rust workspace for building and hosting agents. Agenkit provides the runtime, model providers, typed flows, and client-safe streams. Agenkitty builds on it with agent specifications, skills, tool policy, and a local command-line runner.

The workspace builds independently from Pocopine. Use `agk` for the runtime, `agk-core` for shared contracts, and `agk-anthropic`, `agk-oai`, or `agk-qwen` for providers. The `agenkitty` package provides the `agk` executable.

## Get started

```sh
cargo run --locked -p agk --example summarize
cargo run --locked -p agenkitty --bin agk
```

The summary example uses a mock model and needs no API key. See the [Agenkit guide](docs/guides/agenkit/README.md) for runtime setup and the [Qwen example](examples/agenkitty-qwen/README.md) for running the `agk` CLI with a provider.

In a terminal, `agk` opens the launcher on first use. Use ↑/↓ to choose TUI, MCP, ACP, or command help, Space to remember the choice, and Enter to open it. Use `agk launcher` to choose again. The TUI opens directly with `agk tui`. Type `/` for commands or press Ctrl+P to search them, including during a turn. `/accounts` shows configured providers and their key status. Use `/skills` and `/mcp` to browse the active session’s available skills and MCP tools and add a selection to the draft. Use `/attach` to manage workspace images for a model that accepts them.

`/model` focuses your most-used available model based on completed TUI turns and lists up to six recent models. Use **Show older models** to browse the rest, or type to search every model the session offers. Model history is shared across workspaces and survives a restart.

Scroll with the mouse wheel or PgUp/PgDn. The transcript stays anchored while you read older output. Use Ctrl+Home for the first row and Ctrl+End or **Jump to latest** to follow the live turn again. Click a tool row to inspect it, or use F4, ↑/↓, and Enter. Press Ctrl+T for the detailed transcript, `/` to find text in it, and Ctrl+Shift+C to copy a mouse selection through a terminal that supports clipboard writes. Use `/diff` to review captured file changes.

From the composer, press Ctrl+C once to interrupt any running turn and see the quit hint. Press it again within one second to quit, or use `/quit` directly.

The TUI shows displayable thought summaries from supported Gemini models as a temporary inline status. Running tools animate on their own transcript rows. ACP clients can request displayable summaries by starting `agk acp --provider gemini --thought-summaries`.

`/mcp` groups available tools by server. Type to filter by server, tool, or description. The transcript displays shortened tool invocations, MCP result previews, and tool errors. Inline and display LaTeX math in assistant Markdown use Unicode terminal notation.

The TUI remembers model, reasoning effort, and permission selections as defaults for new sessions in the same workspace. Explicit CLI settings take precedence. Use `/resume` to reopen an existing conversation with its saved session settings.

In `/accounts`, select a provider and press **k** to add or replace its API key. AGK remembers keys in the OS keyring for TUI, ACP, and headless runs. Use `agk auth status` to check saved keys and `agk auth remove <provider>` to remove one. See [provider credentials](docs/guides/agenkit/session-interfaces.md#provider-credentials) for endpoint scoping and headless setup.

New sessions start in Auto permission mode. Ordinary edits inside the workspace can proceed under the workspace policy. Commands, sensitive edits, and other restricted actions use the existing approval rules. When a tool asks for approval, use arrows and Enter or click a decision in the review panel. Use Shift+Tab to cycle Auto, Manual, and Read only, or open `/permissions` for all modes. The reasoning picker and model list use the live provider registry. Hosts can supply their own price file and opt into Models.dev metadata. See the [model registry guide](docs/guides/agenkit/model-registry.md).

Use `agk run --format stream-jsonl` for a headless turn, `agk acp` for an ACP client, or `agk mcp` to serve read-only session and model discovery over MCP. The [session guide](docs/guides/agenkit/session-interfaces.md) covers shared session IDs and client configuration.

New TUI, ACP, and headless sessions enable JavaScript Code Mode by default. The model can use `code.run` to search the workspace, read the matching files, and return a compact JSON result in one tool request. The transcript shows the individual calls under Code Mode with their own arguments and status.

Each script runs in a fresh, bounded interpreter. It can call the session's permitted `fs.search`, `fs.read`, and `fs.list` tools through the same permission checks as direct tool calls. The interpreter exposes no shell, network, or direct filesystem APIs. Use `--no-code-mode` when starting a session to disable it. When specifying `--tools`, include `code.run` explicitly if you want it available. Resumed sessions use their saved tool selection under the current workspace policy.

## Model catalogue

`agk models --provider openrouter` prints JSON with model metadata and a `newer` list for each entry. Add `--all` for the provider's full list, newest first, or `--table` for a terminal-width table. Use `--refresh` to fetch and save now, with counts, new IDs, and source failures on stderr. Add a missing provider key with `agk auth set <provider>`.

AGK saves provider lists under `models/` in `AGK_CACHE_DIR`, an absolute `$XDG_CACHE_HOME/agk`, or `~/.cache/agk`. On Windows, the default is `%LOCALAPPDATA%\agk\cache`. A saved list can supply model metadata offline. The TUI can show a newer-model notice once per selected model per day.

Price files are checked in order from `--model-prices PATH` to `AGK_MODEL_PRICES`, then `prices.toml` and `prices.json` in the AGK config directory. Opt into the community feed with `--models-dev` or `AGK_MODELS_DEV=1`. See the [model registry guide](docs/guides/agenkit/model-registry.md).

## Host integration

The host authenticates the caller and supplies an AGK `Principal` through `.principal(...)` or `with_principal`. Public flows expose redacted events through `PublicFlowStream` and report client-safe failures through `PublicFlowError`. The host maps these types to its own transport. The [streaming guide](docs/guides/agenkit/streaming-and-secrets.md) covers visibility and reasoning controls.

AGK emits structured events on `agk.trace` and operational logs on `agk.log`. Run and step spans use the `agk.ai.*` namespace.

## Development

Install ast-grep with `npm install --global @ast-grep/cli@0.43.0`. CI uses the same version.

```sh
cargo fmt --all -- --check
ast-grep test
ast-grep scan
cargo clippy --workspace --all-features --all-targets --locked -- -D warnings
cargo clippy --workspace --all-features --all-targets --locked --target wasm32-unknown-unknown -- -D warnings
cargo test --workspace --all-features --locked
```

See [AGENTS.md](AGENTS.md#rust-safety) for the workspace's Rust safety rules.

Agents and providers run on the host. The shared contract crates also compile for WebAssembly. The workspace uses the MIT or Apache-2.0 license. The original Pocopine RFCs in `rfcs/` document the design before extraction.
