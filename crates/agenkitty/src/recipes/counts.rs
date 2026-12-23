/// The passed and failed counts a test runner printed, such as
/// `176 passed` or `1 failed, 5 passed`. Cargo prints a line for each
/// binary, which add up; other runners' last line has the total.
pub(crate) fn counts(output: &str) -> Option<String> {
    if let Some(counts) = unittest(output) {
        return Some(shown(counts));
    }
    let mut cargo = None;
    let mut last = None;
    for line in output.lines() {
        let line = line.trim_start();
        let Some((passed, failed)) = line_counts(line) else {
            continue;
        };
        if line.starts_with("test result:") {
            let (all_passed, all_failed) = cargo.unwrap_or((0, 0));
            cargo = Some((all_passed + passed, all_failed + failed));
        } else {
            last = Some((passed, failed));
        }
    }
    cargo.or(last).map(shown)
}

fn shown(counts: (u64, u64)) -> String {
    match counts {
        (passed, 0) => format!("{passed} passed"),
        (0, failed) => format!("{failed} failed"),
        (passed, failed) => format!("{failed} failed, {passed} passed"),
    }
}

/// Python's unittest: `Ran 3 tests in 0.1s`, then `FAILED (failures=1,
/// errors=1)` when some did. Each suite prints its own, which add up.
fn unittest(output: &str) -> Option<(u64, u64)> {
    let mut ran = None;
    let mut failed = 0;
    for line in output.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Ran ")
            && let Some((count, rest)) = rest.split_once(' ')
            && rest.starts_with("test")
            && let Ok(count) = count.parse::<u64>()
        {
            ran = Some(ran.unwrap_or(0) + count);
        } else if let Some(reasons) = line.strip_prefix("FAILED (") {
            failed += reasons
                .trim_end_matches(')')
                .split(", ")
                .filter_map(|reason| reason.split_once('='))
                .filter(|(why, _)| matches!(*why, "failures" | "errors"))
                .filter_map(|(_, count)| count.parse::<u64>().ok())
                .sum::<u64>();
        }
    }
    ran.map(|ran| (ran.saturating_sub(failed), failed))
}

fn line_counts(line: &str) -> Option<(u64, u64)> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let of = |name: &str| {
        words.windows(2).find_map(|pair| {
            let word = pair[1].trim_matches(|char: char| !char.is_alphanumeric());
            word.eq_ignore_ascii_case(name)
                .then(|| pair[0].trim_start_matches(['(', '=']).parse::<u64>().ok())
                .flatten()
        })
    };
    let passed = of("passed").or_else(|| of("passing"));
    let failed = of("failed").or_else(|| of("failing"));
    (passed.is_some() || failed.is_some())
        .then(|| (passed.unwrap_or_default(), failed.unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::counts;

    #[test]
    fn counts_come_from_what_common_runners_print() {
        for (output, expected) in [
            (
                "test result: ok. 5 passed; 0 failed; 0 ignored\nx\ntest result: FAILED. 2 passed; 1 failed; 0 ignored\n",
                Some("1 failed, 7 passed"),
            ),
            (
                "     Summary [   4.0s] 176 tests run: 176 passed, 2 skipped\n",
                Some("176 passed"),
            ),
            (
                "Tests:       1 failed, 5 passed, 6 total\n",
                Some("1 failed, 5 passed"),
            ),
            ("===== 3 failed in 0.12s =====\n", Some("3 failed")),
            ("  12 passing (30ms)\n", Some("12 passed")),
            (
                "Ran 4 tests in 0.1s\n\nFAILED (failures=1, skipped=1)\nRan 2 tests in 0s\n\nOK\n",
                Some("1 failed, 5 passed"),
            ),
            ("nothing failed here\n", None),
            ("ok\n", None),
        ] {
            assert_eq!(counts(output).as_deref(), expected, "{output}");
        }
    }
}
