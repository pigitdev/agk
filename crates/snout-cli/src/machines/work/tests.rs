//! Commands on a machine, through a stand-in `ssh` that runs what it is
//! asked to on this computer, in a home folder of its own.

use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;

use snout_agent::{MachineCheckOutcome, MachineUse, MachineWhen};

use super::super::check::{CheckRequest, check_machine};
use super::*;

/// A machine that is a folder of this computer, reached through a stand-in
/// `ssh`.
pub(crate) struct TestMachine {
    pub ssh: SystemSshRunner,
    /// The machine's home.
    pub home: PathBuf,
    /// While this file is there, the machine doesn't answer.
    pub down: PathBuf,
}

impl TestMachine {
    pub(crate) fn new(dir: &Path) -> Result<Self> {
        let home = dir.join("machine-home");
        let down = dir.join("down");
        std::fs::create_dir_all(&home)?;
        let program = dir.join("ssh");
        // What to run is ssh's last argument, whoever calls it.
        crate::machines::ssh::tests::write_program(
            &program,
            &format!(
                "#!/bin/sh\n\
                 if [ -e {down} ]; then echo 'ssh: connect to host: No route to host' >&2; exit 255; fi\n\
                 for last; do :; done\n\
                 HOME={home} exec sh -c \"$last\"\n",
                down = shell_quote(&down.to_string_lossy()),
                home = shell_quote(&home.to_string_lossy()),
            ),
        )?;
        let path = crate::tools::process::default_path();
        Ok(Self {
            ssh: SystemSshRunner::new(
                program.to_string_lossy(),
                [("PATH".to_owned(), OsString::from(path))],
            ),
            home,
            down,
        })
    }

    pub(crate) fn spec(name: &str) -> MachineSpec {
        MachineSpec {
            name: name.to_owned(),
            host: name.to_owned(),
            folder: "~/snout work".to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::Always,
        }
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    machine: TestMachine,
    tree: PathBuf,
}

fn local_git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()?;
    ensure!(output.status.success(), "git {args:?}: {output:?}");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn fixture() -> Result<Fixture> {
    let dir = tempfile::tempdir()?;
    let machine = TestMachine::new(dir.path())?;
    let tree = dir.path().join("tree");
    std::fs::create_dir_all(tree.join("app/.agenkitty"))?;
    std::fs::create_dir_all(tree.join(".agenkitty"))?;
    local_git(&tree, &["init", "--quiet"])?;
    local_git(&tree, &["config", "user.name", "Machine Test"])?;
    local_git(&tree, &["config", "user.email", "machine@example.invalid"])?;
    std::fs::write(tree.join(".gitignore"), "target/\n.env\n")?;
    std::fs::write(tree.join("app/kept.txt"), "kept\n")?;
    std::fs::write(tree.join("app/gone.txt"), "gone\n")?;
    std::fs::write(tree.join(".agenkitty/plan.md"), "the plan\n")?;
    local_git(&tree, &["add", "--all"])?;
    local_git(&tree, &["commit", "--quiet", "-m", "a private message"])?;
    std::fs::write(tree.join(".env"), "SECRET=1\n")?;
    std::fs::write(tree.join("app/.agenkitty/config.toml"), "# settings\n")?;
    Ok(Fixture { dir, machine, tree })
}

impl Fixture {
    fn copy(&self, bring_back: bool) -> Result<RemoteCopy> {
        RemoteCopy::new(
            self.machine.ssh.clone(),
            TestMachine::spec("build-box"),
            "a-plan-1",
            "task-1",
            &self.tree,
            &self.tree.join("app"),
            bring_back,
        )
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("log")
    }

    fn remote(&self) -> PathBuf {
        self.machine.home.join("snout work/a-plan-1")
    }

