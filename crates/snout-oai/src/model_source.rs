use std::collections::HashSet;

use snout::server::{
    ModelDiscoveryHttp, ModelInfo, ModelSource, SecretString, async_trait, model_limit, model_rows,
};
use snout_core::{AgenkitError, AgenkitResult};

/// Native Gemini model discovery, independent of the Chat Completions transport.
pub struct GeminiModelSource {
    http: ModelDiscoveryHttp,
    key: SecretString,
}

impl GeminiModelSource {
    pub fn new(key: SecretString) -> AgenkitResult<Self> {
        Self::with_base_url("https://generativelanguage.googleapis.com/v1beta", key)
    }

    pub fn with_base_url(base: &str, key: SecretString) -> AgenkitResult<Self> {
        let base = base.trim_end_matches('/');
        let base = base.strip_suffix("/openai").unwrap_or(base);
        Ok(Self {
            http: ModelDiscoveryHttp::new(base, true)?,
            key,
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
}

#[async_trait]
impl ModelSource for GeminiModelSource {
    fn provider(&self) -> &str {
        "gemini"
    }

    async fn list(&self) -> AgenkitResult<Vec<ModelInfo>> {
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = None::<String>;
        loop {
            let mut query = vec![("pageSize", "1000")];
            if let Some(cursor) = &cursor {
                query.push(("pageToken", cursor));
            }
            let doc = self
                .http
                .get(None, &query, Some(("x-goog-api-key", &self.key)), None)
                .await?;
            let rows = model_rows(&doc, "models")?;
            models.extend(rows.iter().filter_map(|row| {
                let id = row["name"].as_str()?.strip_prefix("models/")?;
                Some(ModelInfo {
                    display_name: row["displayName"].as_str().map(str::to_owned),
                    context_window: model_limit(&row["inputTokenLimit"]),
                    max_output: model_limit(&row["outputTokenLimit"]),
                    reasoning: row["thinking"].as_bool(),
                    chat: row["supportedGenerationMethods"]
                        .as_array()
                        .map(|methods| methods.iter().any(|method| method == "generateContent")),
                    ..ModelInfo::new(format!("gemini/{id}"))
                })
            }));
            let Some(token) = doc["nextPageToken"]
                .as_str()
                .filter(|token| !token.is_empty())
            else {
                return Ok(models);
            };
            if !seen.insert(token.to_owned()) {
                return Err(AgenkitError::provider("invalid Gemini model pagination"));
            }
            cursor = Some(token.to_owned());
        }
    }
}
