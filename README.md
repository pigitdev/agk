# Snout

Snout is [PiGit](https://pigit.dev)'s coding agent for the terminal. Run `snout` in a repository to work in the TUI, `snout run` for a single headless turn, or `snout acp` to connect an editor.

This repository also holds the Rust libraries Snout is built on. Use `snout` for the runtime, `snout-core` for shared contracts, and `snout-anthropic`, `snout-oai`, or `snout-qwen` for providers. The `snout-cli` package adds agent specifications, skills and tool policy, and provides the `snout` executable. The workspace builds independently from Pocopine.

Snout was called AGK before. The `agk` command, `AGK_*` environment variables, and existing settings folders keep working. Project settings stay in `.agenkitty/`, and saved sessions and API keys carry over. The libraries, their `Agenkit` types, the `agk.log` and `agk.trace` log names, and the ACP extension names now say Snout too.

## Get started

```sh
cargo run --locked -p snout --example summarize
cargo run --locked -p snout-cli --bin snout
```

The summary example uses a mock model and needs no API key. See the [runtime guide](docs/guides/snout/README.md) for runtime setup and the [Qwen example](examples/snout-qwen/README.md) for running the `snout` CLI with a provider.

In a terminal, `snout` opens the launcher on first use. Use ↑/↓ to choose TUI, MCP, ACP, or command help, Space to remember the choice, and Enter to open it. Use `snout launcher` to choose again. The TUI opens directly with `snout tui`. Type `/` for commands or press Ctrl+P to search them, including during a turn. `/accounts` shows configured providers and their key status. Use `/skills` and `/mcp` to browse the active session’s available skills and MCP tools and add a selection to the draft. Use `/attach` to manage workspace images for a model that accepts them.

`/model` focuses your most-used available model based on completed TUI turns and lists up to six recent models. Use **Show older models** to browse the rest, or type to search every model the session offers. Model history is shared across workspaces and survives a restart.

Scroll with the mouse wheel or PgUp/PgDn. The transcript stays anchored while you read older output. Use Ctrl+Home for the first row and Ctrl+End or **Jump to latest** to follow the live turn again. Click a tool row to inspect it, or use F4, ↑/↓, and Enter. Press Ctrl+T for the detailed transcript, `/` to find text in it, and Ctrl+Shift+C to copy a mouse selection through a terminal that supports clipboard writes. Use `/diff` to review captured file changes.

From the composer, press Ctrl+C once to interrupt any running turn and see the quit hint. Press it again within one second to quit, or use `/quit` directly.

The TUI shows displayable thought summaries from supported Gemini models as a temporary inline status. Running tools animate on their own transcript rows. ACP clients can request displayable summaries by starting `snout acp --provider gemini --thought-summaries`.

`/mcp` groups available tools by server. Type to filter by server, tool, or description. The transcript displays shortened tool invocations, MCP result previews, and tool errors. Inline and display LaTeX math in assistant Markdown use Unicode terminal notation.

The TUI remembers model, reasoning effort, and permission selections as defaults for new sessions in the same workspace. Explicit CLI settings take precedence. Use `/resume` to reopen an existing conversation with its saved session settings.

In `/accounts`, select a provider and press **k** to add or replace its API key. Snout remembers keys in the OS keyring for TUI, ACP, and headless runs. Use `snout auth status` to check saved keys and `snout auth remove <provider>` to remove one. See [provider credentials](docs/guides/snout/session-interfaces.md#provider-credentials) for endpoint scoping and headless setup.

New sessions start in Auto permission mode. Ordinary edits inside the workspace can proceed under the workspace policy. Commands, sensitive edits, and other restricted actions use the existing approval rules. When a tool asks for approval, use arrows and Enter or click a decision in the review panel. Use Shift+Tab to cycle Auto, Manual, and Read only, or open `/permissions` for all modes. The reasoning picker and model list use the live provider registry. Hosts can supply their own price file. Models.dev fills in context sizes and reasoning levels that a provider's list leaves out. See the [model registry guide](docs/guides/snout/model-registry.md).

Project settings live in `.agenkitty/config.toml`. The settings cover tool approval classes, writable folders, sandbox network access, skills, the web tools, and session titles. See the [project configuration reference](docs/guides/snout/project-config.md).

Use `snout run --format stream-jsonl` for a headless turn, `snout acp` for an ACP client, or `snout mcp` to serve read-only session and model discovery over MCP. The [session guide](docs/guides/snout/session-interfaces.md) covers shared session IDs and client configuration.

New TUI, ACP, and headless sessions enable JavaScript Code Mode by default. The model can use `code.run` to run a script that calls the session's tools, such as a search, the reads it leads to, and the edits that follow, and return a compact JSON result in one tool request. The transcript shows the individual calls under Code Mode with their own arguments, status, and diffs.

A script can call every tool in the session, with the same arguments the tool takes directly. Each call goes through the same permission checks and approval prompts as a direct call: under Manual, a write in a script asks you just as a direct write does, and a refusal reaches the script with its reason. Calls in a `Promise.all` run at the same time.

Each script runs in a process of its own, started from the `snout` binary with an empty environment. The script can reach nothing but its tools: the interpreter has no shell, network, or filesystem APIs of its own. Snout sets no time, memory, call-count, or size limit on a script. Press Esc to stop one, which ends its process. If the system stops a script, for example for running out of memory, the model is told and the session carries on. A result too large for the room left in the conversation is cut from the middle, with a note telling the model.

Use `--no-code-mode` when starting a session to disable it. When specifying `--tools`, include `code.run` explicitly if you want it available. Resumed sessions use their saved tool selection under the current workspace policy.

## Model catalogue

`snout models --provider openrouter` prints JSON with model metadata and a `newer` list for each entry. Add `--all` for the provider's full list, newest first, or `--table` for a terminal-width table. Use `--refresh` to fetch and save now, with counts, new IDs, and source failures on stderr. Add a missing provider key with `snout auth set <provider>`.

Snout saves provider lists under `models/` in `SNOUT_CACHE_DIR`, an absolute `$XDG_CACHE_HOME/snout`, or `~/.cache/snout`. On Windows, the default is `%LOCALAPPDATA%\snout\cache`. A saved list can supply model metadata offline. The TUI can show a newer-model notice once per selected model per day.

Price files are checked in order from `--model-prices PATH` to `SNOUT_MODEL_PRICES`, then `prices.toml` and `prices.json` in the Snout config directory. Model limits and details come from the Models.dev catalogue, which Snout downloads from its mirror at models.agenkitty.com. Snout caches the catalogue and refreshes it in the background at each launch and every hour. The provider's own list says which models the key can use. To use another source, pass `--models-url` or set `SNOUT_MODELS_URL`. To turn the catalogue off, pass `--no-models-dev` or set `SNOUT_MODELS_DEV=0`. Without `--model`, a session uses the model last used with that provider, else the newest one it lists. See the [model registry guide](docs/guides/snout/model-registry.md).

## Host integration

The host authenticates the caller and supplies a Snout `Principal` through `.principal(...)` or `with_principal`. Public flows expose redacted events through `PublicFlowStream` and report client-safe failures through `PublicFlowError`. The host maps these types to its own transport. The [streaming guide](docs/guides/snout/streaming-and-secrets.md) covers visibility and reasoning controls.

The libraries emit structured events on `snout.trace` and operational logs on `snout.log`. Run and step spans use the `snout.ai.*` namespace.

## Development

Install [just](https://github.com/casey/just), then run `just setup` to install the pinned Rust toolchain and ast-grep 0.43.0, the version CI uses. `just` lists the recipes. `just install` builds `snout` from this checkout and installs it into `~/.cargo/bin`, and `just uninstall` removes it. `just check` runs everything CI runs:

```sh
cargo fmt --all -- --check
ast-grep test
ast-grep scan
cargo clippy --workspace --all-features --all-targets --locked -- -D warnings
cargo clippy --workspace --all-features --all-targets --locked --target wasm32-unknown-unknown -- -D warnings
cargo test --workspace --all-features --locked
```

The ast-grep rules in `lints/rules/` catch mistakes that Clippy can't see in this workspace. They flag the following:

- Credentials in log or error messages.
- Printing outside the CLI's output code: stdout carries ACP frames, and the TUI owns the terminal.
- `std::process::exit` outside the CLI entry, which skips the TUI's terminal restore.
- Blocking sleeps in async code.
- Bare `unwrap()` outside tests.
- `todo!()` and `unimplemented!()`.
- Tests that launch `snout` without their own model cache and with Models.dev on.
- Unsafe code outside the sandbox boundary.
- Definitions in `mod.rs`.

`just lint-new <id>` starts a rule and its examples, and `just lint-snapshots` refreshes the snapshots after a change.

### Releases

The [release workflow](.github/workflows/release.yml) builds static Linux binaries for x86_64 and arm64, and macOS binaries for Apple Silicon and Intel. To release:

1. Set `version` under `[workspace.package]` in `Cargo.toml`, and commit.
2. Tag that commit with the same version, then push the tag: `git tag v0.2.0 && git push origin v0.2.0`.
3. The workflow runs the CI checks, builds each archive, and attaches the archives, `SHA256SUMS` and build attestations to a draft release. Review the draft and publish it.

A tag with a hyphen, such as `v0.3.0-rc.1`, makes a prerelease. To build the archives without releasing, run the workflow from the Actions tab. `just package` builds the archive for one target locally.

See [AGENTS.md](AGENTS.md#rust-safety) for the workspace's Rust safety rules.

Agents and providers run on the host. The shared contract crates also compile for WebAssembly. The workspace uses the MIT or Apache-2.0 license. The original Pocopine RFCs in `rfcs/` document the design before extraction.