    async fn run(&self, copy: &RemoteCopy, command: &str) -> Result<(MachineRun, String)> {
        let run = copy.run(command, None, &self.log()).await?;
        Ok((run, std::fs::read_to_string(self.log())?))
    }
}

#[tokio::test]
async fn a_command_runs_on_the_files_as_they_stand_and_its_changes_come_back() -> Result<()> {
    let f = fixture()?;
    std::fs::write(f.tree.join("app/new file.txt"), "not committed\n")?;
    std::fs::remove_file(f.tree.join("app/gone.txt"))?;
    let index = std::fs::read(f.tree.join(".git/index"))?;
    let copy = f.copy(true)?;
    let (run, said) = f
        .run(
            &copy,
            "ls; pwd; cat 'new file.txt'; echo to-stderr >&2; echo made > made.txt; \
             printf 'a\\0b' > data.bin; echo more >> kept.txt; rm 'new file.txt'; \
             mkdir -p ../target; echo o > ../target/out; chmod +x made.txt; exit 3",
        )
        .await?;
    assert_eq!(
        run,
        MachineRun {
            exit_code: 3,
            changed: true
        },
        "{said}"
    );
    assert!(said.contains("not committed"), "{said}");
    assert!(said.contains("to-stderr"), "{said}");
    assert!(said.contains("snout work/a-plan-1/task-1/app"), "{said}");
    assert!(!said.contains("gone.txt"), "{said}");
    let app = f.tree.join("app");
    assert_eq!(std::fs::read_to_string(app.join("made.txt"))?, "made\n");
    assert_eq!(
        std::fs::metadata(app.join("made.txt"))?
            .permissions()
            .mode()
            & 0o111,
        0o111
    );
    assert_eq!(std::fs::read(app.join("data.bin"))?, b"a\0b");
    assert_eq!(
        std::fs::read_to_string(app.join("kept.txt"))?,
        "kept\nmore\n"
    );
    assert!(!app.join("new file.txt").exists());
    assert!(!f.tree.join("target").exists());
    // The worktree's own index didn't move.
    assert_eq!(std::fs::read(f.tree.join(".git/index"))?, index);
    // What the build left stays for the next command, and nothing is new.
    let (run, said) = f.run(&copy, "cat ../target/out").await?;
    assert_eq!((run.exit_code, run.changed), (0, false), "{said}");
    Ok(())
}

#[tokio::test]
async fn ignored_files_settings_history_and_this_computers_environment_stay_here() -> Result<()> {
    let f = fixture()?;
    let copy = f.copy(true)?;
    let (_, said) = f
        .run(
            &copy,
            "cd ..; ls -A . app; git log --all --format='%s %an %ae'; env",
        )
        .await?;
    for private in [
        ".env",
        ".agenkitty",
        "a private message",
        "Machine Test",
        "example.invalid",
        "SSH_ASKPASS",
        "GIT_AUTHOR",
    ] {
        assert!(!said.contains(private), "{private} went along: {said}");
    }
    let cache = f.remote().join("cache");
    assert!(
        said.contains(&format!("PLAN_CACHE={}", cache.display())),
        "{said}"
    );
    Ok(())
}

#[tokio::test]
async fn a_machine_cant_write_snouts_own_files_or_outside_the_folder() -> Result<()> {
    let f = fixture()?;
    let copy = f.copy(true)?;
    let (run, _) = f
        .run(
            &copy,
            "mkdir -p .agenkitty ../.agenkitty; echo bad > .agenkitty/config.toml; \
             echo bad > ../.agenkitty/plan.md; echo fine > fine.txt",
        )
        .await?;
    assert!(run.changed);
    assert_eq!(
        std::fs::read_to_string(f.tree.join("app/.agenkitty/config.toml"))?,
        "# settings\n"
    );
    assert_eq!(
        std::fs::read_to_string(f.tree.join(".agenkitty/plan.md"))?,
        "the plan\n"
    );
    assert!(f.tree.join("app/fine.txt").exists());
    let outside = copy
        .run("true", Some(Path::new("../..")), &f.log())
        .await
        .expect_err("outside the task's folder");
    assert!(outside.to_string().contains("inside"), "{outside}");
    Ok(())
}

#[tokio::test]
async fn a_check_leaves_the_folder_here_as_it_was() -> Result<()> {
    let f = fixture()?;
    let copy = f.copy(false)?;
    let (run, _) = f.run(&copy, "echo made > made.txt").await?;
    assert_eq!((run.exit_code, run.changed), (0, false));
    assert!(!f.tree.join("app/made.txt").exists());
    Ok(())
}

#[tokio::test]
async fn a_change_that_doesnt_fit_the_files_here_changes_nothing() -> Result<()> {
    let f = fixture()?;
    let copy = f.copy(true)?;
    // The file here changes while the command runs there.
    let here = f.tree.join("app/kept.txt");
    let command = format!(
        "echo other > {}; echo more >> kept.txt; echo made > made.txt",
        shell_quote(&here.to_string_lossy())
    );
    let error = copy
        .run(&command, None, &f.log())
        .await
        .expect_err("it doesn't fit");
    assert!(error.to_string().contains("doesn't fit"), "{error:#}");
    assert_eq!(std::fs::read_to_string(&here)?, "other\n");
    assert!(!f.tree.join("app/made.txt").exists());
    Ok(())
}

#[tokio::test]
async fn a_machine_that_doesnt_answer_is_lost() -> Result<()> {
    let f = fixture()?;
    let copy = f.copy(true)?;
    std::fs::write(&f.machine.down, "")?;
    let error = copy
        .run("true", None, &f.log())
        .await
        .expect_err("no answer");
    let lost = error
        .downcast_ref::<MachineLost>()
        .context("the machine is lost")?;
    assert_eq!(lost.machine, "build-box");
    assert!(lost.detail.contains("No route to host"), "{lost}");
    assert_eq!(&copy.lost().await, lost);
    Ok(())
}

/// Whether a process by the id kept in `file` runs.
fn runs(file: &Path) -> bool {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|id| id.trim().parse().ok())
        .is_some_and(|id| nix::sys::signal::kill(nix::unistd::Pid::from_raw(id), None).is_ok())
}

