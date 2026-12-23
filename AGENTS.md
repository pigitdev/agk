# Working in Snout

## Rust checks

Run the checks in [README.md](README.md#development); `just check` runs them all. Add `[lints] workspace = true` to each new Rust workspace member. Keep ast-grep examples in `lints/tests/` and include valid and invalid cases for each rule. Shared ast-grep helpers, such as `rust-test-code`, live in `lints/utils/`.

Keep `mod.rs` files limited to out-of-line module declarations, imports, re-exports, documentation, and attributes. Put definitions, implementations, macros, and tests in named Rust files. The `rust-mod-declarations-only` ast-grep rule checks this in CI.

## Rust safety

- Use safe Rust by default. The platform process code has block-local `unsafe_code` exceptions for sandbox setup and signal handling. Keep each block small and explain the invariant that makes it sound in a `// SAFETY:` comment. Keep post-fork operations async-signal-safe, and propagate confinement setup failures before executing the child.
- Pass configuration explicitly. Use `Command::env`, `Command::env_remove`, or `Command::env_clear` for child environments. Tests that need ambient variables should launch an isolated fixture with its environment set at spawn time.
- Keep credentials in `SecretString`. Expose their contents only at the point of use. Keep raw credentials out of logs, error messages, trace fields, and model-visible tool results.
- Treat provider, tool, and user input as fallible. Return errors for invalid input, and keep authorization and isolation checks in the execution path for filesystem, network, and process tools.
