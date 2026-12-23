//! Answer an open question by editing the plan file's own text.
//!
//! The file belongs to the person as much as to Snout: comments, spacing and
//! wording they added stay. Only the answered question's lines go, the rest
//! are renumbered, and one decision line is added.

use super::parse;

/// Answer open question `question_index` (0-based) with `choice_number` in
/// `source`, the plan file as it is on disk now. Returns the new file text.
///
/// The result is parsed again and must hold exactly the expected questions
/// and decisions; otherwise nothing is returned to write.
pub fn answer_question_in_text(
    source: &str,
    question_index: usize,
    choice_number: u32,
    time: &str,
    author: &str,
) -> Result<String, String> {
    let current = parse(source).map_err(|error| format!("The plan file doesn't parse: {error}"))?;
    let mut expected = current.clone();
    let decision = expected
        .answer_open_question(question_index, choice_number, Some(time), author)
        .map_err(str::to_owned)?;

    let mut lines: Vec<String> = source.split_inclusive('\n').map(str::to_owned).collect();
    if let Some(last) = lines.last_mut()
        && !last.ends_with('\n')
    {
        last.push('\n');
    }

    remove_question(&mut lines, question_index)?;
    add_decision(&mut lines, &format!("- {time} {author}: {decision}\n"));

    let edited = lines.concat();
    let reparsed =
        parse(&edited).map_err(|error| format!("The answered plan doesn't parse: {error}"))?;
    if reparsed.open_questions != expected.open_questions
        || reparsed.decisions != expected.decisions
    {
        return Err("The plan file couldn't be edited safely; answer it in the editor".to_owned());
    }
    Ok(edited)
}

/// Where a `## name` section runs: its heading line and the line after its
/// last, which is the next heading or the end.
fn section(lines: &[String], name: &str) -> Option<(usize, usize)> {
    let start = lines.iter().position(|line| {
        line.strip_prefix("## ")
            .is_some_and(|heading| heading.trim() == name)
    })?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.starts_with("## "))
        .map_or(lines.len(), |offset| start + 1 + offset);
    Some((start, end))
}

/// A question starts on an unindented, non-blank line in the section.
fn is_question_line(line: &str) -> bool {
    !line.trim().is_empty() && !line.starts_with(' ') && !line.starts_with('\t')
}

fn remove_question(lines: &mut Vec<String>, index: usize) -> Result<(), String> {
    let (heading, end) =
        section(lines, "Open questions").ok_or("The plan has no open questions")?;
    let starts: Vec<usize> = (heading + 1..end)
        .filter(|at| is_question_line(&lines[*at]))
        .collect();
    let start = *starts.get(index).ok_or("No open question at that index")?;
    let mut stop = starts.get(index + 1).copied().unwrap_or(end);
    // Blank lines after the question stay, so the spacing around it holds.
    while stop > start + 1 && lines[stop - 1].trim().is_empty() {
        stop -= 1;
    }
    lines.drain(start..stop);

    let (heading, end) =
        section(lines, "Open questions").ok_or("The plan has no open questions")?;
    let remaining: Vec<usize> = (heading + 1..end)
        .filter(|at| is_question_line(&lines[*at]))
        .collect();
    if remaining.is_empty() {
        lines.drain(heading..end);
        return Ok(());
    }
    for (number, at) in remaining.into_iter().enumerate() {
        let line = &lines[at];
        let digits = line.chars().take_while(char::is_ascii_digit).count();
        lines[at] = format!("{}{}", number + 1, &line[digits..]);
    }
    Ok(())
}

pub(super) fn add_decision(lines: &mut Vec<String>, decision: &str) {
    if let Some((heading, end)) = section(lines, "Decisions") {
        let last = (heading + 1..end)
            .rev()
            .find(|at| !lines[*at].trim().is_empty())
            .unwrap_or(heading);
        lines.insert(last + 1, decision.to_owned());
        return;
    }
    let block = [
        "## Decisions\n".to_owned(),
        decision.to_owned(),
        "\n".to_owned(),
    ];
    if let Some((progress, _)) = section(lines, "Progress") {
        lines.splice(progress..progress, block);
    } else {
        if lines.last().is_some_and(|line| !line.trim().is_empty()) {
            lines.push("\n".to_owned());
        }
        lines.extend(block.into_iter().take(2));
    }
}
