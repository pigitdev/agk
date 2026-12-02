use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

/// Produce only the fields AGK needs from https://models.dev/api.json.
pub(super) fn write(raw: &str, output_dir: &str) -> Result<(), Box<dyn Error>> {
    let document: Value = serde_json::from_str(raw)?;
    let mut models = BTreeMap::new();
    for (source, namespace) in [
        ("anthropic", "anthropic"),
        ("openai", "openai"),
        ("google", "gemini"),
        ("alibaba", "qwen"),
        ("alibaba-cn", "qwen"),
        ("openrouter", "openrouter"),
    ] {
        let entries = document[source]["models"]
            .as_object()
            .ok_or_else(|| format!("missing {source} model data"))?;
        for (id, record) in entries {
            let options = record["reasoning_options"].as_array().into_iter().flatten();
            let mut levels = Vec::new();
            let mut toggle = false;
            let mut budget = false;
            for option in options {
                match option["type"].as_str() {
                    Some("toggle") => toggle = true,
                    Some("budget_tokens") => budget = true,
                    Some("effort") => {
                        levels.extend(
                            option["values"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|value| {
                                    let level = value.as_str()?;
                                    matches!(
                                        level,
                                        "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                                    )
                                    .then_some(level)
                                }),
                        );
                    }
                    _ => {}
                }
            }
            if !levels.is_empty() {
                levels.insert(0, "off");
            }
            let deprecated = matches!(record["status"].as_str(), Some("deprecated" | "retired"));
            let vision = record["modalities"]["input"]
                .as_array()
                .map(|inputs| inputs.iter().any(|input| input == "image"));
            models.entry(format!("{namespace}/{id}")).or_insert_with(|| {
                json!({"efforts": levels, "toggle": toggle, "budget": budget, "deprecated": deprecated,"vision":vision})
            });
        }
    }
    let path = Path::new(output_dir).join("provider_capabilities.json");
    let encoded = models
        .iter()
        .map(|(id, capabilities)| {
            Ok(format!(
                "  {}: {}",
                serde_json::to_string(id)?,
                serde_json::to_string(capabilities)?,
            ))
        })
        .collect::<Result<Vec<_>, serde_json::Error>>()?;
    fs::write(&path, format!("{{\n{}\n}}\n", encoded.join(",\n")))?;
    eprintln!(
        "wrote {} model capabilities to {}",
        models.len(),
        path.display()
    );
    Ok(())
}
