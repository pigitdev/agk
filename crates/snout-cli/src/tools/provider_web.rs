use std::collections::HashMap;
use std::sync::Arc;

use reqwest::header::HeaderValue;
use reqwest::{Client, RequestBuilder, StatusCode, Url};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use snout::server::{AiTool, AiToolContext, BoxFuture, ModelRegistry, SecretString};
use snout_agent::config::WebConfigSection;
use snout_core::{AgenkitError, AgenkitResult, ModelRef, ToolDescriptor};
use tokio::sync::Mutex;

use super::web_search_lessons::SearchLessons;

pub(crate) const WEB_SEARCH: &str = "web.search";
pub(crate) const RESEARCH_START: &str = "research.start";
pub(crate) const RESEARCH_STATUS: &str = "research.status";
const GOOGLE_REVISION: &str = "2026-05-20";

/// Web tools that Auto runs without asking. They send the query only to the
/// session's own provider, which already sees the conversation. Starting
/// Deep Research still asks: it is a long job the provider charges for.
pub(crate) fn is_auto_allowed(tool_id: &str) -> bool {
    matches!(tool_id, WEB_SEARCH | RESEARCH_STATUS)
}
/// The Deep Research agent this release was tested with; `[web]
/// research_agent` names another.
const RESEARCH_AGENT: &str = "deep-research-preview-04-2026";

#[derive(Clone, Copy)]
pub(crate) enum WebApi {
    Gemini,
    Anthropic,
    OpenAi,
    OpenRouter,
    Qwen,
}

impl WebApi {
    /// Whether a reply shows a search call apart from its sources, so an
    /// answer without one shows the model did not search. Gemini and
    /// OpenRouter search with every model and show only the sources.
    fn shows_search_calls(self) -> bool {
        matches!(self, Self::Anthropic | Self::OpenAi | Self::Qwen)
    }
}

#[derive(Clone)]
pub(crate) struct ProviderWeb {
    api: WebApi,
    http: Client,
    endpoint: Url,
    model: String,
    key: SecretString,
    jobs: Arc<Mutex<HashMap<String, String>>>,
    limits: WebConfigSection,
    /// The search model's entry in the model list: whether it can search,
    /// and, for Anthropic, the output maximum to send when `[web]` sets none.
    /// The provider's own listing in it is the account's plan.
    models: Option<(Arc<ModelRegistry>, ModelRef)>,
    /// Set when `[web]` names no search model: which models were seen
    /// searching, so that when the session's model does not search, another
    /// model of the plan can.
    lessons: Option<SearchLessons>,
}

