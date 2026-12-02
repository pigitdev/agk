use serde_json::Value;

use super::ProviderArg;

pub(super) fn marked_for_retirement(provider: ProviderArg, entry: &Value) -> bool {
    matches!(entry["lifecycle"].as_str(), Some("deprecated" | "retired"))
        || provider == ProviderArg::OpenRouter
            && entry["expiration_date"]
                .as_str()
                .is_some_and(|date| !date.trim().is_empty())
}

/// Provider notices supplement listings that include legacy IDs without a
/// lifecycle field. This also keeps known retirements out of offline results.
pub(super) fn outdated_id(provider: ProviderArg, id: &str) -> bool {
    let legacy: &[&str] = match provider {
        // https://aistudio.google.com/docs/deprecations
        ProviderArg::Gemini => {
            if matches!(id, "gemini-2.5-flash-lite" | "gemini-3.5-flash-lite") {
                return false;
            }
            &[
                "gemini-2.0",
                "gemini-2.5-pro",
                "gemini-2.5-flash",
                "gemini-2.5-computer-use-preview",
                "gemini-3-pro-preview",
                "gemini-3.1-flash-lite-preview",
                "gemini-3.5-flash",
                "gemini-3.7-flash",
            ]
        }
        // https://platform.claude.com/docs/en/about-claude/model-deprecations
        ProviderArg::Anthropic => &[
            "claude-3",
            "claude-mythos-preview",
            "claude-opus-4-5",
            "claude-opus-4-1",
            "claude-opus-4-20250514",
            "claude-sonnet-4-5",
            "claude-sonnet-4-20250514",
        ],
        // https://developers.openai.com/api/docs/deprecations
        ProviderArg::OpenAi => &[
            "gpt-4-0314",
            "gpt-4-0613",
            "gpt-4-1106-preview",
            "gpt-4-0125-preview",
            "gpt-4-32k",
            "gpt-4-turbo",
            "gpt-4-vision-preview",
            "gpt-4-1106-vision-preview",
            "gpt-4.1",
            "gpt-4o",
            "gpt-4.5-preview",
            "chatgpt-4o-latest",
            "o1-mini",
            "o1-preview",
        ],
        // https://www.alibabacloud.com/help/en/model-studio/model-depreciation
        // https://www.alibabacloud.com/notice/detail?_p_lc=1&id=2217
        ProviderArg::Qwen => &[
            "qwen3.5-plus",
            "qwen3.5-397b-a17b",
            "qwen4-max-preview",
            "qwen3-coder-plus-2025-07-22",
            "qwen3-coder-plus-2025-09-23",
            "qwen3-max-2025-09-23",
            "qwen3-max-2026-01-23",
            "qwen3-next-80b-a3b",
            "qwen3-30b-a3b",
            "qwen3-235b-a22b",
            "qwen3-32b",
            "qwen3-14b",
            "qwen3-8b",
            "qwen3-coder-next",
            "qwen3-coder-30b-a3b-instruct",
            "qwen3-coder-480b-a35b-instruct",
            "deepseek-v3",
            "deepseek-v3.1",
            "deepseek-v3.2",
            "deepseek-r1",
            "glm-4.6",
            "glm-4.7",
            "kimi-k2-thinking",
        ],
        ProviderArg::Mock | ProviderArg::OpenRouter => &[],
    };
    legacy.iter().any(|name| {
        id == *name
            || id
                .strip_prefix(name)
                .is_some_and(|suffix| suffix.starts_with('-'))
    }) || provider == ProviderArg::OpenAi && id == "gpt-4"
}
