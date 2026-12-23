const MAX_SUMMARY_BYTES: usize = 16 * 1024;
const OPEN: &str = "<thought>";
const CLOSE: &str = "</thought>";

/// Keep a logical line together for client-side redaction. A completed heading
/// can reach the client while the provider is still producing the summary.
#[derive(Default)]
pub(super) struct Summary {
    pending: String,
    received: usize,
    preview: bool,
}

impl Summary {
    pub(super) fn push(&mut self, part: &str) -> Option<String> {
        let end = part.floor_char_boundary((MAX_SUMMARY_BYTES - self.received).min(part.len()));
        self.received += end;
        self.pending.push_str(&part[..end]);
        if self.preview {
            return None;
        }
        let text = clean_start(&self.pending);
        let head_end = text.find(['\n', '\r']);
        let close = text.find(CLOSE);
        let end = match (head_end, close) {
            (Some(line), Some(tag)) => line.min(tag),
            (Some(end), None) | (None, Some(end)) => end,
            (None, None) => return None,
        };
        let line = text[..end].trim_end();
        if line.is_empty() {
            return None;
        }
        let preview = if close == Some(end) {
            line.to_owned()
        } else {
            format!("{line}\n")
        };
        let remainder = if close == Some(end) {
            String::new()
        } else {
            text[end + 1..].to_owned()
        };
        self.pending = remainder;
        self.preview = true;
        Some(preview)
    }

    pub(super) fn finish(&mut self) -> Option<String> {
        let summary = std::mem::take(self);
        let text = clean_start(&summary.pending).trim_end();
        let text = text.strip_suffix(CLOSE).unwrap_or(text).trim_end();
        (!text.is_empty()).then(|| text.to_owned())
    }
}

fn clean_start(text: &str) -> &str {
    let text = text.trim_start();
    text.strip_prefix(OPEN).unwrap_or(text).trim_start()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_a_complete_safe_display_unit_before_the_summary_ends() {
        let mut summary = Summary::default();
        assert_eq!(summary.push("<thou"), None);
        assert_eq!(summary.push("ght>**Checking "), None);
        assert_eq!(
            summary.push("layout**\n\nI inspected"),
            Some("**Checking layout**\n".into())
        );
        assert_eq!(summary.push(" the transcript.</thought>"), None);
        assert_eq!(summary.finish(), Some("I inspected the transcript.".into()));
    }
}
