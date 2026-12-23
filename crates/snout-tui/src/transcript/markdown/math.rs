use std::borrow::Cow;

use latex_to_unicode::{
    ast::MathNode,
    parser::Parser as MathParser,
    renderer::{RenderMode, Renderer},
};
use pulldown_cmark::{Event, Options, Parser, Tag};

use crate::text::width::display_width;

/// CommonMark math parses dollar delimiters. Translate LaTeX's backslash
/// delimiters in prose while leaving code, links and existing math intact.
pub(super) fn normalize_delimiters(input: &str, options: Options) -> Cow<'_, str> {
    if !input.contains(r"\(") && !input.contains(r"\[") {
        return Cow::Borrowed(input);
    }
    let mut protected: Vec<_> = Parser::new_ext(input, options)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Code(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. }) => Some(range),
            _ => None,
        })
        .collect();
    protected.sort_unstable_by_key(|range| range.start);
    let mut output = String::with_capacity(input.len());
    let mut copied = 0;
    for range in protected {
        if range.start >= copied {
            rewrite_prose(&input[copied..range.start], &mut output);
        }
        if range.end > copied {
            output.push_str(&input[range.start.max(copied)..range.end]);
            copied = range.end;
        }
    }
    rewrite_prose(&input[copied..], &mut output);
    Cow::Owned(output)
}

fn rewrite_prose(input: &str, output: &mut String) {
    let mut bytes = input.bytes().enumerate();
    let mut opening = None;
    let mut copied = 0;
    while let Some((index, byte)) = bytes.next() {
        if byte == b'\n' && matches!(opening, Some((_, b')'))) {
            opening = None;
        }
        if byte != b'\\' {
            continue;
        }
        let Some((_, next)) = bytes.next() else { break };
        match (opening, next) {
            (_, b'(') if !matches!(opening, Some((_, b']'))) => opening = Some((index, b')')),
            (None, b'[') => opening = Some((index, b']')),
            (Some((start, expected)), end) if expected == end => {
                let delimiter = if end == b')' { "$" } else { "$$" };
                let formula = input[start + 2..index].trim();
                if !formula.is_empty() {
                    output.push_str(&input[copied..start]);
                    output.push_str(delimiter);
                    output.push_str(formula);
                    output.push_str(delimiter);
                    copied = index + 2;
                }
                opening = None;
            }
            _ => {}
        }
    }
    output.push_str(&input[copied..]);
}

pub(super) fn render(input: &str, display: bool, width: Option<usize>) -> String {
    // The parser and layout walk nested AST nodes recursively. Bound compound
    // expressions and available work before handing them terminal transcript data.
    if input.len() > 4096
        || input
            .bytes()
            .filter(|byte| matches!(byte, b'{' | b'\\' | b'^' | b'_'))
            .take(129)
            .count()
            > 128
    {
        return input.to_owned();
    }
    let nodes = normalize_modulo(MathParser::new(input.trim()).parse());
    // The block backend renders a matrix on a character grid. Keep surrounding
    // operators and operands by using the inline backend for compound formulas.
    if display && matches!(&nodes[..], [MathNode::Matrix { .. }]) {
        let block = Renderer::new(RenderMode::Block).render(&nodes);
        if width.is_none_or(|width| block.lines().all(|line| display_width(line) <= width)) {
            return block;
        }
    }
    let rendered = Renderer::new(RenderMode::Inline).render(&nodes);
    if display && !rendered.is_empty() {
        format!("  {rendered}")
    } else {
        rendered
    }
}

fn normalize_modulo(nodes: Vec<MathNode>) -> Vec<MathNode> {
    let mut nodes = nodes.into_iter().peekable();
    let mut result = Vec::new();
    while let Some(node) = nodes.next() {
        match node {
            MathNode::Text(command) if matches!(command.as_str(), r"\bmod" | r"\mod") => {
                result.push(MathNode::Space(" mod ".to_owned()));
            }
            MathNode::Text(command) if command == r"\pmod" => {
                while matches!(nodes.peek(), Some(MathNode::Space(_))) {
                    nodes.next();
                }
                if let Some(MathNode::Group(group)) =
                    nodes.next_if(|next| matches!(next, MathNode::Group(_)))
                {
                    result.push(MathNode::Text(" (mod ".to_owned()));
                    result.push(MathNode::Group(normalize_modulo(group)));
                    result.push(MathNode::Text(")".to_owned()));
                } else {
                    result.push(MathNode::Text(command));
                }
            }
            MathNode::Group(group) => result.push(MathNode::Group(normalize_modulo(group))),
            other => result.push(other),
        }
    }
    result
}
