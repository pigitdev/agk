//! Git commands that change history or reach a remote, which Auto mode asks
//! about even though the sandbox confines them. The check reads the command
//! as written, and a shell script's commands one by one: a script that runs
//! git some other way, such as from a file, goes unseen.

use std::path::Path;

/// Programs that run a command given later among their words.
const RUNNERS: &[&str] = &[
    "env", "timeout", "nice", "nohup", "time", "command", "exec", "sudo", "doas", "xargs",
    "stdbuf", "ionice", "setsid", "then", "do", "else", "if", "while", "until", "!",
];

/// Shells, whose `-c` script is read in turn.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// Subcommands that only read the repository, or only stage changes.
const READS: &[&str] = &[
    "add",
    "annotate",
    "blame",
    "cat-file",
    "check-attr",
    "check-ignore",
    "cherry",
    "count-objects",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "for-each-ref",
    "grep",
    "help",
    "log",
    "ls-files",
    "ls-tree",
    "merge-base",
    "name-rev",
    "range-diff",
    "rev-list",
    "rev-parse",
    "shortlog",
    "show",
    "show-branch",
    "show-ref",
    "status",
    "var",
    "verify-commit",
    "verify-tag",
    "version",
    "whatchanged",
];

/// Options of `git branch` that create, move or delete a branch.
const MOVES_BRANCHES: &[&str] = &[
    "-d",
    "-D",
    "--delete",
    "-m",
    "-M",
    "--move",
    "-c",
    "-C",
    "--copy",
    "-f",
    "--force",
    "-u",
    "--set-upstream-to",
    "--unset-upstream",
    "--edit-description",
    "-t",
    "--track",
];

/// Options of `git tag` that create or delete a tag.
const MOVES_TAGS: &[&str] = &[
    "-d",
    "--delete",
    "-a",
    "--annotate",
    "-s",
    "--sign",
    "-u",
    "--local-user",
    "-f",
    "--force",
    "-m",
    "--message",
    "-F",
    "--file",
    "-e",
    "--edit",
];

/// Options of `git config` that write it.
const WRITES_CONFIG: &[&str] = &[
    "--add",
    "--unset",
    "--unset-all",
    "--replace-all",
    "--rename-section",
    "--remove-section",
    "-e",
    "--edit",
];

/// Whether `command` runs git in a way that changes history or reaches a
/// remote. With `shell`, the words are one script, as `/bin/sh -c` runs it.
pub(super) fn changes_git(command: &[String], shell: bool) -> bool {
    if shell {
        script_changes_git(&command.join(" "))
    } else {
        runs_git_that_changes(command)
    }
}

/// Whether a shell script, or text written to one, runs such a git command.
pub(super) fn script_changes_git(script: &str) -> bool {
    // Quotes are dropped rather than followed, so `bash -c "git push"` reads
    // as `bash -c git push`. That can only find more git commands, never fewer.
    let script: String = script
        .chars()
        .filter(|char| !matches!(char, '\'' | '"' | '\\'))
        .collect();
    script
        .split([';', '&', '|', '\n', '(', ')', '`', '{', '}'])
        .map(|command| {
            command
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .any(|words| runs_git_that_changes(&words))
}

fn runs_git_that_changes(words: &[String]) -> bool {
    // Variable assignments such as `GIT_DIR=x` can come before the program.
    let Some(start) = words.iter().position(|word| !is_assignment(word)) else {
        return false;
    };
    let mut words = &words[start..];
    if RUNNERS.contains(&program_name(&words[0])) {
        // The command it runs comes later among its words.
        let runs = words[1..].iter().position(|word| {
            let program = program_name(word);
            program == "git" || SHELLS.contains(&program)
        });
        match runs {
            Some(at) => words = &words[at + 1..],
            None => return false,
        }
    }
    let program = program_name(&words[0]);
    if program == "git" {
        return !reads_only(&words[1..]);
    }
    if !SHELLS.contains(&program) {
        return false;
    }
    // `bash -c script` or `bash -lc script`. The script runs on to the end:
    // quotes dropped from a script split it into words, and any words after
    // it can only add to what is read.
    words[1..]
        .iter()
        .position(|word| word.starts_with('-') && !word.starts_with("--") && word.contains('c'))
        .is_some_and(|at| script_changes_git(&words[at + 2..].join(" ")))
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .chars()
                .all(|char| char == '_' || char.is_ascii_alphanumeric())
    })
}

fn program_name(word: &str) -> &str {
    Path::new(word)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(word)
}

/// Whether git's arguments (after `git`) only read the repository.
fn reads_only(args: &[String]) -> bool {
    let mut args = args.iter().map(String::as_str);
    let subcommand = loop {
        match args.next() {
            // `git` alone, `git --version` and the like.
            None => return true,
            Some(
                "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
                | "--super-prefix",
            ) => {
                args.next();
            }
            Some(option) if option.starts_with('-') => {}
            Some(subcommand) => break subcommand,
        }
    };
    let rest: Vec<&str> = args.collect();
    match subcommand {
        "stash" => matches!(rest.first(), Some(&("list" | "show"))),
        "worktree" => rest.first() == Some(&"list"),
        "remote" => {
            rest.first() == Some(&"get-url")
                || rest.iter().all(|arg| matches!(*arg, "-v" | "--verbose"))
        }
        "branch" => lists_only(&rest, MOVES_BRANCHES),
        "tag" => lists_only(&rest, MOVES_TAGS),
        "config" => {
            rest.iter().any(|arg| {
                matches!(
                    *arg,
                    "--get" | "--get-all" | "--get-regexp" | "--list" | "-l"
                )
            }) && !rest.iter().any(|arg| WRITES_CONFIG.contains(arg))
        }
        "reflog" => matches!(rest.first(), None | Some(&"show")),
        subcommand => READS.contains(&subcommand),
    }
}

/// Whether `git branch` or `git tag` only lists: every argument is an
/// option, and none of them changes a ref.
fn lists_only(args: &[&str], changes: &[&str]) -> bool {
    args.iter().all(|arg| {
        let option = arg.split_once('=').map_or(*arg, |(option, _)| option);
        arg.starts_with('-') && !changes.contains(&option)
    })
}

#[cfg(test)]
#[path = "git_writes_tests.rs"]
mod tests;
