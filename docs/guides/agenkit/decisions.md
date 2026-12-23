# Decisions

Use a decision request when an application needs named, closed-set answers about shared evidence. A request can mix predicates, choices, and rubric scores. Snout validates the answers against the requested names and allowed values before returning them. The caller decides what action to take with the result.

## Endpoints

| API | Model alias example | Request shape and authentication |
| --- | --- | --- |
| Gemini Decisions | `gemini/gemini-decision-1` | `POST /v1beta/decisions` with `input`, keyed `questions`, and `x-goog-api-key`. Supports text, images, audio, video, and PDF. [Gemini Decisions](https://aistudio.google.com/docs/decisions-api) |
| OpenAI Decisions | `openai/gpt-6-luna` | `POST /v1/decisions` with `input`, named question array, and bearer authentication. Supports text, image, and JSON input. [OpenAI Decisions](https://developers.openai.com/api/docs/guides/decisions) |
| OpenRouter Decisions | `openrouter/typesafe/jev-1.13` | `POST /api/alpha/decisions` with `state`, keyed `questions`, and bearer authentication. Model and modality support varies. [OpenRouter Decisions](https://openrouter.ai/docs/api/api-reference/alphadecisions/submit-a-decisions-request) |
| Vercel AI Gateway | `vercel/openai/gpt-6-luna-decisions` | `POST /v1/decisions` using the OpenAI format with an AI Gateway credential. Gateway also offers decision models such as Jev, Liquid d1, and Microsoft Decision-1. [AI Gateway compatibility](https://vercel.com/i/what-is-openai-decisions-api) |

Snout uses the shared `snout-oai::OpenAiProvider` adapter for all four configurations. It normalizes Gemini and OpenRouter `noul` answers to `predicate`. Predicates report the probability that the condition holds. Choices return a supplied value. Scores use rubric levels indexed from zero. Confidence, probability distributions, and token usage appear when the endpoint reports them. Keep an explicit application path for refusals and uncertain answers.

## Headless use

Set `GEMINI_API_KEY` for the Gemini example. The other CLI model namespaces use `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, and `AI_GATEWAY_API_KEY` respectively. Pass `--env-file` to read an explicit credential from a dotenv file. `agk decide` reads a JSON file or stdin and emits one JSON result.

```sh
snout decide <<'JSON'
{
  "model": "gemini/gemini-decision-1",
  "input": [{ "type": "text", "text": "The customer received a cracked mug." }],
  "questions": [
    { "name": "damaged", "type": "predicate", "instructions": "Was the item damaged?" },
    {
      "name": "team",
      "type": "choice",
      "instructions": "Which team owns the case?",
      "choices": [
        { "value": "returns", "description": "Damaged item or return" },
        { "value": "billing", "description": "Charge or payment problem" }
      ]
    },
    {
      "name": "severity",
      "type": "score",
      "instructions": "Rate the impact",
      "levels": ["No impact", "Cosmetic damage", "Item unusable"]
    }
  ]
}
JSON
```

Input uses Snout `Content` parts. Text and JSON work across the adapters. Gemini also accepts image, audio, video, and PDF `media` parts. OpenAI, Vercel, and OpenRouter accept image parts where the selected endpoint and model support them. Use either a provider-accessible `url` or inline `data_base64` with the `media_type`.

## Rust and flows

Register the adapter with `Agenkit::builder().provider(...)`. `OpenAiProvider::gemini` selects both Google endpoints. An OpenAI-compatible decisions endpoint can be set with `with_decisions_endpoint(url, DecisionFormat::OpenAi)` and the OpenRouter endpoint with `DecisionFormat::OpenRouter`. The normal chat base URL and optional Decisions override can be configured independently.

Pass a `snout_core::DecisionRequest` to `agenkit.ai().decide(request).await` in host code or `ctx.ai().decide(request).await` inside a flow. The latter resolves credentials for the flow principal, checks the model allowlist, and emits model request, usage, and completion events on the flow's trace.
