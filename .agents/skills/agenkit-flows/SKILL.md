---
name: agenkit-flows
description: >-
  Use when authoring or touching Snout flow work — flows, the
  #[ai_flow] / #[ai_tool] macros, AiAgent / AiRetriever, ctx.ai / ctx.step /
  ctx.parallel / ctx.reduce / ctx.retrieve / ctx.agent, agent threads, the
  public stream, or exposing a flow through a host transport. Keeps work on the
  traceable, principal-scoped path the runtime is designed around (RFC-093) and
  off the easy-but-wrong path (hidden DB/file reads, undeclared resources,
  secrets in trace/stream fields).
---

# Authoring Agenkit flows

Agenkit's guarantees — one correlated trace tree, principal-scoped access,
client-safe streams — hold only when work goes **through `ctx`** and resources
are **declared**. Full guide: `docs/guides/agenkit/`.

## Do this, not that

| Goal | Do | Don't |
| ---- | -- | ----- |
| Read a DB / file / your own API inside a flow | register it as state, `uses_state("db")`, fetch via `ctx.state::<T>("db")`, do the read in `ctx.step(name, …)` | `sqlx::query` / `std::fs` / a global client in the flow body (untraced, not principal-scoped, undeclared) |
| Look something up for the model | a registered `AiRetriever` — `ctx.retrieve::<R>()` (flow decides) or `retriever_as_tool::<R>()` in an agent's `.tools([…])` (model decides) | an ad-hoc vector/search call in the body |
| Define a tool / flow | `#[ai_tool]` / `#[ai_flow]` (or `impl AiTool` / `Flow::new`) | a `.poco` template or a bespoke trait — flows are plain Rust |
| Call a flow | `agenkit.flow(Marker).input(x).run()` (typed); `flow("id")` only for dynamic/runner use | a stringly-typed call when the flow is statically known |
| Expose a flow to clients | a host handler that runs `flow(M).input(i).run()` and maps errors through `PublicFlowError::from(&error)` | returning the raw `AgenkitError` |
| Thread the caller identity | map the authenticated caller to a Snout `Principal` and use `.principal(...)` or `with_principal` | accepting identity from the flow input |
| Stream progress | declare `stream = "progress"` and forward the output of `flow(M).input(i).stream()` through the host | bypassing the declared `StreamMode` with `stream_into` |
| Combine parallel results | `ctx.reduce(name, c).fold(…)` (deterministic) or `.schema::<O>()` (model judge) | a hand-rolled join that drops failures or leaves branches uncancelled |

## Non-negotiables

- **Declare resources.** `#[ai_flow(tools(..), agents(..), retrievers(..), state(..))]`
  (or `.uses_tool/.uses_retriever/.uses_agent/.uses_state`). An `ai_context_gap`
  trace event means an accessed resource wasn't declared — add the declaration
  or remove the access. See `docs/guides/agenkit/traceable-flows.md`.
- **The host owns the request boundary.** `.public()` permits the public
  stream. The host decides when and how to expose it.
- **`FlowStreamEvent` is client-safe by construction** — ids/kinds/counts/output
  only. Never put a prompt, tool args, retrieved content, or a credential in a
  trace `with_field` or anywhere client-facing (§D8/§D10). The one redaction that
  can be lifted is reasoning text, behind a **two-part gate**: the author permits
  it (`#[ai_flow(reasoning)]` / `expose_reasoning`) **and** the caller requests it
  (`.request_reasoning(true)`). Effective exposure = the AND; either off →
  `ThinkingDelta` carries a count only. (`stream_into` is a trusted full-fidelity
  server-side sink — no redaction; never feed it to an untrusted client.)
- **Errors:** map at the boundary with `PublicFlowError::from(&error)` — provider/config/etc.
  collapse to a stable kind; internals never cross.
- **Bound cost:** agents `.max_steps(n)`; parallel `.max_concurrency(n)` +
  `.min_success(m)` + `.timeout(..)`; `builder.allow_models([..])`.
- **Threads are owner-scoped** (one principal can't touch another's) and ids are
  opaque. Threads run on the session layer: the default
  `SessionThreadStore::in_memory()` is dev-only — for durability back it with
  `JsonlSessionStore` (or your own `SessionStore`/`AgentThreadStore`).
- **Providers:** default to `AnthropicProvider` (recommended). Use `MockProvider`
  in tests.
- **Credentials** are server-only and resolved per request. Default = env
  (`{PROVIDER}_API_KEY`). For per-user keys (BYOK) implement `ProviderCredentials`
  keyed on the `Principal`; for OAuth use `OAuthCredentials` + an `OAuthTokenStore`
  (Snout refreshes, the app stores). Wire either via
  `Agenkit::builder().credentials(..)`. Keep `SecretString` and credentials on the host (§D10). Guide:
  `docs/guides/agenkit/credentials.md`.
- **`#[ai_flow]` marker = PascalCase of the fn name** — it must not collide with
  the flow's input/output type names (rename the fn or set `id = "…"`).

## Verify before pushing

The runtime is host-only, but the shared contracts compile on wasm too — run
both, plus the macro/contract tests (host `cargo test` does **not** catch
wasm32-cfg or fmt issues CI enforces):

```
cargo test -p snout -p snout-core \
           -p snout-oai -p snout-anthropic -p snout-macros
cargo clippy -p snout --target wasm32-unknown-unknown --all-targets -- -D warnings
cargo fmt -p snout -- --check
```
