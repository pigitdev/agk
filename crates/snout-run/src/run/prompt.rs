//! What a run's agents are told: the rules that hold for their whole
//! conversation, a task in full, and why a later turn on it comes.

use std::fmt::Write as _;
use std::path::Path;

use super::book::{Note, TaskBook};
use super::records::TaskId;

/// What the threads of a run's agents are saved as.
pub(crate) const ROLE: &str = "run-agent";

/// How many of a failed command's last lines its agent is shown.
const TAIL: usize = 200;

pub(crate) const RULES: &str = "\
You are an agent on a run. You do one task at a time, in a git worktree of \
your own, on a branch of your own. When your turn ends, Snout keeps your work, \
runs the task's eval on the candidate and returns any failure to you. \
Work that times out can land unchecked. Your conversation carries on from one task to the next.

- Keep your steps with todo_add, todo_start and todo_done. Read todo_list \
and give a reason with todo_drop for work you were given. Ask the host with \
ask. Use changes_others and changes_show to see what others have changed.
- Do the task you are given and only that. Leave files it doesn't need alone.
- Don't commit or change git's state: Snout commits your work.
- When you're done, reply with a short summary of what you changed.
- If something outside your task stops you, such as a tool that doesn't \
work, a file or command the task needs that isn't there, or access you \
don't have, don't work around it: reply with a first line that starts with \
\"BLOCKED:\" and says what, so the person can fix it.";

/// The commit a task's work lands as: its number and the first line of its
/// sentence.
pub(crate) fn commit_message(id: TaskId, task: &TaskBook) -> String {
    let sentence = task.new.sentence.lines().next().unwrap_or("").trim();
    format!("Task {id}: {sentence}")
}

/// The prompt of the task's next turn: the task in full when its agent
/// hasn't heard it, else why the turn comes.
pub(crate) fn prompt(id: TaskId, task: &TaskBook) -> String {
    if !task.told
        && let Some(saved) = &task.before
    {
        return format!(
            "{}\nAn agent worked on task {id} before you and was ended. Its work is kept on \
             the branch {saved}, if it helps to read it. Your worktree stands on the line as \
             it is now: do the task there.",
            in_full(id, task)
        );
    }
    if let Some(Note::Restarted { why, tried }) = task
        .notes
        .iter()
        .rev()
        .find(|note| matches!(note, Note::Restarted { .. }))
    {
        return format!("{}\n{}", in_full(id, task), restarted(id, why, tried));
    }
    if !task.told || task.notes.is_empty() {
        return in_full(id, task);
    }
    let mut parts = Vec::new();
    let mut restate = false;
    for note in &task.notes {
        match note {
            Note::CarryOn => {
                parts.push(format!(
                    "The run stopped while you worked on task {id}. Your worktree still has \
                     the changes you made so far. Carry on and finish it."
                ));
                restate = true;
            }
            Note::EvalFailed {
                command,
                ending,
                log,
            } => parts.push(eval_failed(command, ending, log)),
            Note::SetAside { saved, files } => {
                let mut text = format!(
                    "Your work on task {id} conflicted with work that landed on the line \
                     meanwhile"
                );
                if !files.is_empty() {
                    let _ = write!(text, ", on {}", files.join(", "));
                }
                let _ = write!(
                    text,
                    ". It is kept on the branch {saved}, if it helps to read it. Your \
                     worktree stands on the line as it is now: do the task again there."
                );
                parts.push(text);
                restate = true;
            }
            Note::Back(message) => parts.push(message.trim().to_owned()),
            Note::Changed => {
                parts.push(format!("Task {id} changed."));
                restate = true;
            }
            Note::Retried => {
                parts.push(format!("The person asked you to try task {id} again."));
                restate = true;
            }
            Note::Restarted { why, tried } => parts.push(restarted(id, why, tried)),
        }
    }
    if restate {
        parts.push(format!("As it stands now:\n\n{}", in_full(id, task)));
    }
    parts.join("\n\n")
}

/// What a fresh start's first turn hears of the try before it.
fn restarted(id: TaskId, why: &super::stops::Stop, tried: &[String]) -> String {
    let mut text = format!(
        "An earlier conversation on task {id} stopped: {}. Its changes are still in your \
         worktree. Read the code again rather than follow that path, and find another way.",
        why.sentence()
    );
    if !tried.is_empty() {
        text.push_str("\n\nWhat was tried:\n");
        for line in tried {
            let _ = writeln!(text, "- {line}");
        }
    }
    text
}

/// The task as its agent first hears it.
pub(super) fn in_full(id: TaskId, task: &TaskBook) -> String {
    let mut text = format!(
        "Task {id}: {}\n\nDone when: {}\n",
        task.new.sentence.trim(),
        task.new.goal.trim()
    );
    let eval = &task.new.eval;
    if !eval.commands.is_empty() || !eval.reading.is_empty() {
        text.push_str("\nHow it is judged:\n");
        for command in &eval.commands {
            let _ = writeln!(text, "- `{command}` must pass.");
        }
        for statement in &eval.reading {
            let _ = writeln!(text, "- A reader checks that {}", statement.trim());
        }
    }
    text
}

/// What an agent hears when an eval command failed: how it ended, the end of
/// its output, and where all of it is.
fn eval_failed(command: &str, ending: &str, log: &Path) -> String {
    let output = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = output.lines().collect();
    let tail = lines[lines.len().saturating_sub(TAIL)..].join("\n");
    format!(
        "`{command}` failed on your work: it ended with {ending}. The last lines of its \
         output:\n\n{tail}\n\nAll of it is in {}. Fix what it shows; the eval runs again when \
         your turn ends.",
        log.display()
    )
}
