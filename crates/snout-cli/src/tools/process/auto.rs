use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use snout_core::{AgenkitError, AgenkitResult, ToolCall};

use super::{
    PROCESS_RUN_TOOL_ID, PROCESS_SPAWN_TOOL_ID, PROCESS_WRITE_TOOL_ID, ProcessRunInput,
    ProcessSpawnInput, ProcessWriteInput, common::resolve_cwd, git_writes,
};
use crate::tools::fs::common::{canonical_existing_path, is_protected_path};

// The hook uses this marker to request a tighter sandbox. Supplying it without
// the hook can only request the same restrictions and goes through the same
// classifier and argv policy.
const READ_ONLY_ENV: &str = "AGK_PROCESS_READ_ONLY";

pub(super) struct ReadOnlyCommand {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub read_roots: Vec<PathBuf>,
}

pub(crate) fn auto_read_args(root: &Path, call: &ToolCall) -> Option<Value> {
    if call.tool_id != PROCESS_RUN_TOOL_ID || !super::sandbox::kernel_sandbox_available() {
        return None;
    }
    let input = serde_json::from_value::<ProcessRunInput>(call.args.clone()).ok()?;
    classify(root, &input)?;
    let mut args = call.args.clone();
    args["env"] = serde_json::json!({(READ_ONLY_ENV): "1"});
    Some(args)
}

/// Whether Auto mode runs a process call without asking. Only when the
/// kernel sandbox confines what it can write, no secret goes into it, and it
/// runs no git command that changes history or reaches a remote.
pub(crate) fn auto_runs(call: &ToolCall) -> bool {
    if !super::sandbox::kernel_sandbox_available() {
        return false;
    }
    let args = call.args.clone();
    match call.tool_id.as_str() {
        PROCESS_RUN_TOOL_ID => serde_json::from_value::<ProcessRunInput>(args).is_ok_and(|input| {
            input.secret_env.is_empty()
                && !git_writes::changes_git(&input.command, input.shell == Some(true))
        }),
        PROCESS_SPAWN_TOOL_ID => {
            serde_json::from_value::<ProcessSpawnInput>(args).is_ok_and(|input| {
                input.secret_env.is_empty()
                    && !git_writes::changes_git(&input.command, input.shell == Some(true))
            })
        }
        // What goes to a process's input may be a shell's next command.
        PROCESS_WRITE_TOOL_ID => serde_json::from_value::<ProcessWriteInput>(args)
            .is_ok_and(|input| !git_writes::script_changes_git(&input.data)),
        _ => false,
    }
}

/// Whether Auto mode runs a shell command of the recipes without asking, by
/// the same rules.
pub(crate) fn auto_runs_script(script: &str) -> bool {
    super::sandbox::kernel_sandbox_available() && !git_writes::script_changes_git(script)
}

impl ReadOnlyCommand {
    pub fn from_input(root: &Path, input: &mut ProcessRunInput) -> AgenkitResult<Option<Self>> {
        let Some(marker) = input.env.as_mut().and_then(|env| env.remove(READ_ONLY_ENV)) else {
            return Ok(None);
        };
        if marker != "1" {
            return Err(AgenkitError::tool_policy(
                "invalid read-only command marker",
            ));
        }
        classify(root, input)
            .map(Some)
            .ok_or_else(|| AgenkitError::tool_policy("command failed read-only validation"))
    }
}

fn classify(root: &Path, input: &ProcessRunInput) -> Option<ReadOnlyCommand> {
    if input.shell == Some(true)
        || input.env.as_ref().is_some_and(|env| !env.is_empty())
        || !input.secret_env.is_empty()
    {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let cwd = resolve_cwd(&root, input.cwd.as_deref()).ok()?;
    if input
        .cwd
        .as_deref()
        .is_some_and(|path| is_protected_path(Path::new(path)))
        || is_protected_path(cwd.strip_prefix(&root).ok()?)
    {
        return None;
    }
    let (program, args) = input.command.split_first()?;
    let name = Path::new(program).file_name()?.to_str()?;
    if program != name
        && program != &format!("/usr/bin/{name}")
        && program != &format!("/bin/{name}")
    {
        return None;
    }
    let mut argv = Vec::new();
    let mut env = BTreeMap::new();
    let read_roots = match name {
        "git" => {
            let repository = cwd
                .ancestors()
                .take_while(|path| path.starts_with(&root))
                .find(|path| path.join(".git").exists())?;
            // Linked worktrees can put the Git metadata outside the checkout.
            // Leave those to review instead of widening the read-only view.
            let git_dir = repository.join(".git");
            if !git_dir.symlink_metadata().ok()?.is_dir() {
                return None;
            }
            git_arguments(&root, &cwd, args, &mut argv)?;
            env.extend([
                (
                    "GIT_CEILING_DIRECTORIES".into(),
                    root.parent()?.to_str()?.into(),
                ),
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
                ("GIT_WORK_TREE".into(), repository.to_str()?.into()),
                ("GIT_ALLOW_PROTOCOL".into(), String::new()),
                ("GIT_NO_LAZY_FETCH".into(), "1".into()),
            ]);
            vec![repository.to_path_buf()]
        }
        "pwd" if args.is_empty() || args == ["-P"] || args == ["-L"] => Vec::new(),
        "ls" | "cat" | "head" | "tail" | "wc" => {
            file_arguments(&root, &cwd, name, args, &mut argv)?
        }
        _ => return None,
    };
    let executable = ["/usr/bin", "/bin"]
        .into_iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())?;
    argv.insert(0, executable.to_str()?.to_owned());
    Some(ReadOnlyCommand {
        argv,
        env,
        read_roots,
    })
}