impl ProviderWeb {
    pub(crate) fn new(
        api: WebApi,
        base: &str,
        model: &str,
        key: SecretString,
    ) -> anyhow::Result<Self> {
        let mut endpoint = Url::parse(base)?;
        anyhow::ensure!(
            matches!(endpoint.scheme(), "http" | "https")
                && endpoint.host_str().is_some()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "web tools require a valid provider base URL"
        );
        {
            let is_compat = endpoint.path().trim_end_matches('/').ends_with("/openai");
            let mut segments = endpoint
                .path_segments_mut()
                .map_err(|_| anyhow::anyhow!("web tools require an HTTP provider URL"))?;
            segments.pop_if_empty();
            match api {
                WebApi::Gemini => {
                    // The OpenAI-compatible Gemini base ends in /openai.
                    if is_compat {
                        segments.pop();
                    }
                    segments.push("interactions");
                }
                WebApi::Anthropic => {
                    segments.push("messages");
                }
                WebApi::OpenAi | WebApi::Qwen => {
                    segments.push("responses");
                }
                WebApi::OpenRouter => {
                    segments.push("chat").push("completions");
                }
            };
        }
        let http = snout::server::http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            api,
            http,
            endpoint,
            model: model.to_owned(),
            key,
            jobs: Arc::default(),
            limits: WebConfigSection::default(),
            models: None,
            lessons: None,
        })
    }

    /// When the search model does not search, try the plan's other models,
    /// and remember in `lessons` which ones do.
    pub(crate) fn with_search_lessons(mut self, lessons: SearchLessons) -> Self {
        self.lessons = Some(lessons);
        self
    }

    /// Apply the `[web]` limits from the project config.
    pub(crate) fn with_limits(mut self, limits: WebConfigSection) -> Self {
        self.limits = limits;
        self
    }

    /// Look up the search model in `registry`.
    pub(crate) fn with_models(mut self, registry: Arc<ModelRegistry>, model: ModelRef) -> Self {
        self.models = Some((registry, model));
        self
    }

    fn authenticate(&self, request: RequestBuilder) -> AgenkitResult<RequestBuilder> {
        let (name, version, revision) = match self.api {
            WebApi::Gemini => ("x-goog-api-key", "Api-Revision", GOOGLE_REVISION),
            WebApi::Anthropic => (
                "x-api-key",
                "anthropic-version",
                snout_anthropic::DEFAULT_ANTHROPIC_VERSION,
            ),
            _ => return Ok(request.bearer_auth(self.key.expose())),
        };
        let mut value = HeaderValue::from_str(self.key.expose())
            .map_err(|_| AgenkitError::config("invalid provider authentication header"))?;
        value.set_sensitive(true);
        Ok(request.header(name, value).header(version, revision))
    }

    async fn read(&self, request: RequestBuilder) -> AgenkitResult<Value> {
        self.read_with(request, None).await
    }

    /// `rejected` explains a 400 or 404: the request named something the
    /// provider does not offer.
    async fn read_with(
        &self,
        request: RequestBuilder,
        rejected: Option<String>,
    ) -> AgenkitResult<Value> {
        match self.read_reply(request).await? {
            Ok(reply) => Ok(reply),
            Err(status) => Err(status_error(status, rejected)),
        }
    }

    /// The reply's JSON, or the status of a reply that is not a success.
    async fn read_reply(
        &self,
        request: RequestBuilder,
    ) -> AgenkitResult<Result<Value, StatusCode>> {
        let mut response = self
            .authenticate(request)?
            .send()
            .await
            .map_err(|_| AgenkitError::provider("web tool request failed"))?;
        let status = response.status();
        if !status.is_success() {
            return Ok(Err(status));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| AgenkitError::provider("reading web tool response failed"))?
        {
            bytes.extend(chunk);
            if let Some(limit) = self.limits.max_reply_bytes
                && u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit
            {
                return Err(AgenkitError::provider(format!(
                    "web tool response is over the {limit}-byte limit set in [web] max_reply_bytes"
                )));
            }
        }
        serde_json::from_slice(&bytes)
            .map(Ok)
            .map_err(|_| AgenkitError::provider("invalid web tool JSON"))
    }

    /// What to tell the model when the search model cannot search.
    fn search_model_hint(&self, model: &str) -> String {
        if self.limits.search_model.is_some() {
            format!(
                "check that {model} can search the web, or change [web] search_model in .agenkitty/config.toml"
            )
        } else {
            format!(
                "{model} may not support web search; set [web] search_model in .agenkitty/config.toml to a model that does"
            )
        }
    }

    /// Fail before the request when the model list says the model cannot search.
    fn ensure_search_model(&self) -> AgenkitResult<()> {
        if self.listed_without_search(&self.model) {
            return Err(AgenkitError::config(format!(
                "{} cannot search the web; set [web] search_model in .agenkitty/config.toml to a model that can",
                self.model
            )));
        }
        Ok(())
    }

    fn listed_without_search(&self, model: &str) -> bool {
        self.model_entry(model)
            .is_some_and(|model| model.web_search == Some(false))
    }

    /// `model`, one of the provider's models, as the model list names it.
    fn model_ref(&self, model: &str) -> Option<(&Arc<ModelRegistry>, ModelRef)> {
        let (registry, search) = self.models.as_ref()?;
        let reference = match search.provider() {
            Some(provider) => ModelRef::new(format!("{provider}/{model}")),
            None => ModelRef::new(model),
        };
        Some((registry, reference))
    }

    fn model_entry(&self, model: &str) -> Option<Arc<snout::server::Model>> {
        let (registry, reference) = self.model_ref(model)?;
        registry.lookup(&reference)
    }

    /// Ask `model` to search: its answer, or the status of a refusal.
    async fn search(&self, model: &str, query: &str) -> AgenkitResult<Result<Answer, StatusCode>> {
        let request = self.search_request(model, query).await?;
        let reply = self
            .read_reply(self.http.post(self.endpoint.clone()).json(&request))
            .await?;
        Ok(reply.map(|reply| {
            let mut answer = Answer::from_response(self.api, &reply);
            answer.model = model.to_owned();
            answer
        }))
    }

    /// The models to ask, in order: the search model, unless it was seen not
    /// to search, then the plan's other chat models. Models seen searching
    /// come first, then models known to use tools, newest first in each.
    fn search_models(&self, lessons: &SearchLessons) -> Vec<String> {
        let mut models = Vec::new();
        if lessons.get(&self.model) != Some(false) && !self.listed_without_search(&self.model) {
            models.push(self.model.clone());
        }
        let provider = self
            .models
            .as_ref()
            .and_then(|(registry, search)| Some((registry, search.provider()?)));
        let Some((registry, provider)) = provider else {
            return vec![self.model.clone()];
        };
        let mut plan: Vec<_> = registry
            .provider_models(provider)
            .into_iter()
            .filter(|model| {
                model.chat != Some(false)
                    && model.image_output != Some(true)
                    && model.audio_output != Some(true)
                    && model.video_output != Some(true)
                    && model.deprecated != Some(true)
                    && model.web_search != Some(false)
                    && model.id.model() != self.model
                    && lessons.get(model.id.model()) != Some(false)
                    && !snout_agent::looks_like_secret(model.id.as_str())
            })
            .collect();
        let rank = |model: &snout::server::Model| {
            let searched = lessons.get(model.id.model()) == Some(true);
            let tools = match model.tools {
                Some(true) => 2,
                None => 1,
                Some(false) => 0,
            };
            (searched, tools, model.created_at)
        };
        plan.sort_by(|a, b| {
            rank(b)
                .cmp(&rank(a))
                .then_with(|| a.id.as_str().cmp(b.id.as_str()))
        });
        for model in plan {
            let id = model.id.model().to_owned();
            if !models.contains(&id) {
                models.push(id);
            }
        }
        // With nothing else to try, ask the search model again, unless the
        // model list says it cannot search.
        if models.is_empty() && !self.listed_without_search(&self.model) {
            models.push(self.model.clone());
        }
        models
    }

    async fn search_request(&self, model: &str, query: &str) -> AgenkitResult<Value> {
        let query = format!("Search the public web and cite sources for this query:\n\n{query}");
        let output = self.limits.max_output_tokens;
        let mut request = match self.api {
            WebApi::Gemini => json!({
                "model":model,"input":query,"store":false,"tools":[{"type":"google_search"}]
            }),
            WebApi::Anthropic => {
                let mut search = json!({"type":"web_search_20250305","name":"web_search"});
                if let Some(searches) = self.limits.max_searches {
                    search["max_uses"] = searches.into();
                }
                json!({
                    "model":model,"max_tokens":self.anthropic_output(model).await?,
                    "messages":[{"role":"user","content":query}],
                    "tools":[search]
                })
            }
            WebApi::OpenAi | WebApi::Qwen => json!({
                "model":model,"input":query,"tools":[{"type":"web_search"}]
            }),
            WebApi::OpenRouter => json!({
                "model":model,
                "messages":[{"role":"user","content":query}],
                "tools":[{"type":"openrouter:web_search"}]
            }),
        };
        if let Some(output) = output {
            match self.api {
                WebApi::Gemini => {
                    request["generation_config"] = json!({"max_output_tokens":output})
                }
                WebApi::OpenAi | WebApi::Qwen => request["max_output_tokens"] = output.into(),
                WebApi::OpenRouter => request["max_tokens"] = output.into(),
                WebApi::Anthropic => {}
            }
        }
        Ok(request)
    }

    /// Anthropic requires `max_tokens`. Without a `[web]` limit, send the
    /// model's own output maximum, so the answer is never cut short by Snout.
    async fn anthropic_output(&self, model: &str) -> AgenkitResult<u32> {
        if let Some(output) = self.limits.max_output_tokens {
            return Ok(output);
        }
        let known = match self.model_ref(model) {
            Some((registry, reference)) => registry
                .resolve(&reference)
                .await
                .and_then(|model| model.max_output),
            None => None,
        };
        known.ok_or_else(|| {
            AgenkitError::config(format!(
                "the model list gives no output limit for {model}; set [web] max_output_tokens in .agenkitty/config.toml"
            ))
        })
    }
}

