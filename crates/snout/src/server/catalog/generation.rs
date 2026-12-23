//! Image and video generation models, read from the model registry.
//!
//! These models (Seedream image, Seedance video, GPT Image, Sora, Veo) are
//! **tool territory** (RFC-122 §4): they never enter the chat loop, so none
//! of the chat catalog's gates apply. What an app's `image.generate` /
//! `video.generate` tool wants is to know which listed models make images or
//! video and whether they take an image to start from. The model list says
//! so: the Models.dev catalogue gives each model's input and output
//! modalities, refreshed with the rest of the registry. How many images a
//! request may ask for, and whether a model streams, are not listed, so the
//! provider answers those.

use snout_core::{AgenkitError, AgenkitResult, ModelRef};

use crate::server::ModelInfo;

/// What a generation model produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenerationKind {
    /// Still images.
    Image,
    /// Video.
    Video,
}

impl GenerationKind {
    /// What `model` generates, by its listed output: `None` for a model the
    /// list does not mark as making images or video. A model listed with
    /// both makes video.
    pub fn of(model: &ModelInfo) -> Option<Self> {
        if model.video_output == Some(true) {
            Some(Self::Video)
        } else if model.image_output == Some(true) {
            Some(Self::Image)
        } else {
            None
        }
    }
}

/// One image or video generation model an app tool can offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenerationModel {
    /// The `"provider/model"` id.
    pub id: ModelRef,
    /// What it produces.
    pub kind: GenerationKind,
    /// Accepts image input (image-to-image editing or image-to-video): the
    /// RFC-122 §2.1 chaining input. `None` when the list does not say.
    pub image_input: Option<bool>,
}

impl GenerationModel {
    /// The generation model `model` describes, if it makes images or video.
    pub fn from_info(model: &ModelInfo) -> Option<Self> {
        Some(Self {
            id: model.id.clone(),
            kind: GenerationKind::of(model)?,
            image_input: model.vision,
        })
    }
}

/// The image and video models among `models`, such as a registry's
/// [`all`](crate::server::ModelRegistry::all), in their order.
pub fn generation_models<'a, I>(models: I) -> Vec<GenerationModel>
where
    I: IntoIterator<Item = &'a ModelInfo>,
{
    models
        .into_iter()
        .filter_map(GenerationModel::from_info)
        .collect()
}

/// Knobs for an image-generation tool call, shaped on what the grounded
/// provider (Seedream) actually takes. Serde + `JsonSchema` so an app tool
/// embeds it directly in its typed input:
///
/// ```ignore
/// #[derive(Deserialize, schemars::JsonSchema)]
/// struct ImageGenIn {
///     prompt: String,
///     #[serde(default, flatten)]
///     config: ImageGenerationConfig,
/// }
/// ```
///
/// Per-call *inputs* stay out on purpose: the prompt and any source-image
/// artifact refs (RFC-122 §2.1 chaining → §2.2 `derived_from` lineage) are
/// the tool's own fields, so lineage is declared explicitly, never smuggled
/// through config.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ImageGenerationConfig {
    /// Output size — a provider preset (Seedream `"1K"`/`"2K"`/`"4K"`) or
    /// exact dimensions (`"2048x2048"`, OpenAI `"1024x1536"`). `None` ⇒ the
    /// provider default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Aspect ratio for providers that take it separately from `size`
    /// (Gemini `aspect_ratio`: `"1:1"`, `"16:9"`, `"21:9"`, ...). A provider
    /// that expresses ratio through `size` dimensions ignores it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<String>,
    /// Quality preset where the provider has one (OpenAI `"low"` /
    /// `"medium"` / `"high"` / `"auto"`). `None` ⇒ the provider default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    /// Batch generation: produce a set of up to this many images (Seedream
    /// `sequential_image_generation`, OpenAI `n`). How many a model allows is
    /// the provider's to say. Maps to an RFC-122 §5.3 group's `expected`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_images: Option<u32>,
    /// Stream incremental output, where the model can. The fold is
    /// provider-defined and the wrapping tool maps it onto RFC-122 §5:
    /// Seedream SSE emits each completed image of a batch (one `group.put`
    /// per event); OpenAI `partial_images` emits progressive previews of one
    /// image (`MediaStream` `Preview` chunks, then `finish_with`).
    pub stream: bool,
    /// Provider watermarking, where the provider exposes the knob (Seedream;
    /// Gemini's SynthID and OpenAI's C2PA metadata are always-on and ignore
    /// it). Default on, matching provider defaults.
    pub watermark: bool,
    /// Deterministic seed, when reproducibility matters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Provider-specific request fields, merged verbatim into the wire call
    /// by the wrapping tool — the same escape hatch as
    /// [`GenerateRequest::provider_options`](crate::server::GenerateRequest):
    /// OpenAI `background`/`partial_images`/`moderation`, Gemini
    /// `image_config` extras, Seedream extras. Prefer a typed knob where one
    /// exists.
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub provider_options: serde_json::Map<String, serde_json::Value>,
}

