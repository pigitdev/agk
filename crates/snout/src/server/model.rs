use serde::{Deserialize, Serialize};
use snout_core::{CostEstimate, ModelRef, Usage};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingStyle {
    Adaptive,
    Budget,
}

/// Metadata reported by a model source. Missing fields are unknown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelInfo {
    pub id: ModelRef,
    pub display_name: Option<String>,
    pub family: Option<String>,
    /// Creation time as Unix seconds.
    pub created_at: Option<i64>,
    pub context_window: Option<u32>,
    /// Input tokens the model accepts, when less than its context window.
    pub max_input: Option<u32>,
    pub max_output: Option<u32>,
    pub vision: Option<bool>,
    pub pdf_input: Option<bool>,
    pub tools: Option<bool>,
    pub structured_output: Option<bool>,
    pub reasoning: Option<bool>,
    pub thinking_style: Option<ThinkingStyle>,
    pub effort_levels: Option<Vec<String>>,
    pub thinking_can_disable: Option<bool>,
    pub web_search: Option<bool>,
    pub image_output: Option<bool>,
    pub audio_input: Option<bool>,
    pub audio_output: Option<bool>,
    pub video_output: Option<bool>,
    /// Whether the API lists a chat-capable generation method.
    pub chat: Option<bool>,
    pub deprecated: Option<bool>,
}

impl ModelInfo {
    pub fn new(id: impl Into<ModelRef>) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }
}

/// A registry entry with independently sourced metadata and pricing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub info: ModelInfo,
    pub pricing: Option<Pricing>,
}

impl std::ops::Deref for Model {
    type Target = ModelInfo;
    fn deref(&self) -> &ModelInfo {
        &self.info
    }
}

impl From<ModelInfo> for Model {
    fn from(info: ModelInfo) -> Self {
        Self {
            info,
            pricing: None,
        }
    }
}

impl Model {
    pub fn new(id: impl Into<ModelRef>, context_window: u32, max_output: u32) -> Self {
        ModelInfo {
            context_window: Some(context_window),
            max_output: Some(max_output),
            ..ModelInfo::new(id)
        }
        .into()
    }

    pub fn estimate_cost(&self, usage: &Usage) -> Option<CostEstimate> {
        let micros = self.pricing.as_ref()?.cost_micros(usage)?;
        Some(CostEstimate::new("USD", micros as f64 / 1_000_000.0))
    }
}

/// USD per million tokens, with an optional charge per thousand web searches.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pricing {
    pub tiers: Vec<PriceTier>,
    pub web_search_per_1k: Option<f64>,
}

/// Each rate is in USD per million tokens. Omitted rates are unknown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PriceTier {
    pub up_to_prompt_tokens: Option<u64>,
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write_5m: Option<f64>,
    pub cache_write_1h: Option<f64>,
}

impl Pricing {
    /// Round the total charge up to an integer number of USD micro-dollars.
    /// Returns None if usage needs a rate the source did not provide.
    pub fn cost_micros(&self, usage: &Usage) -> Option<u64> {
        let prompt = usage
            .input_tokens
            .saturating_add(usage.cache_read_tokens)
            .saturating_add(usage.cache_creation_tokens);
        let tier = self
            .tiers
            .iter()
            .filter(|tier| tier.up_to_prompt_tokens.is_none_or(|limit| prompt <= limit))
            .min_by_key(|tier| (tier.up_to_prompt_tokens.is_none(), tier.up_to_prompt_tokens))?;
        let charges = [
            (usage.input_tokens, tier.input, 1.0),
            (usage.output_tokens, tier.output, 1.0),
            (usage.cache_read_tokens, tier.cache_read, 1.0),
            (usage.cache_write_5m_tokens(), tier.cache_write_5m, 1.0),
            (usage.cache_write_1h_tokens, tier.cache_write_1h, 1.0),
            (usage.web_search_requests, self.web_search_per_1k, 1_000.0),
        ];
        let total = charges
            .into_iter()
            .try_fold(0.0, |total, (count, rate, scale)| {
                if count == 0 {
                    return Some(total);
                }
                let rate = rate.filter(|rate| rate.is_finite() && *rate >= 0.0)?;
                Some(total + count as f64 * rate * scale)
            })?;
        (total.is_finite() && total < u64::MAX as f64).then(|| total.ceil() as u64)
    }
}
