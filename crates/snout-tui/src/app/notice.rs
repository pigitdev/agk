use std::time::{Duration, Instant};

use ratatui::{
    Frame,
    layout::Rect,
    style::Color,
    text::{Line, Span},
    widgets::Paragraph,
};
use serde_json::Value;
use snout_core::ProviderFailure;

use crate::{
    surface,
    text::{safe_text, width::display_width},
};

pub(super) struct Notice {
    pub text: String,
    pub detail: String,
    pub warning: bool,
    pub retryable: bool,
}

impl Notice {
    pub fn info(text: String) -> Self {
        Self::new(text, false, false)
    }

    pub fn error(text: &str) -> Self {
        Self::new(text.to_owned(), false, false)
    }

    pub fn warning(text: &str) -> Self {
        Self::new(text.to_owned(), true, false)
    }

    pub fn from_stop_reason(reason: &str, has_reply: bool) -> Option<Self> {
        let message = match reason {
            "max_turn_requests" => "Tool step limit reached · Send a follow-up to continue",
            "max_tokens" => "Conversation context limit reached",
            "refusal" => "The model declined the request",
            "end_turn" if !has_reply => "The model ended the turn without a text reply",
            _ => return None,
        };
        Some(Self::warning(message))
    }

    fn new(text: String, warning: bool, retryable: bool) -> Self {
        let detail = safe_text(&text);
        Self {
            text: detail
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default()
                .replace('\t', " "),
            detail,
            warning,
            retryable,
        }
    }

    pub fn from_rpc(error: &Value, provider: &str, model: &str) -> Option<Self> {
        let message = error["message"].as_str()?;
        let detail = error["data"]["detail"].as_str().unwrap_or(message);
        let retryable = error["data"]["retryable"] == true;
        let Ok(kind) = serde_json::from_value::<ProviderFailure>(error["data"]["kind"].clone())
        else {
            let mut notice = Self::new(message.to_owned(), retryable, retryable);
            notice.detail = safe_text(detail);
            return Some(notice);
        };
        let warning = kind.retryable() || kind == ProviderFailure::OutputLimit;
        let model = model.split_once('/').map_or(model, |(_, id)| id);
        let selected = if model.is_empty() { provider } else { model };
        let text = match kind {
            ProviderFailure::Unavailable => format!("Service error for {selected}"),
            ProviderFailure::ConnectionFailed => format!("Could not reach {provider}"),
            ProviderFailure::RequestTimedOut => format!("Request timed out for {selected}"),
            ProviderFailure::RateLimited => format!("{provider} rate limit reached"),
            ProviderFailure::RequestRejected => format!("Request rejected for {selected}"),
            ProviderFailure::StreamInterrupted => format!("{provider} response interrupted"),
            ProviderFailure::InvalidResponse => format!("{provider} returned an invalid response"),
            ProviderFailure::InvalidToolArguments => {
                format!("{provider} returned invalid tool arguments")
            }
            ProviderFailure::OutputLimit => format!("{provider} output limit reached"),
            ProviderFailure::Refused => format!("{provider} declined the request"),
        };
        let mut notice = Self::new(text, warning, retryable);
        notice.detail = safe_text(detail);
        Some(notice)
    }

    pub fn render(&self, frame: &mut Frame<'_>, area: Rect, hint: Option<&str>) {
        let accent = if self.warning {
            surface::warning()
        } else {
            surface::ink(Color::Rgb(132, 26, 45), Color::Rgb(255, 166, 177)).bold()
        };
        let mut strip = surface::ink(Color::Rgb(38, 33, 37), Color::Rgb(251, 235, 233));
        if surface::color_enabled() {
            let background = match (surface::light_background(), self.warning) {
                (true, true) => Color::Rgb(253, 239, 213),
                (true, false) => Color::Rgb(249, 232, 235),
                (false, true) => Color::Rgb(53, 40, 27),
                (false, false) => Color::Rgb(57, 32, 39),
            };
            strip = strip.bg(background);
        }
        let width = usize::from(area.width);
        let action = hint
            .filter(|hint| {
                let minimum = if self.retryable {
                    19
                } else {
                    display_width(&self.text) + 6
                };
                width >= display_width(hint) + minimum
            })
            .unwrap_or_default();
        let prefix = if self.warning { " ! " } else { " × " };
        let action_width = display_width(action);
        let budget = width.saturating_sub(
            3 + if action.is_empty() {
                0
            } else {
                action_width + 3
            },
        );
        let text = surface::fit(&self.text, budget);
        let mut spans = vec![Span::styled(prefix, accent), Span::raw(text)];
        if !action.is_empty() {
            spans.push(Span::raw("   "));
            spans.push(Span::styled(action, accent));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)).style(strip), area);
    }
}

pub(super) struct Flash {
    pub text: String,
    pub expires: Instant,
}

impl Flash {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: safe_text(&text.into()).replace(['\n', '\t'], " "),
            expires: Instant::now() + Duration::from_secs(3),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_turn_with_no_reply_or_a_reached_limit_has_a_notice() {
        assert_eq!(
            Notice::from_stop_reason("end_turn", false).unwrap().text,
            "The model ended the turn without a text reply"
        );
        assert!(Notice::from_stop_reason("end_turn", true).is_none());
        for has_reply in [false, true] {
            let notice = Notice::from_stop_reason("max_turn_requests", has_reply).unwrap();
            assert!(notice.text.contains("Tool step limit reached"));
            assert!(!notice.retryable);
        }
    }

    #[test]
    fn distinguishes_model_service_errors_from_connection_failures_and_timeouts() {
        let notice = |kind| {
            Notice::from_rpc(
                &json!({"message":"sanitized provider error","data":{"kind":kind,"retryable":true}}),
                "Gemini",
                "gemini/gemini-4-neon",
            )
            .unwrap()
            .text
        };
        assert_eq!(
            notice(ProviderFailure::Unavailable),
            "Service error for gemini-4-neon"
        );
        assert_eq!(
            notice(ProviderFailure::ConnectionFailed),
            "Could not reach Gemini"
        );
        assert_eq!(
            notice(ProviderFailure::RequestTimedOut),
            "Request timed out for gemini-4-neon"
        );
    }
}
