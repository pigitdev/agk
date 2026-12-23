use std::collections::HashSet;

use serde_json::Value;
use snout::server::{
    ModelDiscoveryHttp, ModelInfo, ModelSource, SecretString, ThinkingStyle, async_trait,
    model_limit, model_rows, model_time,
};
use snout_core::{AgenkitError, AgenkitResult};

use crate::{AnthropicProvider, DEFAULT_ANTHROPIC_VERSION, DEFAULT_BASE_URL};

/// Native Anthropic Models API listing and model detail.
pub struct AnthropicModelSource {
    provider: String,
    http: ModelDiscoveryHttp,
    key: SecretString,
    version: String,
}

impl AnthropicModelSource {
    pub fn new(key: SecretString) -> AgenkitResult<Self> {
        Self::with_endpoint(
            "anthropic",
            DEFAULT_BASE_URL,
            key,
            DEFAULT_ANTHROPIC_VERSION,
        )
    }

    pub fn with_endpoint(
        provider: impl Into<String>,
        base: &str,
        key: SecretString,
        version: impl Into<String>,
    ) -> AgenkitResult<Self> {
        Ok(Self {
            provider: provider.into(),
            http: ModelDiscoveryHttp::new(base, true)?,
            key,
            version: version.into(),
        })
    }

    /// Stop a request that takes longer than `connect` to connect or
    /// receives nothing for `idle`, in place of the defaults. Neither limits
    /// how long a listing that keeps arriving may take.
    pub fn with_timeouts(
        mut self,
        connect: std::time::Duration,
        idle: std::time::Duration,
    ) -> AgenkitResult<Self> {
        self.http = self.http.with_timeouts(connect, idle)?;
        Ok(self)
    }

    pub async fn get(&self, id: &str) -> AgenkitResult<ModelInfo> {
        let row = self.request(Some(id), &[]).await?;
        self.parse(&row)
            .ok_or_else(|| AgenkitError::provider("Anthropic model detail has no ID"))
    }

    async fn request(&self, id: Option<&str>, query: &[(&str, &str)]) -> AgenkitResult<Value> {
        self.http
            .get(
                id,
                query,
                Some(("x-api-key", &self.key)),
                Some(&self.version),
            )
            .await
    }

    fn parse(&self, row: &Value) -> Option<ModelInfo> {
        let caps = &row["capabilities"];
        let supported = |key: &str| caps[key]["supported"].as_bool();
        let types = &caps["thinking"]["types"];
        let thinking_style = if types["adaptive"]["supported"].as_bool() == Some(true) {
            Some(ThinkingStyle::Adaptive)
        } else if types["enabled"]["supported"].as_bool() == Some(true) {
            Some(ThinkingStyle::Budget)
        } else {
            None
        };
        Some(ModelInfo {
            display_name: row["display_name"].as_str().map(str::to_owned),
            family: row["line"].as_str().map(str::to_owned),
            created_at: model_time(&row["created_at"]).filter(|timestamp| *timestamp > 0),
            context_window: model_limit(&row["max_input_tokens"]),
            max_output: model_limit(&row["max_tokens"]),
            vision: supported("image_input"),
            pdf_input: supported("pdf_input"),
            tools: supported("tools").or_else(|| supported("tool_use")),
            structured_output: supported("structured_outputs"),
            reasoning: supported("thinking").or(thinking_style.map(|_| true)),
            thinking_style,
            thinking_can_disable: types["disabled"]["supported"].as_bool(),
            effort_levels: caps["effort"].as_object().map(|items| {
                items
                    .iter()
                    .filter(|(level, value)| {
                        *level != "supported" && value["supported"].as_bool() == Some(true)
                    })
                    .map(|(level, _)| level.clone())
                    .collect()
            }),
            web_search: caps["server_tools"]["web_search"]["supported"]
                .as_bool()
                .or_else(|| supported("web_search")),
            deprecated: row["lifecycle"]
                .as_str()
                .map(|status| matches!(status, "deprecated" | "retired")),
            ..ModelInfo::new(format!("{}/{}", self.provider, row["id"].as_str()?))
        })
    }
}

impl AnthropicProvider {
    /// Build a model source with this provider's origin, API version and API key.
    pub fn model_source(&self) -> AgenkitResult<AnthropicModelSource> {
        let snout::server::ProviderCredential::ApiKey(key) = &self.credential else {
            return Err(AgenkitError::config(
                "Anthropic model discovery requires an API key",
            ));
        };
        AnthropicModelSource::with_endpoint(&self.alias, &self.base_url, key.clone(), &self.version)
    }
}

#[async_trait]
impl ModelSource for AnthropicModelSource {
    fn provider(&self) -> &str {
        &self.provider
    }

    async fn list(&self) -> AgenkitResult<Vec<ModelInfo>> {
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = None::<String>;
        loop {
            let mut query = vec![("limit", "1000")];
            if let Some(cursor) = &cursor {
                query.push(("after_id", cursor));
            }
            let doc = self.request(None, &query).await?;
            let rows = model_rows(&doc, "data")?;
            models.extend(rows.iter().filter_map(|row| self.parse(row)));
            if doc["has_more"].as_bool() != Some(true) {
                return Ok(models);
            }
            cursor = doc["last_id"]
                .as_str()
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_owned)
                .filter(|cursor| seen.insert(cursor.clone()));
            if cursor.is_none() {
                return Err(AgenkitError::provider("invalid Anthropic model pagination"));
            }
        }
    }
}
