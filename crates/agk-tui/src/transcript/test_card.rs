//! A call of `test`: what ran, each command's result, and where the first
//! failure is (RFC-130, boards 17 and 18).

use std::time::Duration;

use agenkitty_core::recipes::{TestOutcome, TestReport, TestRun};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use serde_json::Value;

use crate::surface;
use crate::text::safe_text;

/// Rows a failure shows before it is opened: the failure and where it is.
const FAILURE_ROWS: usize = 4;

pub(super) struct TestCard<'a> {
    pub arguments: Option<&'a Value>,
    pub report: Option<&'a TestReport>,
    pub icon: &'static str,
    /// Its state in words, while it has no result.
    pub status: &'static str,
    pub tone: Style,
    pub focused: bool,
    pub open: bool,
}

impl TestCard<'_> {
    pub fn rows(&self, width: usize) -> Vec<Line<'static>> {
        let name = if self.focused {
            surface::selected()
        } else {
            Style::new().bold()
        };
        let mut head = vec![
            Span::styled(format!("{} ", self.icon), self.tone),
            Span::styled("◆ ", surface::accent()),
            Span::styled("test", name),
        ];
        let Some(report) = self.report else {
            let asked = self
                .arguments
                .and_then(|input| input["scope"].as_str())
                .filter(|scope| !scope.is_empty() && *scope != "changed")
                .map_or_else(|| "changed files".to_owned(), safe_text);
            let room = width.saturating_sub(12 + self.status.len());
            head.push(Span::styled(
                format!("  {}", surface::fit(&asked, room)),
                surface::accent(),
            ));
            head.push(Span::styled(format!("  {}", self.status), self.tone));
            return vec![Line::from(head)];
        };
        let scopes = report.scopes.join(", ");
        let what = if scopes == report.asked || scopes.is_empty() {
            report.asked.clone()
        } else {
            format!("{} → {scopes}", report.asked)
        };
        let result = result_of(report);
        let time = time_label(report.duration_ms);
        let room = width.saturating_sub(12 + result.chars().count() + time.len());
        head.push(Span::styled(
            format!("  {}", surface::fit(&safe_text(&what), room)),
            surface::accent(),
        ));
        head.push(Span::styled(
            format!("  {result}"),
            if report.passed {
                surface::quiet()
            } else {
                surface::fault()
            },
        ));
        head.push(Span::styled(format!("  {time}"), surface::quiet()));
        let mut rows = vec![Line::from(head)];
        let several = report.runs.len() > 1;
        for (index, run) in report.runs.iter().enumerate() {
            rows.push(run_row(run, index == 0, several, width));
            let text = safe_text(&run.output);
            let shown: Vec<&str> = if self.open {
                text.lines().collect()
            } else if run.outcome == TestOutcome::Failed {
                failure_lines(&text)
            } else {
                Vec::new()
            };
            rows.extend(shown.into_iter().map(|line| {
                Line::from(vec![
                    Span::raw("      "),
                    Span::styled(
                        surface::fit(line, width.saturating_sub(6)),
                        surface::quiet(),
                    ),
                ])
            }));
        }
        rows
    }
}

fn run_row(run: &TestRun, first: bool, several: bool, width: usize) -> Line<'static> {
    let (end, style) = match run.outcome {
        TestOutcome::Passed if !several => (String::new(), surface::quiet()),
        TestOutcome::Passed => (
            run.counts.clone().unwrap_or_else(|| "passed".to_owned()),
            surface::quiet(),
        ),
        TestOutcome::Failed => (run.ending.clone(), surface::fault()),
        TestOutcome::Skipped => ("not run".to_owned(), surface::quiet()),
    };
    let place = run
        .dir
        .as_deref()
        .map(|dir| format!("  in {}", safe_text(dir)))
        .unwrap_or_default();
    let room = width.saturating_sub(6 + place.chars().count() + end.chars().count());
    let mut spans = vec![
        Span::styled(if first { "  └ " } else { "    " }, surface::quiet()),
        Span::styled(
            surface::fit(&safe_text(&run.command), room),
            surface::foreground(),
        ),
        Span::styled(place, surface::quiet()),
    ];
    if !end.is_empty() {
        spans.push(Span::styled(format!("  {}", safe_text(&end)), style));
    }
    Line::from(spans)
}