async fn until(what: &str, holds: impl Fn() -> bool) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !holds() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .with_context(|| format!("never happened: {what}"))
}

#[tokio::test]
async fn stopping_a_command_ends_it_on_the_machine_and_its_mark_goes() -> Result<()> {
    let f = fixture()?;
    let copy = f.copy(true)?;
    let ids = f.dir.path().join("ids");
    std::fs::create_dir(&ids)?;
    let command = format!(
        "cd {}; sleep 300 & echo $! > child; echo $$ > own; wait",
        shell_quote(&ids.to_string_lossy())
    );
    let active = || {
        std::fs::read_dir(f.remote())
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".snout-plan-active.")
            })
    };
    {
        let log = f.log();
        let running = copy.run(&command, None, &log);
        tokio::pin!(running);
        tokio::select! {
            ended = &mut running => bail!("it ended: {ended:?}"),
            started = until("the command starts", || ids.join("own").exists() && active()) => started?,
        }
        assert!(runs(&ids.join("child")));
    }
    until("the command ends", || {
        !runs(&ids.join("child")) && !runs(&ids.join("own")) && !active()
    })
    .await
}

#[tokio::test]
async fn what_a_command_leaves_running_ends_with_it() -> Result<()> {
    let f = fixture()?;
    let copy = f.copy(true)?;
    let id = f.dir.path().join("id");
    let (run, _) = f
        .run(
            &copy,
            &format!(
                "sleep 300 & echo $! > {}; echo done",
                shell_quote(&id.to_string_lossy())
            ),
        )
        .await?;
    assert_eq!(run.exit_code, 0);
    until("what it started ends", || !runs(&id)).await
}

#[tokio::test]
async fn a_check_counts_the_commands_of_other_plans_by_both_marks() -> Result<()> {
    let f = fixture()?;
    let folder = f.machine.home.join("snout work");
    for (plan, mark) in [("now", ".snout-plan"), ("before", ".agk-plan")] {
        std::fs::create_dir_all(folder.join(plan))?;
        let active = format!("{mark}-active.{}", std::process::id());
        std::fs::write(folder.join(plan).join(active), "")?;
    }
    let request = CheckRequest::new("~/snout work").for_plan("mine", &[]);
    match check_machine(&f.machine.ssh, "build-box", &request).await {
        MachineCheckOutcome::Ready(check) => assert_eq!(check.active_plans, 2),
        other => panic!("{other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn only_snouts_own_folder_is_removed() -> Result<()> {
    let f = fixture()?;
    let copy = f.copy(true)?;
    f.run(&copy, "true").await?;
    let spec = TestMachine::spec("build-box");
    let other = f.machine.home.join("snout work/not-snouts");
    std::fs::create_dir_all(&other)?;
    remove_plan(&f.machine.ssh, &spec, "not-snouts").await?;
    assert!(other.exists());
    remove_plan(&f.machine.ssh, &spec, "a-plan-1").await?;
    assert!(!f.remote().exists());

    // A plan's folder from when Snout was called AGK.
    std::fs::write(other.join(".agk-plan"), "")?;
    remove_plan(&f.machine.ssh, &spec, "not-snouts").await?;
    assert!(!other.exists());
    assert!(
        remove_plan(&f.machine.ssh, &spec, "../snout work")
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn a_plans_folder_belongs_to_its_session() {
    assert_eq!(plan_folder("fix", "one"), plan_folder("fix", "one"));
    assert_ne!(plan_folder("fix", "one"), plan_folder("fix", "two"));
    assert!(check_name(&plan_folder("fix", "one")).is_ok());
}
