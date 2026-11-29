---
title: "Streams & secrets"
description: "FlowStreamEvent is client-safe by construction; StreamMode caps what crosses the wire; errors surface only a stable kind. The rules that keep prompts, tool args, and credentials server-side (§D8/§D10)."
---

# Streams & secrets

Use the public stream to forward a flow’s output and progress through your host transport.

## `FlowStreamEvent` is client-safe by construction

The only type that reaches a browser is `FlowStreamEvent`. Its variants carry
**ids, kinds, counts, error *kinds*, and user-visible output** — and nothing
else. There is no variant that can hold a raw prompt, tool arguments, hidden
reasoning, or a provider payload:

| Crosses the wire | Never on the wire |
| ---------------- | ----------------- |
| run/trace ids, step & group ids | the prompt or system text |
| step/tool/parallel/reducer **kinds** and lifecycle | tool-call arguments |
| counts (branches, hits, tokens) | retrieved document contents |
| reasoning **activity** (`ThinkingDelta`, a char *count*) | reasoning text — *unless author allows **and** caller requests* |
| `error_kind` (`"provider"`, `"config"`, …) | provider request/response bodies |
| user-visible output (`OutputDelta`, `ObjectDelta`) | API keys / credentials |

Reasoning ("thinking") content is the one redaction that can be lifted, behind a
**two-part gate**. By default the model's chain of thought rides the assistant
message **server-side** (for replay and observability) and never reaches the
client — only a `ThinkingDelta { chars }` count crosses (under `Progress`+
visibility), enough for a "thinking…" indicator without exposing the text.

Reasoning text crosses the wire only when **both** hold:

1. **The author permits it** (the ceiling) — `#[ai_flow(reasoning)]` or
   `Flow::expose_reasoning`. A flow that never opts in can't have its reasoning
   extracted by any caller.
2. **The caller requests it** (per call) — `.request_reasoning(true)` on the flow
   call. The host can pass this choice from the client request.

The effective exposure is the **AND** of the two; either off → `ThinkingDelta`
carries only its char count. Everything else in the right-hand column (prompts,
tool args, retrieved content, credentials) stays redacted regardless.

```rust
// Author opens the ceiling on the flow:
#[ai_flow(public, reasoning, stream = "output_deltas")]
async fn answer(input: Question, ctx: AiFlowContext) -> AgenkitResult<String> { … }

fn answer_stream(
    runtime: &Agenkit,
    input: Question,
    show_thinking: bool,
) -> Result<PublicFlowStream, PublicFlowError> {
    runtime.flow(Answer).input(input).request_reasoning(show_thinking).stream()
}
```

> The in-process **`stream_into(sink)`** sink is different: it is a *trusted,
> full-fidelity* server-side consumer (for a dev building/observing an agent) and
> applies **no** redaction — it always carries reasoning. Don't forward its
> events to an untrusted client as-is; use `.stream()` for the wire.

Because the contract is structural, you can't accidentally leak by adding a
field to your own type — the stream only ever speaks `FlowStreamEvent`.

## `StreamMode`: the visibility cap

A flow opts **into** exposing progress. `StreamMode` is the cap the author
declares; a client may request *less* visibility, never more (the route clamps
the request to the declared cap).

```mermaid
graph LR
  FO["FinalOnly<br/>(default)"] --> OD["OutputDeltas"] --> PR["Progress"] --> DS["DebugSafe"]
  FO -.- n1["final result only"]
  OD -.- n2["+ user-visible output deltas"]
  PR -.- n3["+ redacted step/tool/parallel tree"]
  DS -.- n4["+ richer (still redacted) detail"]
```

- **`FinalOnly`** (default) — stream nothing but the final result.
- **`OutputDeltas`** — also stream user-visible output as it's produced.
- **`Progress`** — also stream the redacted step/tool/parallel/reducer tree
  (kinds + counts, no contents).
- **`DebugSafe`** — the most detail, still redacted.

Declare the cap in the attribute (or `Flow::stream_mode`):

```rust
#[ai_flow(public, stream = "progress")]   // or "final_only" / "output_deltas" / "debug_safe"
async fn summarize(input: SummarizeInput, ctx: AiFlowContext) -> AgenkitResult<Summary> { … }
```

## Streaming a flow

Call `.stream()` to obtain a `PublicFlowStream`. It admits flows marked `.public()`
and filters every event to the flow's declared stream mode and reasoning policy.
The host forwards the resulting `FlowStreamEvent`s through its chosen transport.

```rust
use futures::StreamExt;

let mut events = agenkit.flow(Summarize).input(input).stream()?;
while let Some(event) = events.next().await {
    let event = event?;
    // Forward the event through the host transport.
}
```

A **trusted, in-process** consumer that wants the typed result *and* the events on
its own channel can use the lower-level sink form instead. Unlike `.stream()`,
this is **full fidelity** — no redaction or `StreamMode` cap, so the sink sees
raw `ThinkingDelta` text. Use it for a server-side dev tool, not to feed an
untrusted client:

```rust
let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
let _final = agenkit.flow(Summarize).input(input).stream_into(tx).await?; // rx yields raw FlowStreamEvents
```

## Errors never leak internals

A provider error can quote a host, a status, even a credential in its message.
`PublicFlowError::from(&error)` collapses everything that could carry internals (provider,
config, budget, cancellation, reducer errors) to a **stable kind only** —
`"ai error (provider)"` — and maps validation/tool-policy errors to
`bad_request` / `forbidden`. The same holds on the stream: a failure surfaces as
`FlowFailed { error_kind }`, never the message.

```rust
async fn summarize(runtime: &Agenkit, input: In) -> Result<Out, PublicFlowError> {
    runtime.flow(Summarize).input(input).run().await
        .map_err(|error| PublicFlowError::from(&error))
}
```

## Don't put secrets in trace fields

Trace events take freeform fields (`with_field("name", value)`). These feed
observability, which can surface anywhere — **never** put a prompt, tool args, a
token, or any user content in them. Use ids, kinds, and counts. If you're
emitting your own trace context from a `ctx.step`, the same rule applies: the
field values must be safe to log.
