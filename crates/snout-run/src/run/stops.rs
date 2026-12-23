//! When a try stops (RFC-127): what tells one eval failure from another,
//! what a try has come to so far, and the three stops.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::Limits;

/// How many of a failing command's last log lines its mark reads.
const TAIL: usize = 200;

/// What tells one eval failure from another.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) struct Mark {
    /// The failing command's place in the eval's list, from 0.
    pub index: usize,
    /// How it ended.
    pub ending: String,
    /// A digest of the last lines of its log, without the folders and
    /// times that differ from one run to the next.
    pub digest: String,
}

impl Mark {
    /// The mark of command `index`, which ended so and wrote `log`.
    /// `folders` are removed from the log first. A log that can't be read
    /// reads as empty.
    pub(crate) fn new(index: usize, ending: &str, log: &Path, folders: &[&Path]) -> Self {
        let text = std::fs::read(log)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        let folders: Vec<String> = folders
            .iter()
            .map(|folder| folder.to_string_lossy().into_owned())
            .filter(|folder| folder.len() > 1)
            .collect();
        let lines: Vec<&str> = text.lines().collect();
        let mut digest = Fnv::new();
        for line in &lines[lines.len().saturating_sub(TAIL)..] {
            digest.write(plain(line, &folders).as_bytes());
            digest.write(b"\n");
        }
        Self {
            index,
            ending: ending.to_owned(),
            digest: format!("{:016x}", digest.0),
        }
    }
}

/// Why a try stopped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stop", rename_all = "snake_case")]
pub(crate) enum Stop {
    /// One failure was seen this often.
    Repeat {
        command: String,
        ending: String,
        times: u32,
    },
    /// This many evals failed in the try.
    Total { count: u32 },
    /// The try's turns took this long in all.
    Time { spent_ms: u64 },
}

impl Stop {
    /// What the person reads on the task's card.
    pub(crate) fn sentence(&self) -> String {
        match self {
            Self::Repeat { command, times, .. } => {
                format!("`{command}` failed the same way {times} times")
            }
            Self::Total { count } => format!("{count} evals failed in this try"),
            Self::Time { spent_ms } => format!(
                "Worked {} without its eval passing",
                span(Duration::from_millis(*spent_ms))
            ),
        }
    }
}

/// What a task's try has come to so far. A new try starts it again.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tried {
    /// Each failure seen, with its command and how often.
    pub sightings: BTreeMap<Mark, (String, u32)>,
    /// How many evals failed, marked or not.
    pub failed_evals: u32,
    /// How long its turns took.
    pub spent_ms: u64,
    /// How often it started afresh.
    pub restarts: u32,
    /// The failed receipt of each tree its eval failed on.
    pub failed_trees: BTreeMap<String, crate::Receipt>,
    /// The goal check's last reason, when it gave one.
    pub reason: Option<String>,
}

impl Tried {
    /// The stop due after a failed eval, if any.
    pub(crate) fn due(&self, limits: &Limits) -> Option<Stop> {
        if limits.repeats > 0
            && let Some((mark, (command, times))) = self
                .sightings
                .iter()
                .filter(|(_, (_, times))| *times >= limits.repeats)
                .max_by_key(|(_, (_, times))| *times)
        {
            return Some(Stop::Repeat {
                command: command.clone(),
                ending: mark.ending.clone(),
                times: *times,
            });
        }
        if limits.failed_evals > 0 && self.failed_evals >= limits.failed_evals {
            return Some(Stop::Total {
                count: self.failed_evals,
            });
        }
        self.out_of_time(limits)
    }

    /// The time stop, once the turns have taken the try's time.
    pub(crate) fn out_of_time(&self, limits: &Limits) -> Option<Stop> {
        let limit = limits.try_time?;
        (Duration::from_millis(self.spent_ms) >= limit).then_some(Stop::Time {
            spent_ms: self.spent_ms,
        })
    }

    /// How long the next turn may take, when the try's time is limited.
    pub(crate) fn time_left(&self, limits: &Limits) -> Option<Duration> {
        limits
            .try_time
            .map(|limit| limit.saturating_sub(Duration::from_millis(self.spent_ms)))
    }

    /// What the try came to, as a fresh start's turn hears it.
    pub(crate) fn summary(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .sightings
            .iter()
            .map(|(mark, (command, times))| {
                let count = if *times == 1 {
                    "once".to_owned()
                } else {
                    format!("{times} times")
                };
                format!("`{command}` failed with {}, {count}", mark.ending)
            })
            .collect();
        let marked: u32 = self.sightings.values().map(|(_, times)| times).sum();
        let unmarked = self.failed_evals.saturating_sub(marked);
        if unmarked > 0 {
            lines.push(format!(
                "{unmarked} more evals failed before failures were marked"
            ));
        }
        if let Some(reason) = &self.reason {
            lines.push(format!("The goal check last said: {}", reason.trim()));
        }
        lines
    }
}

/// A span as a person reads it: "2 h", "1 h 30 min", "45 min".
pub(crate) fn span(span: Duration) -> String {
    let minutes = span.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, 0) => format!("{} s", span.as_secs()),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// A log line without what differs from one run to the next: the given