fn workspace_path(root: &Path, cwd: &Path, text: &str) -> Option<PathBuf> {
    let path = Path::new(text);
    if text.is_empty() || path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    let absolute = cwd.join(path);
    let relative = absolute.strip_prefix(root).ok()?;
    if is_protected_path(relative) {
        return None;
    }
    let relative = if relative.as_os_str().is_empty() {
        "."
    } else {
        relative.to_str()?
    };
    let canonical = canonical_existing_path(root, relative, PROCESS_RUN_TOOL_ID).ok()?;
    (!is_protected_path(canonical.strip_prefix(root).ok()?)).then_some(canonical)
}

fn ordinary_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.nlink() == 1)
}

fn file_arguments(
    root: &Path,
    cwd: &Path,
    program: &str,
    args: &[String],
    argv: &mut Vec<String>,
) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let mut literal = false;
    let mut count = false;
    for arg in args {
        if count {
            arg.parse::<usize>().ok()?;
            argv.push(arg.clone());
            count = false;
        } else if !literal && arg == "--" {
            literal = true;
        } else if !literal && arg.starts_with('-') {
            count = match program {
                "ls" if arg.len() > 1 && arg[1..].bytes().all(|ch| b"alhAd1".contains(&ch)) => {
                    false
                }
                "cat" if matches!(arg.as_str(), "-n" | "-b") => false,
                "head" | "tail" if matches!(arg.as_str(), "-n" | "-c") => true,
                "wc" if arg.len() > 1 && arg[1..].bytes().all(|ch| b"lcmwL".contains(&ch)) => false,
                _ => return None,
            };
            argv.push(arg.clone());
        } else {
            let path = workspace_path(root, cwd, arg)?;
            if !(ordinary_file(&path) || program == "ls" && path.is_dir()) {
                return None;
            }
            paths.push(path);
        }
    }
    if count || (program != "ls" && paths.is_empty()) {
        return None;
    }
    if paths.is_empty() {
        paths.push(cwd.to_path_buf());
    }
    argv.push("--".into());
    for path in &paths {
        argv.push(path.to_str()?.to_owned());
    }
    Some(paths)
}

