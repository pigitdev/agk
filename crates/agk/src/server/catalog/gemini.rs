use super::{Model, ModelPricing};

/// Chat models configured through the Gemini OpenAI-compatible endpoint.
pub(super) fn models() -> [Model; 2] {
    // Context and capability limits: https://aistudio.google.com/docs/models
    // Standard text/image pricing: https://aistudio.google.com/docs/pricing
    [
        Model {
            reasoning: true,
            pricing: ModelPricing {
                input: 1.50,
                output: 7.50,
                cache_read: 0.075,
                cache_creation: 0.0,
            },
            ..Model::new("gemini/gemini-4-hydrogen", 1_048_576, 65_536)
        },
        Model {
            reasoning: true,
            pricing: ModelPricing {
                input: 0.75,
                output: 3.75,
                cache_read: 0.075,
                cache_creation: 0.0,
            },
            ..Model::new("gemini/gemini-3.8-flash", 1_048_576, 65_536)
        },
    ]
}