/// The tests that passed and failed, added up when every command said.
fn result_of(report: &TestReport) -> String {
    let mut counts = report.runs.iter().filter_map(|run| run.counts.as_deref());
    match (counts.next(), counts.next()) {
        (Some(only), None) => safe_text(only),
        _ if report.passed => "passed".to_owned(),
        _ => {
            let failed = report
                .runs
                .iter()
                .filter(|run| run.outcome == TestOutcome::Failed)
                .count();
            let unit = if failed == 1 { "command" } else { "commands" };
            format!("{failed} {unit} failed")
        }
    }
}

/// The first failure a runner printed and what follows it, or the end of
/// the output when none is marked.
fn failure_lines(text: &str) -> Vec<&str> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let marked = |marks: &[&str]| {
        lines
            .iter()
            .position(|line| marks.iter().any(|mark| line.contains(mark)))
    };
    let start = marked(&["panicked at", "AssertionError", "error[E", "Traceback"])
        .or_else(|| marked(&["--- FAIL", "✗", "✕", "● ", "FAILED", "FAIL", "error:"]))
        .unwrap_or_else(|| lines.len().saturating_sub(FAILURE_ROWS));
    lines.into_iter().skip(start).take(FAILURE_ROWS).collect()
}

fn time_label(milliseconds: u64) -> String {
    let time = Duration::from_millis(milliseconds);
    if time < Duration::from_secs(1) {
        format!("{milliseconds}ms")
    } else {
        crate::app::status::fmt_elapsed_compact(time.as_secs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(command: &str, outcome: TestOutcome, output: &str) -> TestRun {
        TestRun {
            scope: "tui".to_owned(),
            command: command.to_owned(),
            dir: None,
            outcome,
            ending: "exit 101".to_owned(),
            counts: None,
            output: output.to_owned(),
            duration_ms: 4_000,
        }
    }

    fn drawn(report: &TestReport, open: bool) -> Vec<String> {
        TestCard {
            arguments: None,
            report: Some(report),
            icon: "✓",
            status: "",
            tone: Style::new(),
            focused: false,
            open,
        }
        .rows(80)
        .iter()
        .map(ToString::to_string)
        .collect()
    }

    #[test]
    fn a_pass_is_two_lines_and_a_failure_shows_where_it_is() {
        let mut passed = run("cargo nextest run -p tui", TestOutcome::Passed, "lots\n");
        passed.counts = Some("176 passed".to_owned());
        let mut report = TestReport {
            asked: "changed files".to_owned(),
            scopes: vec!["tui".to_owned()],
            passed: true,
            runs: vec![passed],
            duration_ms: 4_000,
        };
        assert_eq!(
            drawn(&report, false),
            [
                "✓ ◆ test  changed files → tui  176 passed  4s",
                "  └ cargo nextest run -p tui",
            ]
        );
        assert!(drawn(&report, true)[2].ends_with("lots"));

        report.passed = false;
        report.runs = vec![
            run(
                "cargo test",
                TestOutcome::Failed,
                "running 1 test\n\nthread 'a' panicked at src/a.rs:4:5:\nleft: 1\nright: 2\n",
            ),
            run("cargo doc", TestOutcome::Skipped, ""),
        ];
        assert_eq!(
            drawn(&report, false),
            [
                "✓ ◆ test  changed files → tui  1 command failed  4s",
                "  └ cargo test  exit 101",
                "      thread 'a' panicked at src/a.rs:4:5:",
                "      left: 1",
                "      right: 2",
                "    cargo doc  not run",
            ]
        );
    }
}
