---
title: "The Snout runtime"
description: "Author principal-scoped flows, register tools, and expose client-safe streams with Snout."
---

# The Snout runtime

`Snout` is the generative AI runtime that the app is built on. Configure providers and tools once,
register typed flows, and call them from your CLI, worker, or request handler.
The runtime traces provider calls, tool execution, and client-safe streams
under the host-supplied caller identity.

```mermaid
graph LR
  app["Host application"] --> AK["Snout"]
  AK --> FL["flow(Marker)<br/>typed input/output"]
  FL --> CTX["AiFlowContext"]
  CTX --> AI["ctx.ai() · generate"]
  CTX --> ST["ctx.step() · custom work"]
  CTX --> RT["ctx.retrieve::#lt;R#gt;()"]
  CTX --> AG["ctx.agent::#lt;A#gt;() · tool loop"]
  CTX --> PAR["ctx.parallel() · fan-out"]
  CTX --> RED["ctx.reduce() · fold/judge"]
  AK --> PV["Provider<br/>Anthropic · Qwen · OpenAI"]
  CTX -.->|one trace tree + redacted stream| app
```

The host owns the request boundary. A flow runs under the caller's principal.
Keep flow work in `ctx` so it appears in the trace tree and context manifest.
See [Traceable flow design](./traceable-flows.md).

## Install & configure

Add `snout` and the provider crate your application uses. For a sibling checkout:

```toml
# Cargo.toml
[dependencies]
snout = { path = "../snout/crates/snout" }
# Recommended provider — native Claude Messages API:
snout-anthropic = { path = "../snout/crates/snout-anthropic" }
# first-party Qwen / DashScope compatible-mode provider:
# snout-qwen = { path = "../snout/crates/snout-qwen" }
# or the OpenAI-compatible provider (OpenAI, OpenRouter, Together, vLLM, …):
# snout-oai = { path = "../snout/crates/snout-oai" }
```

Configure the runtime once (§D3). Credentials are read from the environment,
server-side only — they never reach app code or the client bundle (§D10).

```rust
use snout::prelude::*;
use snout_anthropic::AnthropicProvider;

fn snout() -> Snout {
    Snout::builder()
        .provider(AnthropicProvider::from_env("anthropic").expect("ANTHROPIC_API_KEY"))
        .default_model(ModelRef::new("anthropic/claude-opus-4-8"))
        .allow_models(["anthropic/claude-opus-4-8"]) // optional allowlist (§D10)
        .tool(WordCount)        // unit struct from #[ai_tool]
        .flow(Summarize)        // marker struct from #[ai_flow]
        .build()
        .expect("valid runtime")
}
```

`MockProvider` is a deterministic in-memory provider for tests and local
development — register it instead of a real provider and seed canned responses
with `.on_prompt_text(..)` / `.on_prompt_structured(..)` / `.on_prompt_tool(..)`.

## Tools and flows: the macros

`#[ai_tool]` turns a typed async fn into an `AiTool` — a unit struct named after
the fn (PascalCase). `#[ai_flow]` does the same for a flow body, generating a
marker that carries the flow's id and typed input/output.

```rust
use snout::prelude::*;
use snout::{ai_flow, ai_tool};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, schemars::JsonSchema)]
struct SummarizeInput { prompt: String }

#[derive(Serialize, Deserialize, Debug, schemars::JsonSchema)]
struct Summary { title: String, words: u32 }

#[derive(Deserialize, schemars::JsonSchema)]
struct WordCountInput { text: String }

/// Count the words in a string.        // doc comment → tool description
#[ai_tool]
async fn word_count(input: WordCountInput, _ctx: AiToolContext) -> SnoutResult<u32> {
    Ok(input.text.split_whitespace().count() as u32)
}

/// Declare the resources the flow uses, right in the attribute (§D6).
#[ai_flow(tools("word_count"))]
async fn summarize(input: SummarizeInput, ctx: AiFlowContext) -> SnoutResult<Summary> {
    ctx.ai()
        .system("Summarize the prompt as a title and a word count.")
        .prompt(input.prompt)
        .schema::<Summary>()
        .generate_structured()
        .await
}
```

`#[ai_flow]` generates `struct Summarize` implementing `FlowHandler` (register
with `.flow(Summarize)`) and `FlowDef` (the typed call below). The flow id
defaults to the fn name; override with `id = "…"`. The generated marker is the
PascalCase of the fn name, so **the fn name must not collide with its
input/output type names** (rename the fn or set `id`).

You can also use `Flow::new(id, body)` and implement `AiTool` directly.

