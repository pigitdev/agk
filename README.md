# AGK

AGK is a Rust workspace for building and hosting agents. Agenkit provides the runtime, model providers, typed flows, and client-safe streams. Agenkitty builds on it with agent specifications, skills, tool policy, and a local command-line runner.

The workspace builds independently from Pocopine. Use `agk` for the runtime, `agk-core` for shared contracts, and `agk-anthropic`, `agk-oai`, or `agk-qwen` for providers. Cargo packages and the CLI in the Agenkitty family keep their `agenkitty` names.

## Get started

```sh
cargo run --locked -p agk --example summarize
cargo run --locked -p agenkitty --bin agenkitty -- --help
```

The summary example uses a mock model and needs no API key. See the [Agenkit guide](docs/guides/agenkit/README.md) for runtime setup and the [Qwen example](examples/agenkitty-qwen/README.md) for running the Agenkitty CLI with a provider.

## Host integration

The host authenticates the caller and supplies an AGK `Principal` through `.principal(...)` or `with_principal`. Public flows expose redacted events through `PublicFlowStream` and report client-safe failures through `PublicFlowError`. The host maps these types to its own transport. The [streaming guide](docs/guides/agenkit/streaming-and-secrets.md) covers visibility and reasoning controls.

AGK emits structured events on `agk.trace` and operational logs on `agk.log`. Run and step spans use the `agk.ai.*` namespace.

## Development

```sh
cargo fmt --all -- --check
cargo test --workspace --all-features --locked
cargo check --workspace --all-features --locked --target wasm32-unknown-unknown
```

Agents and providers run on the host. The shared contract crates also compile for WebAssembly. The workspace uses the MIT or Apache-2.0 license. The original Pocopine RFCs in `rfcs/` document the design before extraction.
