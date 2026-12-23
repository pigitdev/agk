use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use snout::server::ProviderCredential;
use snout_core::{
    Content, ContentPart, DecisionAnswer, DecisionQuestion, DecisionQuestionKind, DecisionRequest,
    DecisionResponse, MediaPart, SnoutError, SnoutResult, Usage,
};

use crate::OpenAiProvider;

const GEMINI_DECISIONS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";

/// The wire protocol at a configured Decisions endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionFormat {
    /// OpenAI Decisions, also accepted by Vercel AI Gateway.
    OpenAi,
    /// Gemini Decisions with `x-goog-api-key` authentication.
    Gemini,
    /// OpenRouter's keyed-question Decisions API.
    OpenRouter,
}

impl OpenAiProvider {
    pub(crate) async fn request_decision(
        &self,
        request: &DecisionRequest,
    ) -> SnoutResult<DecisionResponse> {
        request.validate()?;
        let (url, format) = self.decisions_endpoint.clone().unwrap_or_else(|| {
            if self.gemini_compatibility() {
                (GEMINI_DECISIONS_URL.to_owned(), DecisionFormat::Gemini)
            } else {
                (
                    format!("{}/decisions", self.base_url.trim_end_matches('/')),
                    DecisionFormat::OpenAi,
                )
            }
        });
        let body = encode_request(request, format)?;
        let key = match &self.credential {
            ProviderCredential::ApiKey(key) | ProviderCredential::Bearer(key) => key,
            _ => {
                return Err(SnoutError::config(
                    "unsupported credential for the Decisions endpoint",
                ));
            }
        };
        let mut post = decision_http()?.post(url).json(&body);
        if let Some(timeout) = self.request_timeout {
            post = post.timeout(timeout);
        }
        let post = if format == DecisionFormat::Gemini {
            let mut value = reqwest::header::HeaderValue::from_str(key.expose())
                .map_err(|_| SnoutError::config("invalid Gemini API key header"))?;
            value.set_sensitive(true);
            post.header("x-goog-api-key", value)
        } else {
            post.bearer_auth(key.expose())
        };
        let response = post.send().await.map_err(|_| {
            SnoutError::provider("Decisions request could not reach the configured endpoint")
        })?;
        if !response.status().is_success() {
            return Err(SnoutError::provider(format!(
                "Decisions endpoint returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let result = response
            .json::<WireResponse>()
            .await
            .map_err(|_| SnoutError::provider("invalid Decisions response"))?
            .into_response()?;
        result.validate(&request.questions)?;
        Ok(result)
    }
}

fn decision_http() -> SnoutResult<&'static reqwest::Client> {
    static HTTP: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    HTTP.get_or_init(|| {
        // Google's authentication header is destination-bound, including on redirects.
        snout::server::http_client_builder()
            .connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
    })
    .as_ref()
    .map_err(|_| SnoutError::provider("could not initialize Decisions HTTP client"))
}

fn encode_request(request: &DecisionRequest, format: DecisionFormat) -> SnoutResult<Value> {
    let max_questions = match format {
        DecisionFormat::OpenAi => Some(400),
        DecisionFormat::Gemini => Some(1000),
        DecisionFormat::OpenRouter => None,
    };
    if max_questions.is_some_and(|max| request.questions.len() > max) {
        return Err(SnoutError::config(
            "too many questions for this Decisions endpoint",
        ));
    }
    let input = encode_input(&request.input, format)?;
    let openai = format == DecisionFormat::OpenAi;
    let questions = if openai {
        Value::Array(
            request
                .questions
                .iter()
                .map(|question| encode_question(question, true))
                .collect(),
        )
    } else {
        Value::Object(
            request
                .questions
                .iter()
                .map(|question| (question.name.clone(), encode_question(question, false)))
                .collect(),
        )
    };
    let input_field = if format == DecisionFormat::OpenRouter {
        "state"
    } else {
        "input"
    };
    Ok(json!({ "model":request.model.model(), (input_field):input, "questions":questions }))
}

fn encode_question(question: &DecisionQuestion, openai: bool) -> Value {
    let mut wire = match (&question.kind, openai) {
        (DecisionQuestionKind::Predicate, true) => json!({"type":"predicate"}),
        (DecisionQuestionKind::Predicate, false) => json!({"type":"noul"}),
        (DecisionQuestionKind::Choice { choices }, true) => {
            json!({"type":"choice","choices":choices})
        }
        (DecisionQuestionKind::Choice { choices }, false) => {
            let criteria: Map<String, Value> = choices
                .iter()
                .map(|choice| (choice.value.clone(), json!(choice.description)))
                .collect();
            json!({"type":"choice","criteria":criteria})
        }
        (DecisionQuestionKind::Score { levels }, true) => {
            let levels: Vec<_> = levels.iter().enumerate().map(|(index, description)| {
                json!({"label":index.to_string(), "description":description})
            }).collect();
            json!({"type":"score","levels":levels})
        }
        (DecisionQuestionKind::Score { levels }, false) => {
            json!({"type":"score","criteria":levels})
        }
    };
    wire["instructions"] = json!(question.instructions);
    if openai {
        wire["name"] = json!(question.name);
    }
    wire
}

fn encode_input(input: &Content, format: DecisionFormat) -> SnoutResult<Value> {
    if let [ContentPart::Text { text }] = input.parts.as_slice() {
        return Ok(json!(text));
    }
    if format == DecisionFormat::OpenRouter
        && let [ContentPart::Json { value }] = input.parts.as_slice()
    {
        return Ok(value.clone());
    }
    let text_kind = if format == DecisionFormat::OpenAi {
        "input_text"
    } else {
        "text"
    };
    let parts = input
        .parts
        .iter()
        .map(|part| match part {
            ContentPart::Text { text } => Ok(json!({"type":text_kind,"text":text})),
            ContentPart::Json { value } if format == DecisionFormat::OpenAi => {
                if value.is_object()
                    || value
                        .as_array()
                        .is_some_and(|rows| rows.iter().all(Value::is_object))
                {
                    Ok(json!({"type":"input_json","data":value}))
                } else {
                    Ok(json!({"type":text_kind,"text":value.to_string()}))
                }
            }
            ContentPart::Json { value } => Ok(json!({"type":text_kind,"text":value.to_string()})),
            ContentPart::Media(media) => encode_media(media, format),
            ContentPart::Thinking { .. } => Err(SnoutError::config(
                "decisions cannot send internal reasoning",
            )),
        })
        .collect::<SnoutResult<Vec<_>>>()?;
    Ok(if format == DecisionFormat::OpenAi {
        json!([{"role":"user","content":parts}])
    } else {
        json!(parts)
    })
}

fn encode_media(media: &MediaPart, format: DecisionFormat) -> SnoutResult<Value> {
    let kind = match media.media_type.split_once('/') {
        Some((kind @ ("image" | "audio" | "video"), _)) => kind,
        Some(("application", "pdf")) => "document",
        _ => return Err(SnoutError::config("unsupported decision media type")),
    };
    if format == DecisionFormat::Gemini {
        let mut part = json!({"type":kind,"mime_type":media.media_type});
        if let Some(url) = &media.url {
            part["uri"] = json!(url);
        } else {
            part["data"] = json!(media.data_base64);
        }
        return Ok(part);
    }
    if kind != "image" {
        return Err(SnoutError::config(
            "this Decisions adapter accepts image media",
        ));
    }
    let url = media.url.clone().unwrap_or_else(|| {
        format!(
            "data:{};base64,{}",
            media.media_type,
            media.data_base64.as_deref().unwrap_or_default()
        )
    });
    Ok(if format == DecisionFormat::OpenAi {
        json!({"type":"input_image","image_url":url})
    } else {
        json!({"type":"image_url","image_url":{"url":url}})
    })
}

#[derive(Deserialize)]
struct WireResponse {
    answers: WireAnswers,
    usage: Option<WireUsage>,
}

impl WireResponse {
    fn into_response(self) -> SnoutResult<DecisionResponse> {
        let mut answers = BTreeMap::new();
        let entries: Vec<_> = match self.answers {
            WireAnswers::Keyed(answers) => answers.into_iter().collect(),
            WireAnswers::List(answers) => answers
                .into_iter()
                .map(|answer| (answer.name, answer.answer))
                .collect(),
        };
        for (name, wire) in entries {
            if answers.insert(name, wire.into_answer()?).is_some() {
                return Err(SnoutError::validation("duplicate provider decision answer"));
            }
        }
        Ok(DecisionResponse {
            answers,
            usage: self.usage.map(WireUsage::into_usage),
        })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireAnswers {
    Keyed(BTreeMap<String, WireAnswer>),
    List(Vec<NamedAnswer>),
}

#[derive(Deserialize)]
struct NamedAnswer {
    name: String,
    #[serde(flatten)]
    answer: WireAnswer,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireAnswer {
    #[serde(alias = "noul")]
    Predicate {
        #[serde(alias = "noul")]
        probability: f64,
        confidence: Option<f64>,
    },
    Choice {
        choice: String,
        probabilities: Option<WireProbabilities<String>>,
        confidence: Option<f64>,
    },
    Score {
        score: f64,
        probabilities: Option<WireProbabilities<usize>>,
        confidence: Option<f64>,
    },
    Refusal,
}

impl WireAnswer {
    fn into_answer(self) -> SnoutResult<DecisionAnswer> {
        Ok(match self {
            Self::Predicate {
                probability,
                confidence,
            } => DecisionAnswer::Predicate {
                probability,
                confidence,
            },
            Self::Choice {
                choice,
                probabilities,
                confidence,
            } => DecisionAnswer::Choice {
                choice,
                probabilities: probabilities.map(WireProbabilities::into_map).transpose()?,
                confidence,
            },
            Self::Score {
                score,
                probabilities,
                confidence,
            } => DecisionAnswer::Score {
                score,
                probabilities: probabilities.map(WireProbabilities::into_map).transpose()?,
                confidence,
            },
            Self::Refusal => DecisionAnswer::Refusal,
        })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireProbabilities<K: Ord> {
    Keyed(BTreeMap<String, f64>),
    List(Vec<WireProbability<K>>),
}

impl<K: Ord + std::str::FromStr> WireProbabilities<K> {
    fn into_map(self) -> SnoutResult<BTreeMap<K, f64>> {
        let entries = match self {
            Self::Keyed(map) => map
                .into_iter()
                .map(|(key, probability)| {
                    let value = key.parse().map_err(|_| {
                        SnoutError::validation("invalid provider decision probability label")
                    })?;
                    Ok(WireProbability { value, probability })
                })
                .collect::<SnoutResult<Vec<_>>>()?,
            Self::List(entries) => entries,
        };
        let mut values = BTreeMap::new();
        for entry in entries {
            if values.insert(entry.value, entry.probability).is_some() {
                return Err(SnoutError::validation(
                    "duplicate provider decision probability",
                ));
            }
        }
        Ok(values)
    }
}

#[derive(Deserialize)]
struct WireProbability<K> {
    value: K,
    probability: f64,
}

#[derive(Deserialize)]
struct WireUsage {
    #[serde(alias = "total_input_tokens")]
    input_tokens: u64,
    #[serde(alias = "total_output_tokens")]
    output_tokens: u64,
    #[serde(default)]
    input_tokens_details: InputTokensDetails,
}

#[derive(Deserialize, Default)]
struct InputTokensDetails {
    #[serde(default)]
    cached_tokens: u64,
    #[serde(default)]
    cache_write_tokens: u64,
}

impl WireUsage {
    fn into_usage(self) -> Usage {
        let cache = self.input_tokens_details;
        Usage::new(
            self.input_tokens
                .saturating_sub(cache.cached_tokens)
                .saturating_sub(cache.cache_write_tokens),
            self.output_tokens,
        )
        .with_cache(cache.cached_tokens, cache.cache_write_tokens)
    }
}
