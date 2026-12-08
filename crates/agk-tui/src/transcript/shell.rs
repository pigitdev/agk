use std::path::Path;

use ratatui::text::{Line, Span};
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    surface,
    text::{safe_text, width::display_width},
};

use super::highlight::code_lines;

// Display the evaluated script for shell calls. Direct argv is shell-quoted so
// metacharacters in a literal argument retain their meaning in the preview.
fn source(arguments: &Value) -> Option<String> {
    let argv: Vec<_> = arguments["command"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let source = if arguments["shell"] == true {
        argv.join(" ")
    } else if let [shell, flag, script] = argv.as_slice()
        && matches!(
            Path::new(shell).file_name().and_then(|name| name.to_str()),
            Some("sh" | "bash" | "dash" | "zsh" | "ksh")
        )
        && matches!(*flag, "-c" | "-lc" | "-cl")
    {
        (*script).to_owned()
    } else {
        shlex::try_join(argv.iter().copied()).unwrap_or_else(|_| argv.join(" "))
    };
    Some(safe_text(&source).replace('\t', "    "))
}

pub(super) fn lines(arguments: &Value) -> Option<Vec<Line<'static>>> {
    let source = source(arguments)?;
    Some(code_lines(&source, "bash"))
}

pub(super) fn preview(command: &[Line<'static>], width: usize) -> Vec<Span<'static>> {
    let Some(first) = command.first().filter(|_| width > 0) else {
        return Vec::new();
    };
    if command.len() == 1 && first.width() <= width {
        return first.spans.clone();
    }
    let mut remaining = width - 1;
    let mut spans = Vec::new();
    for span in &first.spans {
        let mut end = 0;
        for glyph in span.content.graphemes(true) {
            let cells = display_width(glyph);
            if cells > remaining {
                break;
            }
            remaining -= cells;
            end += glyph.len();
        }
        if end > 0 {
            spans.push(Span::styled(span.content[..end].to_owned(), span.style));
        }
        if end < span.content.len() {
            break;
        }
    }
    spans.push(Span::styled("…", surface::quiet()));
    spans
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn literal_arguments_are_quoted_and_shell_scripts_keep_their_operators() {
        let argv = json!({"command": ["rg", "--fixed-strings", "a | b", ""]});
        assert_eq!(
            source(&argv).as_deref(),
            Some("rg --fixed-strings 'a | b' ''")
        );

        let script = "rg --glob '*.rs' \"fn main\" | head -n 3\nprintf '%s' \"$PWD\"";
        let wrapped = json!({"command": ["/bin/bash", "-lc", script]});
        let shell = json!({"shell":true, "command":[script]});
        assert_eq!(source(&wrapped).as_deref(), Some(script));
        assert_eq!(source(&shell).as_deref(), Some(script));
        assert_eq!(
            lines(&wrapped)
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            script.lines().collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_shell_grammar_colors_a_pipeline_and_preview_keeps_the_spans() {
        let script = "rg --glob '*.rs' \"fn main\" | head -n 3";
        let highlighted = lines(&json!({"shell":true,"command":[script]})).unwrap();
        let row = &highlighted[0];
        assert_eq!(row.to_string(), script);
        if surface::color_enabled() {
            let color_at = |target: &str| {
                let position = script.find(target).unwrap();
                let mut offset = 0;
                row.spans
                    .iter()
                    .find(|span| {
                        offset += span.content.len();
                        offset > position
                    })
                    .unwrap()
                    .style
                    .fg
            };
            let string = color_at("'*.rs'");
            let executable = color_at("rg");
            assert_ne!(string, executable, "{:?}", row.spans);
            assert_ne!(color_at("glob"), executable, "{:?}", row.spans);
            assert_ne!(color_at("|"), string, "{:?}", row.spans);
        }
        let preview = Line::from(preview(&highlighted, 17));
        assert!(preview.width() <= 17);
        assert_eq!(preview.to_string(), "rg --glob '*.rs'…");
        assert_eq!(preview.spans.first().unwrap().style, row.spans[0].style);
    }
}
