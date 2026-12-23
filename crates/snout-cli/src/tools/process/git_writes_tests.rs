use super::{changes_git, script_changes_git};

fn argv(command: &str) -> Vec<String> {
    command.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn git_that_reads_or_stages_runs_and_the_rest_asks() {
    for command in [
        "git status --short",
        "git -C crates/snout log --oneline -5",
        "git --no-pager diff --stat",
        "git show HEAD:README.md",
        "/usr/bin/git rev-parse HEAD",
        "git add -A",
        "git branch --show-current",
        "git branch -a",
        "git tag --list",
        "git stash list",
        "git worktree list",
        "git remote -v",
        "git config --get user.name",
        "git --version",
        "cargo test --workspace",
        "rg git src",
    ] {
        assert!(!changes_git(&argv(command), false), "{command}");
    }
    for command in [
        "git push",
        "git -c core.editor=true commit -m fix",
        "git reset --hard HEAD~1",
        "git checkout main",
        "git switch -c topic",
        "git restore src/lib.rs",
        "git clean -fdx",
        "git fetch origin",
        "git pull",
        "git rebase main",
        "git merge topic",
        "git branch -D topic",
        "git branch topic",
        "git tag v1",
        "git stash",
        "git stash pop",
        "git remote add origin url",
        "git config user.name me",
        "git co main",
        "env GIT_DIR=x git push",
        "timeout 60 git push",
        "GIT_SSH_COMMAND=ssh git push",
    ] {
        assert!(changes_git(&argv(command), false), "{command}");
    }
}

#[test]
fn a_script_is_read_one_command_at_a_time() {
    assert!(changes_git(&argv("cargo fmt && git commit -am fmt"), true));
    assert!(changes_git(&argv("git status; git push"), true));
    assert!(!changes_git(&argv("cargo test | tail -5"), true));
    assert!(!changes_git(&argv("git log --oneline | head"), true));
    // A shell inside a command, or text sent to a shell's input.
    assert!(changes_git(
        &[
            "bash".to_owned(),
            "-lc".to_owned(),
            "cd x && git push".to_owned()
        ],
        false
    ));
    assert!(script_changes_git("echo \"$(git push)\"\n"));
    assert!(script_changes_git("git push origin main\n"));
    assert!(!script_changes_git("ls -la\n"));
}