impl Default for ImageGenerationConfig {
    fn default() -> Self {
        Self {
            size: None,
            ratio: None,
            quality: None,
            max_images: None,
            stream: false,
            watermark: true,
            seed: None,
            provider_options: serde_json::Map::new(),
        }
    }
}

impl ImageGenerationConfig {
    /// Reject a config no provider can honor, before any provider call
    /// (work-or-loud): a batch of no images, or an image config aimed at a
    /// model the model list says makes video. `model` is the model's entry
    /// in the registry, if it has one; how many images a model makes per
    /// request and whether it streams are left to the provider.
    pub fn validate(&self, model: Option<&ModelInfo>) -> AgenkitResult<()> {
        if self.max_images == Some(0) {
            return Err(AgenkitError::config(
                "max_images must be at least 1".to_string(),
            ));
        }
        if let Some(model) = model
            && let Some(kind) = GenerationKind::of(model)
            && kind != GenerationKind::Image
        {
            return Err(AgenkitError::config(format!(
                "model `{}` generates {kind:?}, not images",
                model.id
            )));
        }
        Ok(())
    }
}

/// Knobs for a video-generation tool call, shaped on what the grounded
/// provider (Seedance, async task API) actually takes. Same embedding story
/// as [`ImageGenerationConfig`]; the prompt and any first-frame source-image
/// artifact ref (image-to-video, §2.1) are the tool's own input fields.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct VideoGenerationConfig {
    /// Clip length in seconds. `None` ⇒ the provider default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u32>,
    /// Output resolution preset (`"480p"`, `"720p"`, `"1080p"`). `None` ⇒
    /// the provider default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    /// Aspect ratio (`"16:9"`, `"9:16"`, `"1:1"`, `"adaptive"` — adaptive
    /// derives from the source image on image-to-video). `None` ⇒ the
    /// provider default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<String>,
    /// Generate synchronized audio, where the model supports it (Seedance
    /// 2.0, Veo). `None` ⇒ the provider default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    /// Hold the camera fixed (no provider-invented camera motion).
    pub camera_fixed: bool,
    /// Provider watermarking, where the provider exposes the knob (always-on
    /// provenance metadata elsewhere ignores it). Default on.
    pub watermark: bool,
    /// Deterministic seed, when reproducibility matters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Provider-specific request fields, merged verbatim into the wire call
    /// by the wrapping tool (Sora exact `size` dimensions, Veo
    /// `negative_prompt`, ...). Prefer a typed knob where one exists.
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub provider_options: serde_json::Map<String, serde_json::Value>,
}

impl Default for VideoGenerationConfig {
    fn default() -> Self {
        Self {
            duration_seconds: None,
            resolution: None,
            ratio: None,
            audio: None,
            camera_fixed: false,
            watermark: true,
            seed: None,
            provider_options: serde_json::Map::new(),
        }
    }
}

