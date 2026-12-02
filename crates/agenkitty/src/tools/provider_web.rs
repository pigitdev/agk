use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use agk::server::{AiTool, AiToolContext, BoxFuture, SecretString};
use agk_core::{AgenkitError, AgenkitResult, ToolDescriptor};
use reqwest::header::HeaderValue;
use reqwest::{Client, RequestBuilder, Url};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

pub(crate) const WEB_SEARCH: &str = "web.search";
pub(crate) const RESEARCH_START: &str = "research.start";
pub(crate) const RESEARCH_STATUS: &str = "research.status";
const GOOGLE_REVISION: &str = "2026-05-20";
const RESEARCH_AGENT: &str = "deep-research-preview-04-2026";
const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum WebApi {
    Gemini,
    Anthropic,
    OpenAi,
    OpenRouter,
    Qwen,
}

#[derive(Clone)]
pub(crate) struct ProviderWeb {
    api: WebApi,
    http: Client,
    endpoint: Url,
    model: String,
    key: SecretString,
    jobs: Arc<Mutex<HashMap<String, String>>>,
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
        let http = Client::builder()
            .timeout(Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            api,
            http,
            endpoint,
            model: model.to_owned(),
            key,
            jobs: Arc::default(),
        })
    }

    fn authenticate(&self, request: RequestBuilder) -> AgenkitResult<RequestBuilder> {
        let (name, version, revision) = match self.api {
            WebApi::Gemini => ("x-goog-api-key", "Api-Revision", GOOGLE_REVISION),
            WebApi::Anthropic => (
                "x-api-key",
                "anthropic-version",
                agk_anthropic::DEFAULT_ANTHROPIC_VERSION,
            ),
            _ => return Ok(request.bearer_auth(self.key.expose())),
        };
        let mut value = HeaderValue::from_str(self.key.expose())
            .map_err(|_| AgenkitError::config("invalid provider authentication header"))?;
        value.set_sensitive(true);
        Ok(request.header(name, value).header(version, revision))
    }

    async fn read(&self, request: RequestBuilder) -> AgenkitResult<Value> {
        let mut response = self
            .authenticate(request)?
            .send()
            .await
            .map_err(|_| AgenkitError::provider("web tool request failed"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(AgenkitError::provider(format!(
                "web tool returned HTTP {status}"
            )));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| AgenkitError::provider("reading web tool response failed"))?
        {
            if chunk.len() > MAX_REPLY_BYTES.saturating_sub(bytes.len()) {
                return Err(AgenkitError::provider(
                    "web tool response exceeded the size limit",
                ));
            }
            bytes.extend(chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| AgenkitError::provider("invalid web tool JSON"))
    }

    fn search_request(&self, query: &str) -> Value {
        let query = format!("Search the public web and cite sources for this query:\n\n{query}");
        match self.api {
            WebApi::Gemini => json!({
                "model":self.model,"input":query,"store":false,"tools":[{"type":"google_search"}]
            }),
            WebApi::Anthropic => json!({
                "model":self.model,"max_tokens":1500,
                "messages":[{"role":"user","content":query}],
                "tools":[{"type":"web_search_20250305","name":"web_search","max_uses":3}]
            }),
            WebApi::OpenAi | WebApi::Qwen => json!({
                "model":self.model,"input":query,"max_output_tokens":1500,
                "tools":[{"type":"web_search"}]
            }),
            WebApi::OpenRouter => json!({
                "model":self.model,"max_tokens":1500,
                "messages":[{"role":"user","content":query}],
                "tools":[{"type":"openrouter:web_search"}]
            }),
        }
    }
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

#[derive(Serialize, JsonSchema)]
pub(crate) struct Source {
    title: String,
    url: String,
}

#[derive(Default, Serialize, JsonSchema)]
pub(crate) struct Answer {
    text: String,
    sources: Vec<Source>,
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
                    answer.text_block(block);
                }
            }
            WebApi::OpenAi | WebApi::Qwen => {
                for message in
                    array(&response["output"]).filter(|output| output["type"] == "message")
                {
                    for block in array(&message["content"]) {
                        answer.text_block(block);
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
        answer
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
        Box::pin(async move {
            let query = input.validated()?;
            let response = self
                .0
                .read(
                    self.0
                        .http
                        .post(self.0.endpoint.clone())
                        .json(&self.0.search_request(query)),
                )
                .await?;
            let answer = Answer::from_response(self.0.api, &response);
            if answer.text.is_empty() || answer.sources.is_empty() {
                return Err(AgenkitError::provider(
                    "provider returned no cited web results",
                ));
            }
            Ok(answer)
        })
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
        .ok_or_else(|| AgenkitError::config("research requires an active AGK session"))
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
            let mut jobs = self.0.jobs.lock().await;
            if jobs.len() >= 16 {
                return Err(AgenkitError::validation(
                    "research job limit reached for this connection",
                ));
            }
            let response = self
                .0
                .read(self.0.http.post(self.0.endpoint.clone()).json(&json!({
                    "agent":RESEARCH_AGENT,"input":input.validated()?,
                    "background":true,"store":true
                })))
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

    #[test]
    fn research_ids_cannot_change_the_polling_endpoint() {
        assert!(ResearchJob::read(&json!({"status":"in_progress","id":"job_42"})).is_ok());
        assert!(ResearchJob::read(&json!({"status":"in_progress","id":"../other"})).is_err());
        assert!(ResearchJob::read(&json!({"status":"unexpected","id":"job_42"})).is_err());
    }
}