/// `rejected` explains a 400 or 404: the request named something the
/// provider does not offer.
fn status_error(status: StatusCode, rejected: Option<String>) -> AgenkitError {
    AgenkitError::provider(match rejected {
        Some(hint) if matches!(status.as_u16(), 400 | 404) => {
            format!("web tool returned HTTP {status}: {hint}")
        }
        _ => format!("web tool returned HTTP {status}"),
    })
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct Query {
    query: String,
}

impl Query {
    fn validated(&self) -> AgenkitResult<&str> {
        let query = self.query.trim();
        if query.is_empty() || query.len() > 4096 {
            return Err(AgenkitError::validation(
                "web query must contain 1 to 4096 bytes",
            ));
        }
        Ok(query)
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Source {
    title: String,
    url: String,
}

#[derive(Debug, Default, Serialize, JsonSchema)]
pub(crate) struct Answer {
    text: String,
    sources: Vec<Source>,
    /// The model that searched.
    #[serde(skip_serializing_if = "String::is_empty")]
    model: String,
    /// Why another model searched in place of the session's model.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    /// The reply shows a search: a search call, or sources.
    #[serde(skip)]
    searched: bool,
}

impl Answer {
    fn from_response(api: WebApi, response: &Value) -> Self {
        let mut answer = Self::default();
        match api {
            WebApi::Gemini => {
                for step in array(&response["steps"]).filter(|step| step["type"] == "model_output")
                {
                    for block in array(&step["content"]) {
                        answer.text_block(block);
                    }
                }
            }
            WebApi::Anthropic => {
                for block in array(&response["content"]) {
                    answer.searched |= matches!(
                        block["type"].as_str(),
                        Some("server_tool_use" | "web_search_tool_result")
                    );
                    answer.text_block(block);
                }
            }
            WebApi::OpenAi | WebApi::Qwen => {
                let output = || array(&response["output"]);
                for message in output().filter(|item| item["type"] == "message") {
                    for block in array(&message["content"]) {
                        answer.text_block(block);
                    }
                }
                // Model Studio leaves `annotations` empty and lists what it
                // searched in the search call; OpenAI does too when asked to.
                for call in output().filter(|item| item["type"] == "web_search_call") {
                    answer.searched = true;
                    for source in array(&call["action"]["sources"]) {
                        answer.add_source(source);
                    }
                }
            }
            WebApi::OpenRouter => {
                let message = &response["choices"][0]["message"];
                answer.push_text(&message["content"]);
                for source in array(&message["annotations"]) {
                    answer.add_source(&source["url_citation"]);
                }
            }
        }
        answer.searched |= !answer.sources.is_empty();
        answer
    }

    /// Note that this answer came from `self.model` because the session's
    /// model, or the models tried before it, did not search.
    fn instead_of(mut self, session: &str, passed: &[String]) -> Self {
        if self.model != session {
            let skipped = if passed.is_empty() {
                format!("{session} did not search the web before")
            } else {
                format!("{} did not search the web", passed.join(", "))
            };
            self.note = Some(format!(
                "{skipped}, so {model} from the same plan searched instead. Snout keeps using {model} for web search with this endpoint; to choose the model, set [web] search_model in .agenkitty/config.toml.",
                model = self.model
            ));
        }
        self
    }

    /// Say which part of a search answer is missing. An answer without
    /// sources usually means the model replied without searching.
    fn require_sources(self, hint: impl FnOnce() -> String) -> AgenkitResult<Self> {
        let message = match (self.text.is_empty(), self.sources.is_empty()) {
            (false, false) => return Ok(self),
            (true, false) => "provider returned web sources but no answer text".to_owned(),
            (false, true) => format!("provider answered without web sources: {}", hint()),
            (true, true) => format!(
                "provider returned neither an answer nor web sources: {}",
                hint()
            ),
        };
        Err(AgenkitError::provider(message))
    }

    fn text_block(&mut self, block: &Value) {
        if matches!(block["type"].as_str(), Some("text" | "output_text")) {
            self.push_text(&block["text"]);
            for citation in array(&block["annotations"]).chain(array(&block["citations"])) {
                self.add_source(citation);
            }
        }
    }

    fn push_text(&mut self, text: &Value) {
        if let Some(text) = text.as_str() {
            if !self.text.is_empty() {
                self.text.push('\n');
            }
            self.text.push_str(text);
        }
    }

    fn add_source(&mut self, citation: &Value) {
        let Some(url) = citation["url"].as_str() else {
            return;
        };
        if self.sources.len() >= 64
            || url.len() > 4096
            || self.sources.iter().any(|source| source.url == url)
            || !Url::parse(url).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
        {
            return;
        }
        self.sources.push(Source {
            title: citation["title"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(256)
                .collect(),
            url: url.to_owned(),
        });
    }
}

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

pub(crate) struct SearchTool(pub ProviderWeb);

impl AiTool for SearchTool {
    const ID: &'static str = WEB_SEARCH;
    type Input = Query;
    type Output = Answer;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(Self::ID, "Search the public web with the provider and return an answer and source URLs. Send only the public query needed for the task. Cite returned sources.")
            .side_effecting()
    }

    fn call(&self, input: Query, _: AiToolContext) -> BoxFuture<'_, AgenkitResult<Answer>> {
        Box::pin(async move { self.0.search_answer(input.validated()?).await })
    }
}

impl ProviderWeb {
    /// Search for `query`. Without a `[web]` search model, a model that
    /// answers without searching passes the query to the plan's next model.
    async fn search_answer(&self, query: &str) -> AgenkitResult<Answer> {
        let lessons = self
            .lessons
            .as_ref()
            .filter(|_| self.api.shows_search_calls());
        let Some(lessons) = lessons else {
            // `[web] search_model` chose the model, or the reply cannot show
            // whether the model searched: ask only that one.
            self.ensure_search_model()?;
            let hint = || self.search_model_hint(&self.model);
            return match self.search(&self.model, query).await? {
                Ok(answer) => answer.require_sources(hint),
                Err(status) => Err(status_error(status, Some(hint()))),
            };
        };
        let models = self.search_models(lessons);
        if models.is_empty() {
            self.ensure_search_model()?;
        }
        let mut passed = Vec::new();
        let mut first = None;
        for model in models {
            match self.search(&model, query).await? {
                Ok(answer) if answer.searched => {
                    lessons.remember(&model, true);
                    return answer
                        .instead_of(&self.model, &passed)
                        .require_sources(|| self.search_model_hint(&model));
                }
                Ok(answer) => {
                    lessons.remember(&model, false);
                    first.get_or_insert(Ok(answer));
                }
                // A model the endpoint will not search with; not saved,
                // since a refusal can have other causes.
                Err(status) if matches!(status.as_u16(), 400 | 404) => {
                    first.get_or_insert(Err(status));
                }
                Err(status) => return Err(status_error(status, None)),
            }
            passed.push(model);
        }
        // One model asked: its own outcome says the most.
        let hint = || self.search_model_hint(passed.first().map_or(&self.model, String::as_str));
        match first {
            Some(Ok(answer)) if passed.len() == 1 => answer.require_sources(hint),
            Some(Err(status)) if passed.len() == 1 => Err(status_error(status, Some(hint()))),
            _ => Err(AgenkitError::provider(format!(
                "none of the plan's models searched the web ({}); set [web] search_model in .agenkitty/config.toml to a model that can",
                passed.join(", ")
            ))),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct ResearchJob {
    id: String,
    status: String,
    report: Option<Answer>,
}

impl ResearchJob {
    fn read(response: &Value) -> AgenkitResult<Self> {
        let id = response["id"]
            .as_str()
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 256
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
            .ok_or_else(|| AgenkitError::provider("invalid research interaction ID"))?;
        let status = response["status"]
            .as_str()
            .filter(|status| {
                matches!(
                    *status,
                    "in_progress"
                        | "queued"
                        | "completed"
                        | "failed"
                        | "cancelled"
                        | "requires_action"
                )
            })
            .ok_or_else(|| AgenkitError::provider("unknown research interaction status"))?;
        Ok(Self {
            id: id.to_owned(),
            status: status.to_owned(),
            report: (status == "completed")
                .then(|| Answer::from_response(WebApi::Gemini, response)),
        })
    }
}

fn thread(ctx: &AiToolContext) -> AgenkitResult<&str> {
    ctx.thread_id()
        .map(|thread| thread.as_str())
        .ok_or_else(|| AgenkitError::config("research requires an active Snout session"))
}

pub(crate) struct StartResearchTool(pub ProviderWeb);

impl AiTool for StartResearchTool {
    const ID: &'static str = RESEARCH_START;
    type Input = Query;
    type Output = ResearchJob;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(Self::ID, "Start a background Gemini Deep Research job when the user explicitly requests deep research. Returns the job ID. Report that ID and use research.status on a later turn to retrieve the cited report.")
            .side_effecting()
    }

    fn call(&self, input: Query, ctx: AiToolContext) -> BoxFuture<'_, AgenkitResult<ResearchJob>> {
        Box::pin(async move {
            let owner = thread(&ctx)?;
            let agent = self
                .0
                .limits
                .research_agent
                .as_deref()
                .unwrap_or(RESEARCH_AGENT);
            let mut jobs = self.0.jobs.lock().await;
            if jobs.len() >= 16 {
                return Err(AgenkitError::validation(
                    "research job limit reached for this connection",
                ));
            }
            let response = self
                .0
                .read_with(
                    self.0.http.post(self.0.endpoint.clone()).json(&json!({
                        "agent":agent,"input":input.validated()?,
                        "background":true,"store":true
                    })),
                    Some(format!(
                        "check that the Deep Research agent {agent} is available, or set [web] research_agent in .agenkitty/config.toml"
                    )),
                )
                .await?;
            let job = ResearchJob::read(&response)?;
            jobs.insert(job.id.clone(), owner.to_owned());
            Ok(job)
        })
    }
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct JobId {
    id: String,
}

pub(crate) struct ResearchStatusTool(pub ProviderWeb);

impl AiTool for ResearchStatusTool {
    const ID: &'static str = RESEARCH_STATUS;
    type Input = JobId;
    type Output = ResearchJob;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(Self::ID, "Check a Gemini Deep Research job started in this session and retrieve its report and sources when complete. If pending, tell the user rather than repeatedly polling.")
            .side_effecting()
    }

    fn call(&self, input: JobId, ctx: AiToolContext) -> BoxFuture<'_, AgenkitResult<ResearchJob>> {
        Box::pin(async move {
            if self.0.jobs.lock().await.get(&input.id).map(String::as_str) != Some(thread(&ctx)?) {
                return Err(AgenkitError::validation(
                    "research job was not started in this session",
                ));
            }
            let mut endpoint = self.0.endpoint.clone();
            endpoint
                .path_segments_mut()
                .map_err(|_| AgenkitError::config("invalid research endpoint"))?
                .push(&input.id);
            let response = self.0.read(self.0.http.get(endpoint)).await?;
            ResearchJob::read(&response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interaction_outputs_keep_distinct_public_sources_and_skip_non_output_steps() {
        let response = json!({
            "steps": [
                {"type":"model_thought","content":[{"type":"text","text":"private thought"}]},
                {"type":"model_output","content":[{"type":"text","text":"The answer","annotations":[
                    {"url":"https://example.com/report","title":"Report"},
                    {"url":"https://example.com/report","title":"Duplicate"},
                    {"url":"javascript:alert(1)"},
                    {"url":"https://user:password@example.com"}
                ]}]}
            ]
        });
        let answer = Answer::from_response(WebApi::Gemini, &response);
        assert_eq!(answer.text, "The answer");
        assert_eq!(answer.sources.len(), 1);
        assert_eq!(answer.sources[0].url, "https://example.com/report");
    }

    /// The reply shape in Model Studio's web search guide: the sources are in
    /// the search call and the answer's `annotations` is empty.
    #[test]
    fn model_studio_sources_come_from_the_search_call() {
        let response = json!({
            "output": [
                {"type":"reasoning","content":[{"type":"reasoning_text","text":"Let me search."}]},
                {"type":"web_search_call","status":"completed","action":{
                    "type":"search","query":"singapore weather",
                    "sources":[
                        {"type":"url","url":"https://www.weather.gov.sg/"},
                        {"type":"url","url":"https://www.accuweather.com/en/sg/singapore"}
                    ]
                }},
                {"type":"message","role":"assistant","content":[
                    {"type":"output_text","text":"Light rain cleared this morning.","annotations":[]}
                ]}
            ]
        });
        let answer = Answer::from_response(WebApi::Qwen, &response)
            .require_sources(String::new)
            .unwrap();
        assert_eq!(answer.text, "Light rain cleared this morning.");
        let urls: Vec<_> = answer.sources.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://www.weather.gov.sg/",
                "https://www.accuweather.com/en/sg/singapore"
            ]
        );
    }

    #[test]
    fn openai_citations_come_first_and_search_sources_are_not_repeated() {
        let response = json!({
            "output": [
                {"type":"web_search_call","action":{"type":"search","sources":[
                    {"type":"url","url":"https://example.com/cited"},
                    {"type":"url","url":"https://example.com/read"}
                ]}},
                {"type":"message","content":[{"type":"output_text","text":"Answer","annotations":[
                    {"type":"url_citation","url":"https://example.com/cited","title":"Cited"}
                ]}]}
            ]
        });
        let answer = Answer::from_response(WebApi::OpenAi, &response);
        let sources: Vec<_> = answer
            .sources
            .iter()
            .map(|s| (s.url.as_str(), s.title.as_str()))
            .collect();
        assert_eq!(
            sources,
            [
                ("https://example.com/cited", "Cited"),
                ("https://example.com/read", "")
            ]
        );
    }

    #[test]
    fn a_search_answer_says_which_part_is_missing() {
        let answer = |text: &str, url: Option<&str>| Answer {
            text: text.to_owned(),
            sources: url
                .map(|url| Source {
                    title: String::new(),
                    url: url.to_owned(),
                })
                .into_iter()
                .collect(),
            ..Answer::default()
        };
        let hint = || "set [web] search_model".to_owned();
        let error = |answer: Answer| answer.require_sources(hint).unwrap_err().to_string();
        assert!(
            answer("Answer", Some("https://example.com"))
                .require_sources(hint)
                .is_ok()
        );
        let unsourced = error(answer("Answer", None));
        assert!(unsourced.contains("answered without web sources"));
        assert!(unsourced.contains("[web] search_model"));
        assert!(error(answer("", Some("https://example.com"))).contains("no answer text"));
        assert!(error(answer("", None)).contains("neither an answer nor web sources"));
    }

    mod plan {
        use super::super::*;
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        fn searched(text: &str, url: &str) -> Value {
            json!({"output": [
                {"type":"web_search_call","action":{"type":"search","sources":[{"type":"url","url":url}]}},
                {"type":"message","content":[{"type":"output_text","text":text,"annotations":[]}]}
            ]})
        }

        fn unsearched(text: &str) -> Value {
            json!({"output": [
                {"type":"message","content":[{"type":"output_text","text":text,"annotations":[]}]}
            ]})
        }

        async fn reply(server: &MockServer, model: &str, reply: ResponseTemplate, times: u64) {
            Mock::given(method("POST"))
                .and(path("/v1/responses"))
                .and(body_partial_json(json!({"model": model})))
                .respond_with(reply)
                .expect(times)
                .mount(server)
                .await;
        }

        /// A plan that lists the session's model, an image model, and two
        /// chat models, newest first in that order.
        async fn web(server: &MockServer, lessons: Option<SearchLessons>) -> ProviderWeb {
            Mock::given(method("GET"))
                .and(path("/v1/models"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
                    {"id":"glm-5.4","created":4},
                    {"id":"wan2.7-image","created":3},
                    {"id":"qwen4-max","created":2},
                    {"id":"qwen3.8-max","created":1}
                ]})))
                .mount(server)
                .await;
            let base = format!("{}/v1", server.uri());
            let key = || SecretString::new("test".to_owned());
            let registry = Arc::new(
                ModelRegistry::builder()
                    .model_source(Arc::new(
                        snout::server::OpenAiModelSource::new("qwen", &base, Some(key())).unwrap(),
                    ))
                    .build(),
            );
            registry.refresh().await;
            let web = ProviderWeb::new(WebApi::Qwen, &base, "glm-5.4", key())
                .unwrap()
                .with_models(registry, ModelRef::new("qwen/glm-5.4"));
            match lessons {
                Some(lessons) => web.with_search_lessons(lessons),
                None => web,
            }
        }

        #[tokio::test]
        async fn a_model_that_does_not_search_hands_the_search_to_one_of_the_plan_that_does() {
            let server = MockServer::start().await;
            reply(
                &server,
                "glm-5.4",
                ResponseTemplate::new(200).set_body_json(unsearched("From memory")),
                1,
            )
            .await;
            // A model the endpoint refuses is passed over, and asked again later.
            reply(&server, "wan2.7-image", ResponseTemplate::new(400), 1).await;
            let found = searched("Rain cleared", "https://www.weather.gov.sg/");
            reply(
                &server,
                "qwen4-max",
                ResponseTemplate::new(200).set_body_json(found),
                2,
            )
            .await;
            reply(&server, "qwen3.8-max", ResponseTemplate::new(200), 0).await;

            let lessons = SearchLessons::default();
            let web = web(&server, Some(lessons.clone())).await;
            let answer = web.search_answer("singapore weather").await.unwrap();
            assert_eq!(answer.model, "qwen4-max");
            assert_eq!(answer.text, "Rain cleared");
            let note = answer.note.unwrap();
            assert!(
                note.contains("glm-5.4, wan2.7-image did not search"),
                "{note}"
            );
            assert!(note.contains("[web] search_model"), "{note}");
            assert_eq!(lessons.get("glm-5.4"), Some(false));
            assert_eq!(lessons.get("wan2.7-image"), None);
            assert_eq!(lessons.get("qwen4-max"), Some(true));

            // The next search goes straight to the model that searched.
            let answer = web.search_answer("singapore weather").await.unwrap();
            assert_eq!(answer.model, "qwen4-max");
            assert!(
                answer
                    .note
                    .unwrap()
                    .contains("glm-5.4 did not search the web before")
            );
        }

        #[tokio::test]
        async fn a_search_model_set_in_the_web_section_is_the_only_one_asked() {
            let server = MockServer::start().await;
            reply(
                &server,
                "glm-5.4",
                ResponseTemplate::new(200).set_body_json(unsearched("From memory")),
                1,
            )
            .await;
            reply(&server, "qwen4-max", ResponseTemplate::new(200), 0).await;
            let chosen = WebConfigSection {
                search_model: Some("glm-5.4".to_owned()),
                ..WebConfigSection::default()
            };
            let error = web(&server, None)
                .await
                .with_limits(chosen)
                .search_answer("singapore weather")
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("answered without web sources"), "{error}");
            assert!(error.contains("glm-5.4"), "{error}");
        }

        #[tokio::test]
        async fn when_no_model_of_the_plan_searches_the_error_names_them() {
            let server = MockServer::start().await;
            for model in ["glm-5.4", "qwen4-max", "qwen3.8-max"] {
                let answer = ResponseTemplate::new(200).set_body_json(unsearched("From memory"));
                reply(&server, model, answer, 1).await;
            }
            reply(&server, "wan2.7-image", ResponseTemplate::new(404), 1).await;
            let error = web(&server, Some(SearchLessons::default()))
                .await
                .search_answer("singapore weather")
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("glm-5.4, wan2.7-image, qwen4-max, qwen3.8-max"),
                "{error}"
            );
        }
    }

    fn client(api: WebApi) -> ProviderWeb {
        client_for(api, "search-model")
    }

    fn client_for(api: WebApi, model: &str) -> ProviderWeb {
        ProviderWeb::new(
            api,
            "https://provider.test/v1",
            model,
            SecretString::new("test".to_owned()),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn searches_send_no_limits_unless_the_web_section_sets_them() {
        for api in [
            WebApi::Gemini,
            WebApi::OpenAi,
            WebApi::Qwen,
            WebApi::OpenRouter,
        ] {
            let request = client(api)
                .search_request("search-model", "rust")
                .await
                .unwrap();
            for field in ["max_tokens", "max_output_tokens", "generation_config"] {
                assert!(request.get(field).is_none(), "{field} sent unasked");
            }
        }
        let limits = WebConfigSection {
            max_output_tokens: Some(4000),
            max_searches: Some(5),
            ..WebConfigSection::default()
        };
        let request = |api| {
            let limits = limits.clone();
            async move {
                client(api)
                    .with_limits(limits)
                    .search_request("search-model", "rust")
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            request(WebApi::Gemini).await["generation_config"]["max_output_tokens"],
            4000
        );
        assert_eq!(request(WebApi::Qwen).await["max_output_tokens"], 4000);
        assert_eq!(request(WebApi::OpenRouter).await["max_tokens"], 4000);
        let anthropic = request(WebApi::Anthropic).await;
        assert_eq!(anthropic["max_tokens"], 4000);
        assert_eq!(anthropic["tools"][0]["max_uses"], 5);
    }

    #[tokio::test]
    async fn anthropic_gets_the_model_maximum_when_no_output_limit_is_set() {
        let registry = Arc::new(ModelRegistry::builder().build());
        registry
            .register(snout::server::Model::new(
                "anthropic/search-model",
                200_000,
                64_000,
            ))
            .unwrap();
        let request = client(WebApi::Anthropic)
            .with_models(registry, ModelRef::new("anthropic/search-model"))
            .search_request("search-model", "rust")
            .await
            .unwrap();
        assert_eq!(request["max_tokens"], 64_000);
        assert!(request["tools"][0].get("max_uses").is_none());

        let error = client(WebApi::Anthropic)
            .search_request("search-model", "rust")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("[web] max_output_tokens"));
    }

    #[test]
    fn a_model_listed_without_web_search_names_the_setting() {
        let registry = Arc::new(ModelRegistry::builder().build());
        registry
            .register(snout::server::Model::from(snout::server::ModelInfo {
                web_search: Some(false),
                ..snout::server::ModelInfo::new("openai/no-search")
            }))
            .unwrap();
        let web = client_for(WebApi::OpenAi, "no-search")
            .with_models(registry, ModelRef::new("openai/no-search"));
        let error = web.ensure_search_model().unwrap_err();
        assert!(error.to_string().contains("[web] search_model"));
        assert!(
            web.search_model_hint("no-search")
                .contains("[web] search_model")
        );
        // A model the list knows nothing about is tried.
        let unknown = client_for(WebApi::OpenAi, "unknown").with_models(
            Arc::new(ModelRegistry::builder().build()),
            ModelRef::new("openai/unknown"),
        );
        assert!(unknown.ensure_search_model().is_ok());
    }

    #[test]
    fn research_ids_cannot_change_the_polling_endpoint() {
        assert!(ResearchJob::read(&json!({"status":"in_progress","id":"job_42"})).is_ok());
        assert!(ResearchJob::read(&json!({"status":"in_progress","id":"../other"})).is_err());
        assert!(ResearchJob::read(&json!({"status":"unexpected","id":"job_42"})).is_err());
    }
}