impl VideoGenerationConfig {
    /// Reject a video config aimed at a model the model list says makes
    /// images (see [`ImageGenerationConfig::validate`]). A model without a
    /// registry entry passes; the provider decides.
    pub fn validate(&self, model: Option<&ModelInfo>) -> AgenkitResult<()> {
        if let Some(model) = model
            && let Some(kind) = GenerationKind::of(model)
            && kind != GenerationKind::Video
        {
            return Err(AgenkitError::config(format!(
                "model `{}` generates {kind:?}, not video",
                model.id
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(id: &str, image_output: bool, video_output: bool, vision: bool) -> ModelInfo {
        ModelInfo {
            image_output: Some(image_output),
            video_output: Some(video_output),
            vision: Some(vision),
            ..ModelInfo::new(id)
        }
    }

    #[test]
    fn listed_outputs_say_what_a_model_generates() {
        let image = listed("openai/gpt-image-2", true, false, true);
        let video = listed("vercel/bytedance/seedance-2.5", false, true, false);
        let chat = listed("anthropic/claude-opus-5-5", false, false, true);
        let unknown = ModelInfo::new("other/imagegen-x");

        assert_eq!(GenerationKind::of(&image), Some(GenerationKind::Image));
        assert_eq!(GenerationKind::of(&video), Some(GenerationKind::Video));
        assert_eq!(GenerationKind::of(&chat), None);
        assert_eq!(GenerationKind::of(&unknown), None);

        let models = generation_models([&chat, &image, &video, &unknown]);
        assert_eq!(
            models,
            vec![
                GenerationModel {
                    id: ModelRef::new("openai/gpt-image-2"),
                    kind: GenerationKind::Image,
                    image_input: Some(true),
                },
                GenerationModel {
                    id: ModelRef::new("vercel/bytedance/seedance-2.5"),
                    kind: GenerationKind::Video,
                    image_input: Some(false),
                },
            ]
        );
    }

    #[test]
    fn configs_are_checked_against_the_listed_kind_only() {
        let image = listed("openai/gpt-image-2", true, false, true);
        let video = listed("openai/sora-2", false, true, true);

        let batch = ImageGenerationConfig {
            max_images: Some(64),
            stream: true,
            ..ImageGenerationConfig::default()
        };
        // Batch size and streaming are the provider's to accept or refuse.
        assert!(batch.validate(Some(&image)).is_ok());
        assert!(batch.validate(None).is_ok());
        let err = batch.validate(Some(&video)).unwrap_err();
        assert!(err.to_string().contains("not images"), "{err}");
        let none = ImageGenerationConfig {
            max_images: Some(0),
            ..ImageGenerationConfig::default()
        };
        assert!(none.validate(Some(&image)).is_err());

        let clip = VideoGenerationConfig {
            audio: Some(true),
            ..VideoGenerationConfig::default()
        };
        assert!(clip.validate(Some(&video)).is_ok());
        assert!(clip.validate(None).is_ok());
        let err = clip.validate(Some(&image)).unwrap_err();
        assert!(err.to_string().contains("not video"), "{err}");
    }

    #[test]
    fn configs_round_trip_serde_with_partial_json() {
        // Tool args arrive as partial JSON: absent fields take defaults
        // (watermark stays on), and defaults serialize compactly.
        let config: ImageGenerationConfig =
            serde_json::from_str(r#"{"size":"2K","max_images":4}"#).unwrap();
        assert!(config.watermark);
        assert!(!config.stream);
        assert_eq!(config.max_images, Some(4));

        let json = serde_json::to_string(&ImageGenerationConfig::default()).unwrap();
        assert!(!json.contains("size"), "{json}");
        let back: ImageGenerationConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ImageGenerationConfig::default());

        let video: VideoGenerationConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(video, VideoGenerationConfig::default());
    }
}