## Calling a flow

Two call styles, one method. Prefer the **typed** marker — the id can't be
mistyped, the input is checked against the flow's `Input`, and the output is
inferred:

```rust
let summary: Summary = snout()
    .flow(Summarize)                                   // typed marker
    .input(SummarizeInput { prompt: "How do uploads work?".into() })
    .run()
    .await?;
```

The **dynamic** form takes an id string for when the flow isn't known at compile
time (a dev runner, a telemetry console); you pick the output type:

```rust
let value: serde_json::Value = snout().flow("summarize").input(input).run().await?;
```

Both builders accept `.principal(p)` to supply the caller identity explicitly.
`.stream()` produces a [client-safe stream](./streaming-and-secrets.md).

## Exposing a flow through your host

Authenticate the request in the host, then construct a Snout `Principal` from
the verified identity. Pass it to the flow or use `with_principal` to scope a
whole async operation. Convert internal errors before returning them to a client.

```rust
use snout::server::{Snout, Principal, PublicFlowError};

async fn summarize_request(
    runtime: &Snout,
    caller: Principal,
    input: SummarizeInput,
) -> Result<Summary, PublicFlowError> {
    runtime.flow(Summarize).principal(caller).input(input).run().await
        .map_err(|error| PublicFlowError::from(&error))
}
```

## The flow context

`AiFlowContext` (`ctx`) is the single seam through which a flow does work, so
everything is traced and attributed. The surface:

| Call | Purpose |
| ---- | ------- |
| `ctx.ai()` | A traced generation: `.system(..)`, `.prompt(..)`, then `.generate_text()` / `.schema::<T>().generate_structured()` / `.stream_text()` / `.stream_structured()`. |
| `ctx.step(name, fut)` | Wrap custom app work (a computation, a derived value) in a named, traced step. |
| `ctx.retrieve::<R>()` | Deterministic retrieval against a registered `AiRetriever` — `.query(q).top_k(k).run()`. See [Retrieval](./retrieval.md). |
| `ctx.agent::<A>()` | Run a typed `AiAgent` with its bounded tool-call loop — `.input(x).run()`, `.thread(t)`. |
| `ctx.parallel::<T>(group)` | Bounded concurrent fan-out with a join policy. See [Parallel](./parallel.md). |
| `ctx.reduce(name, candidates)` | Combine candidates into one result via `.fold(..)` (deterministic) or `.system(..).schema::<T>()` (model judge). |
| `ctx.thread::<A>()` | Open/create persistent agent-thread state. See [Threads](./threads.md). |
| `ctx.state::<T>(key)` | Fetch a framework-mediated app resource declared with `uses_state` (§D6). |
| `ctx.principal()` | The caller identity this run executes under. |

Agents are typed too:

```rust
struct Researcher;
impl AiAgent for Researcher {
    const ID: &'static str = "researcher";
    type Input = Question;
    type Output = Answer;            // structured; derives JsonSchema
    fn configure(b: AiAgentBuilder<Self>) -> AiAgentBuilder<Self> {
        b.system("Use the lookup tool, then answer.")
         .tools(["lookup"])          // allowlist (§D5)
         .max_steps(3)               // bounded loop (§D7)
    }
}
// inside a flow body:
let answer: Answer = ctx.agent::<Researcher>().input(question).run().await?;
```

## Where to go next

- **[Traceable flow design](./traceable-flows.md)** — declare resources; why
  hidden reads break tracing; the context-gap diagnostic (§D6).
- **[Retrieval: direct vs. tool](./retrieval.md)** — when a flow retrieves
  directly vs. exposing retrieval as an agent tool (§D5).
- **[Streams & secrets](./streaming-and-secrets.md)** — `FlowStreamEvent` is
  client-safe by construction; `StreamMode` caps; error redaction (§D8/§D10).
- **[Parallel, budget & cancellation](./parallel.md)** — `ParallelJoin`,
  `min_success`, timeouts, in-flight cancellation (§D7/§D8).
- **[Agent threads](./threads.md)** — opaque ids, retention, redacted
  checkpoints, and ownership (§D5).
- **[Delegation & subagents](./delegation.md)** — spawning a child session with
  its own fresh context, forking one to a different agent, and the attenuation /
  fail-closed / budget rules a host applies on top.

The canonical, compiles-on-every-commit example is
`crates/snout/examples/summarize.rs`
(`cargo run -p snout --example summarize`).

See the [model registry guide](model-registry.md) for provider discovery, model capabilities, and usage pricing.