fn git_arguments(root: &Path, cwd: &Path, args: &[String], argv: &mut Vec<String>) -> Option<()> {
    let (verb, options) = args.split_first()?;
    let (flags, paths) = options.split_at(
        options
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(options.len()),
    );
    let hardening: &[&str] = match verb.as_str() {
        "status"
            if flags.iter().all(|flag| {
                matches!(
                    flag.as_str(),
                    "-s" | "-b"
                        | "-sb"
                        | "-bs"
                        | "--short"
                        | "--branch"
                        | "--porcelain"
                        | "--porcelain=v1"
                        | "--porcelain=v2"
                        | "-uno"
                        | "-unormal"
                        | "--untracked-files=no"
                        | "--untracked-files=normal"
                        | "--untracked-files=all"
                )
            }) =>
        {
            &["--ignore-submodules=all"]
        }
        "log" if log_flags(flags) => &["--no-show-signature", "--no-notes", "--no-patch"],
        "diff"
            if flags.iter().all(|flag| {
                matches!(
                    flag.as_str(),
                    "--stat"
                        | "--shortstat"
                        | "--name-only"
                        | "--name-status"
                        | "--numstat"
                        | "--cached"
                        | "--staged"
                        | "--quiet"
                )
            }) =>
        {
            let summary_only = flags.iter().any(|flag| {
                matches!(
                    flag.as_str(),
                    "--stat"
                        | "--shortstat"
                        | "--name-only"
                        | "--name-status"
                        | "--numstat"
                        | "--quiet"
                )
            });
            let scoped_to_files = paths.len() > 1
                && paths[1..].iter().all(|path| {
                    workspace_path(root, cwd, path).is_some_and(|path| ordinary_file(&path))
                });
            if !summary_only && !scoped_to_files {
                return None;
            }
            &["--no-ext-diff", "--no-textconv", "--ignore-submodules=all"]
        }
        "branch"
            if paths.is_empty()
                && (flags.is_empty() || flags == ["--show-current"] || flags == ["--list"]) =>
        {
            &[]
        }
        "rev-parse"
            if paths.is_empty()
                && (flags == ["--show-toplevel"]
                    || flags == ["--show-prefix"]
                    || flags == ["--abbrev-ref", "HEAD"]) =>
        {
            &[]
        }
        _ => return None,
    };
    for path in paths.iter().skip(1) {
        if path.starts_with(':') || Path::new(path).is_absolute() {
            return None;
        }
        workspace_path(root, cwd, path)?;
    }
    argv.extend(
        [
            "--no-pager",
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    argv.push(verb.clone());
    argv.extend(hardening.iter().map(|flag| (*flag).to_owned()));
    argv.extend(options.iter().cloned());
    Some(())
}

fn log_flags(mut flags: &[String]) -> bool {
    while let Some((flag, rest)) = flags.split_first() {
        flags = rest;
        if matches!(flag.as_str(), "-n" | "--max-count") {
            let Some((count, rest)) = flags.split_first() else {
                return false;
            };
            flags = rest;
            if count.parse::<usize>().is_err() {
                return false;
            }
        } else if !matches!(
            flag.as_str(),
            "--oneline" | "--decorate" | "--no-decorate" | "HEAD"
        ) && flag
            .strip_prefix("--max-count=")
            .or_else(|| flag.strip_prefix('-'))
            .is_none_or(|count| count.parse::<usize>().is_err())
        {
            return false;
        }
    }
    true
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::tools::process::ProcessRunTool;
    use serde_json::json;
    use std::process::Command;

    #[test]
    fn ambiguous_destructive_and_credential_access_requires_review() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".env"), "sentinel").unwrap();
        std::os::unix::fs::symlink(".env", root.join("innocent.txt")).unwrap();
        let commands = [
            json!({"command":["git","reset","--hard","HEAD"]}),
            json!({"command":["git","push","--force"]}),
            json!({"command":["git","log","--show-signature"]}),
            json!({"command":["git","-c","core.fsmonitor=./hook","status"]}),
            json!({"command":["git","diff","--stat","--output=changed"]}),
            json!({"command":["git","diff","--","innocent.txt"]}),
            json!({"command":["cat","innocent.txt"]}),
            json!({"command":["cat","../outside"]}),
            json!({"command":["cat","/etc/passwd"]}),
            json!({"command":["./git","status"]}),
            json!({"command":["ls","-RL"]}),
            json!({"command":["tail","-f","innocent.txt"]}),
            json!({"command":["ls"],"env":{"GIT_DIR":"/tmp"}}),
            json!({"command":["pwd"],"shell":true}),
            json!({"command":["pwd"],"secret_env":{"KEY":"secret-handle"}}),
            json!({"command":["cargo","test","--workspace"]}),
        ];
        for args in commands {
            let input = serde_json::from_value(args.clone()).unwrap();
            assert!(classify(root, &input).is_none(), "{args}");
        }
    }

    #[tokio::test]
    async fn approved_git_and_workspace_reads_run_in_the_real_sandbox() {
        if !super::super::sandbox::kernel_sandbox_available()
            || !Path::new("/usr/bin/git").is_file()
        {
            return;
        }
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let git = |args: &[&str]| {
            let output = Command::new("/usr/bin/git")
                .args(args)
                .current_dir(root)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        std::fs::write(root.join("file.txt"), "fixture\n").unwrap();
        git(&["add", "file.txt"]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-qm",
            "fixture commit",
        ]);
        std::fs::write(root.join("file.txt"), "second fixture\n").unwrap();
        git(&["config", "core.fsmonitor", "/bin/false"]);
        for (args, expected) in [
            (json!(["git", "status", "--short"]), " M file.txt"),
            (
                json!(["git", "log", "-n", "10", "--oneline", "--", "file.txt"]),
                "fixture commit",
            ),
            (json!(["git", "diff", "--", "file.txt"]), "+second fixture"),
            (json!(["cat", "file.txt"]), "second fixture"),
            (json!(["ls", "-a"]), "file.txt"),
            (json!(["pwd"]), root.to_str().unwrap()),
        ] {
            let call = ToolCall::new("fixture-read", "process.run", json!({"command":args}));
            let input = serde_json::from_value(auto_read_args(root, &call).unwrap()).unwrap();
            let result = ProcessRunTool::new(root)
                .unwrap()
                .with_path(root.to_string_lossy())
                .run(input)
                .await
                .unwrap();
            assert_eq!(result.exit_code, Some(0), "{args}: {}", result.stderr.text);
            assert!(
                result.stdout.text.contains(expected),
                "{args}: {}",
                result.stdout.text
            );
        }

        let filter = "printf 'fixture%s\\n' '-helper-ran' >&2; cat";
        git(&["config", "filter.fixture.clean", filter]);
        std::fs::write(
            root.join(".git/info/attributes"),
            "file.txt filter=fixture\n",
        )
        .unwrap();
        let call = ToolCall::new(
            "fixture-filter",
            "process.run",
            json!({"command":["git","diff","--","file.txt"]}),
        );
        let input = serde_json::from_value(auto_read_args(root, &call).unwrap()).unwrap();
        let result = ProcessRunTool::new(root).unwrap().run(input).await.unwrap();
        assert!(!result.stderr.text.contains("fixture-helper-ran\n"));
        assert!(
            result.stderr.text.contains("external filter"),
            "{}",
            result.stderr.text
        );
    }
}
