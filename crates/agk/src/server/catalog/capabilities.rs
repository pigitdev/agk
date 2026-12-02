use std::collections::BTreeMap;
use std::sync::OnceLock;

use agk_core::{ModelRef, ThinkingLevel};
use serde::Deserialize;

/// Provider-specific reasoning controls and lifecycle from the Models.dev
/// snapshot. Regenerate with `cargo run -p gen-model-catalog -- --capabilities`.
#[derive(Clone, Debug, Deserialize)]
pub struct ModelCapabilities {
    pub efforts: Vec<ThinkingLevel>,
    pub toggle: bool,
    pub budget: bool,
    pub deprecated: bool,
    pub vision: Option<bool>,
}

/// Model vision capability, with explicit registrations and presets taking precedence.
pub fn model_vision(model: &ModelRef) -> Option<bool> {
    super::lookup(model)
        .map(|model| model.vision)
        .or_else(|| routed_model_capabilities(model).and_then(|capabilities| capabilities.vision))
}

pub fn model_capabilities(model: &ModelRef) -> Option<&'static ModelCapabilities> {
    static CAPABILITIES: OnceLock<BTreeMap<String, ModelCapabilities>> = OnceLock::new();
    CAPABILITIES
        .get_or_init(|| {
            // Generated and round-trip checked by the catalogue generator.
            serde_json::from_str(include_str!("provider_capabilities.json"))
                .expect("invalid generated provider capabilities")
        })
        .get(model.as_str())
}

/// Capabilities of the model as routed by AGK. A gateway can publish its own
/// metadata, otherwise a recognizable OpenRouter ID can use its vendor's.
pub fn routed_model_capabilities(model: &ModelRef) -> Option<&'static ModelCapabilities> {
    model_capabilities(model).or_else(|| {
        if model.provider() != Some("openrouter") {
            return None;
        }
        let id = model.model();
        let underlying = match id.strip_prefix("google/") {
            Some(name) => ModelRef::new(format!("gemini/{name}")),
            None => ModelRef::new(id),
        };
        model_capabilities(&underlying)
    })
}
