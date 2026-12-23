//! The end of a log file, read from the back only as far as the lines
//! asked for, so a long log costs no more than what is shown.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// How much is read at a time, from the end back.
const BLOCK: u64 = 8 * 1024;

/// The last `count` lines of the file at `path`, oldest first. A file that
/// can't be read gives none.
pub(super) fn last_lines(path: &Path, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let mut tail: Vec<u8> = Vec::new();
    let mut start = len;
    // One newline more than the lines asked for marks where the first of
    // them begins; a trailing newline ends the last one.
    let wanted = count + 1 + usize::from(ends_with_newline(&mut file, len));
    while start > 0 && tail.iter().filter(|byte| **byte == b'\n').count() < wanted {
        let from = start.saturating_sub(BLOCK);
        let mut block = vec![0; usize::try_from(start - from).unwrap_or_default()];
        if file.seek(SeekFrom::Start(from)).is_err() || file.read_exact(&mut block).is_err() {
            return Vec::new();
        }
        block.extend_from_slice(&tail);
        tail = block;
        start = from;
    }
    let text = String::from_utf8_lossy(&tail);
    let lines: Vec<&str> = text.lines().collect();
    // Unless the whole file was read, the first line may be cut.
    let whole = start == 0;
    let complete = if whole {
        &lines[..]
    } else {
        lines.get(1..).unwrap_or_default()
    };
    complete[complete.len().saturating_sub(count)..]
        .iter()
        .map(|line| (*line).to_owned())
        .collect()
}

fn ends_with_newline(file: &mut std::fs::File, len: u64) -> bool {
    let mut last = [0];
    len > 0
        && file.seek(SeekFrom::Start(len - 1)).is_ok()
        && file.read_exact(&mut last).is_ok()
        && last[0] == b'\n'
}

#[cfg(test)]
mod tests {
    use super::last_lines;

    #[test]
    fn it_gives_the_last_lines_however_long_the_log() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let path = dir.path().join("check.log");
        let text: String = (1..=5000).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, text).expect("the log");
        assert_eq!(
            last_lines(&path, 3),
            ["line 4998", "line 4999", "line 5000"]
        );
        assert_eq!(last_lines(&path, 0), Vec::<String>::new());
        assert_eq!(last_lines(&path, 9000).len(), 5000);
        std::fs::write(&path, "only\nno newline at the end").expect("the log");
        assert_eq!(last_lines(&path, 1), ["no newline at the end"]);
        assert_eq!(last_lines(&path, 5), ["only", "no newline at the end"]);
        assert!(last_lines(&dir.path().join("missing.log"), 3).is_empty());
    }
}