/// folders, the folders of an absolute path, and durations. Noise that
/// survives makes two equal failures look different, so a try stops later
/// than it should, never sooner.
fn plain(line: &str, folders: &[String]) -> String {
    let mut line = line.to_owned();
    for folder in folders {
        line = line.replace(folder.as_str(), "");
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while at < chars.len() {
        let starts = at == 0 || !word(chars[at - 1]);
        if chars[at] == '/' && starts {
            let end = chars[at..]
                .iter()
                .position(|&c| !path(c))
                .map_or(chars.len(), |n| at + n);
            let token: String = chars[at..end].iter().collect();
            if token.matches('/').count() >= 2 {
                out.push_str(token.rsplit('/').next().unwrap_or_default());
            } else {
                out.push_str(&token);
            }
            at = end;
        } else if chars[at].is_ascii_digit() && starts {
            let end = chars[at..]
                .iter()
                .position(|&c| !(c.is_ascii_digit() || c == '.'))
                .map_or(chars.len(), |n| at + n);
            match unit(&chars, end) {
                Some(after) if after == chars.len() || !word(chars[after]) => {
                    out.push_str("<t>");
                    at = after;
                }
                _ => {
                    out.extend(&chars[at..end]);
                    at = end;
                }
            }
        } else {
            out.push(chars[at]);
            at += 1;
        }
    }
    out
}

/// Where a duration's unit starting at `at` ends.
fn unit(chars: &[char], at: usize) -> Option<usize> {
    ["min", "ns", "µs", "us", "ms", "s", "m", "h"]
        .iter()
        .find(|unit| {
            let unit: Vec<char> = unit.chars().collect();
            chars.get(at..at + unit.len()) == Some(&unit[..])
        })
        .map(|unit| at + unit.chars().count())
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '.'
}

fn path(c: char) -> bool {
    c.is_alphanumeric() || "/._-+@~%".contains(c)
}

/// 64-bit FNV-1a, which reads the same in every build, unlike the
/// standard library's hasher.
struct Fnv(u64);

impl Fnv {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_the_try_folder_do_not_change_a_mark() {
        let dir = tempfile::tempdir().expect("a folder");
        let one = dir.path().join("one.log");
        let two = dir.path().join("two.log");
        std::fs::write(
            &one,
            "Compiling x\n--> /runs/key/a1/src/lib.rs:3:5\nfinished in 1.63s (12ms)\n\
             test count ... FAILED\nRunning /home/u/target/debug/deps/x-1f2e\n",
        )
        .expect("a log");
        std::fs::write(
            &two,
            "Compiling x\n--> /runs/key/a2/src/lib.rs:3:5\nfinished in 0.2s (7ms)\n\
             test count ... FAILED\nRunning /srv/ci/target/debug/deps/x-1f2e\n",
        )
        .expect("a log");
        let folders = [Path::new("/runs/key")];
        assert_eq!(
            Mark::new(1, "exit 101", &one, &folders),
            Mark::new(1, "exit 101", &two, &folders)
        );
    }

    #[test]
    fn a_different_failure_a_different_command_or_ending_is_another_mark() {
        let dir = tempfile::tempdir().expect("a folder");
        let one = dir.path().join("one.log");
        let two = dir.path().join("two.log");
        std::fs::write(&one, "assertion failed: left == right\n left: 3\n").expect("a log");
        std::fs::write(&two, "assertion failed: left == right\n left: 4\n").expect("a log");
        let mark = Mark::new(0, "exit 1", &one, &[]);
        assert_ne!(mark, Mark::new(0, "exit 1", &two, &[]));
        assert_ne!(mark, Mark::new(1, "exit 1", &one, &[]));
        assert_ne!(mark, Mark::new(0, "signal 9", &one, &[]));
    }

    #[test]
    fn only_the_last_lines_of_a_log_make_its_mark() {
        let dir = tempfile::tempdir().expect("a folder");
        let one = dir.path().join("one.log");
        let two = dir.path().join("two.log");
        let tail = "same\n".repeat(TAIL);
        std::fs::write(&one, format!("early noise 1\n{tail}")).expect("a log");
        std::fs::write(&two, format!("early noise 2\n{tail}")).expect("a log");
        assert_eq!(
            Mark::new(0, "exit 1", &one, &[]),
            Mark::new(0, "exit 1", &two, &[])
        );
    }

    #[test]
    fn numbers_that_are_not_durations_stay() {
        assert_eq!(plain("left: 3s2 right: 4", &[]), "left: 3s2 right: 4");
        assert_eq!(plain("took 10min, then 3 h", &[]), "took <t>, then 3 h");
        assert_eq!(plain("see src/lib.rs:3", &[]), "see src/lib.rs:3");
    }

    #[test]
    fn a_repeated_failure_stops_before_the_total_and_time_stops_last() {
        let limits = Limits::default();
        let mark = Mark {
            index: 0,
            ending: "exit 1".into(),
            digest: "d".into(),
        };
        let mut tried = Tried {
            failed_evals: 6,
            ..Tried::default()
        };
        tried.sightings.insert(mark, ("test".into(), 3));
        assert_eq!(
            tried.due(&limits),
            Some(Stop::Repeat {
                command: "test".into(),
                ending: "exit 1".into(),
                times: 3
            })
        );
        tried.sightings.clear();
        assert_eq!(tried.due(&limits), Some(Stop::Total { count: 6 }));
        tried.failed_evals = 1;
        tried.spent_ms = 2 * 60 * 60 * 1000;
        assert_eq!(
            tried.due(&limits),
            Some(Stop::Time {
                spent_ms: 2 * 60 * 60 * 1000
            })
        );
        let off = Limits {
            repeats: 0,
            failed_evals: 0,
            try_time: None,
            ..Limits::default()
        };
        assert_eq!(tried.due(&off), None);
    }

    #[test]
    fn a_stop_reads_as_a_sentence() {
        assert_eq!(
            Stop::Time {
                spent_ms: 90 * 60 * 1000
            }
            .sentence(),
            "Worked 1 h 30 min without its eval passing"
        );
        assert_eq!(
            Stop::Total { count: 6 }.sentence(),
            "6 evals failed in this try"
        );
    }
}
