//! Image and video generation model shapes.

mod generation;

pub use super::Model;
pub use generation::{
    GenerationKind, GenerationModel, ImageGenerationConfig, VideoGenerationConfig,
    generation_models, lookup_generation,
};
