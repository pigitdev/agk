//! Reading what the ship's agents answer.

use agenkitty_core::ship::{Finding, FindingState};
use serde::Deserialize;

#[derive(Deserialize)]
struct Found {
    file: String,
    #[serde(default)]
    line: Option<u64>,
    problem: String,
}

/// The review's findings, from the last JSON list it wrote.
pub(super) fn findings(text: &str) -> Option<Vec<Finding>> {
    let end = text.rfind(']')?;
    let found = text[..=end]
        .rmatch_indices('[')
        .find_map(|(start, _)| serde_json::from_str::<Vec<Found>>(&text[start..=end]).ok())?;
    Some(
        found
            .into_iter()
            .map(|found| Finding {
                place: match found.line {
                    Some(line) => format!("{}:{line}", found.file),
                    None => found.file,
                },
                problem: found.problem,
                state: FindingState::Open,
                answer: None,
            })
            .collect(),
    )
}

/// How each numbered finding went: `2: NOT REAL why`.
pub(super) fn settled(text: &str) -> Vec<(usize, FindingState, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim().trim_start_matches(['-', '*', ' ']);
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            let number = line[..digits].parse().ok()?;
            let rest = line[digits..].trim_start_matches([':', '.', ')', ' ', '*']);
            let (state, why) = if let Some(why) = rest.strip_prefix("FIXED") {
                (FindingState::Fixed, why)
            } else {
                (FindingState::NotReal, rest.strip_prefix("NOT REAL")?)
            };
            Some((number, state, clean(why)))
        })
        .collect()
}

/// What an agent decided about a check, a comment or a conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Fixed(String),
    Done(String),
    Flaky(String),
    Stuck(String),
    Ask {
        question: String,
        replies: Vec<String>,
    },
    Nothing,
}

pub(super) fn answer(text: &str) -> Option<Answer> {
    let mut lines = text.lines().map(str::trim);
    while let Some(line) = lines.next() {
        let line = line.trim_start_matches(['*', '#', ' ']);
        if line.trim_end_matches(['.', '*']) == "NOTHING" || line.starts_with("NOTHING:") {
            return Some(Answer::Nothing);
        }
        let Some((word, first)) = line.split_once(':') else {
            continue;
        };
        let word = word.trim_end_matches('*');
        if !["FIXED", "DONE", "FLAKY", "STUCK", "ASK"].contains(&word) {
            continue;
        }
        let mut said = clean(first);
        let mut replies = Vec::new();
        for line in lines.by_ref() {
            if line.starts_with("COMMIT:") {
                continue;
            }
            if word == "ASK"
                && let Some((number, reply)) = line.split_once(['.', ')'])
                && !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_digit())
            {
                replies.push(clean(reply));
            } else if replies.is_empty() && !line.is_empty() {
                said.push(if said.is_empty() { ' ' } else { '\n' });
                said.push_str(line);
            }
        }
        let said = said.trim().to_owned();
        return Some(match word {
            "FIXED" => Answer::Fixed(said),
            "DONE" => Answer::Done(said),
            "FLAKY" => Answer::Flaky(said),
            "STUCK" => Answer::Stuck(said),
            _ => Answer::Ask {
                question: said,
                replies,
            },
        });
    }
    None
}

/// The commit's title, when the agent gave one.
pub(super) fn commit_title(text: &str) -> Option<String> {
    text.lines()
        .filter_map(|line| line.trim().trim_start_matches('*').strip_prefix("COMMIT:"))
        .map(clean)
        .rfind(|title| !title.is_empty())
}

fn clean(text: &str) -> String {
    let text = text
        .trim_start_matches([':', '*', '-', ' '])
        .trim_matches(['*', ' ']);
    // Backticks around the whole of it, and not around a word at its end.
    text.strip_prefix('`')
        .and_then(|text| text.strip_suffix('`'))
        .filter(|text| !text.contains('`'))
        .unwrap_or(text)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_reads_with_words_around_its_list() {
        let text = "I read [the diff](x).\n\n```json\n[{\"file\": \"a.rs\", \"line\": 4, \
                    \"problem\": \"b[0] panics\"}, {\"file\": \"b.rs\", \"problem\": \"c\"}]\n```\n";
        let found = findings(text).expect("a list");
        assert_eq!(found[0].place, "a.rs:4");
        assert_eq!(found[0].problem, "b[0] panics");
        assert_eq!(found[1].place, "b.rs");
        assert_eq!(findings("Nothing. []"), Some(Vec::new()));
        assert_eq!(findings("It looks fine."), None);
    }

    #[test]
    fn answers_read_as_agents_write_them() {
        assert_eq!(
            settled("1: FIXED the floor\n- **2.** NOT REAL: the clock stops\nCOMMIT: x"),
            [
                (1, FindingState::Fixed, "the floor".to_owned()),
                (2, FindingState::NotReal, "the clock stops".to_owned()),
            ]
        );
        let text = "DONE: Renamed it.\nThanks!\nCOMMIT: Rename the floor";
        assert_eq!(
            answer(text),
            Some(Answer::Done("Renamed it.\nThanks!".to_owned()))
        );
        assert_eq!(commit_title(text).as_deref(), Some("Rename the floor"));
        for (text, title) in [
            ("COMMIT: `Rename it`", "Rename it"),
            (
                "**COMMIT:** Rename `cap` to `floor`",
                "Rename `cap` to `floor`",
            ),
            ("COMMIT: `cap` is now `floor`", "`cap` is now `floor`"),
        ] {
            assert_eq!(commit_title(text).as_deref(), Some(title));
        }
        assert_eq!(
            answer("**ASK:** Why 1 ms?\n\n1. Windows ticks slowly\n2) Use the tick"),
            Some(Answer::Ask {
                question: "Why 1 ms?".to_owned(),
                replies: vec!["Windows ticks slowly".to_owned(), "Use the tick".to_owned()],
            })
        );
        assert_eq!(answer("NOTHING"), Some(Answer::Nothing));
        assert_eq!(answer("I had a look."), None);
    }
}
