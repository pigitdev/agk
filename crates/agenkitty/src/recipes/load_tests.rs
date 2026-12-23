use super::*;

#[tokio::test]
async fn changed_files_new_ones_and_paths_pick_scopes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // A workspace inside the repository names files from its own folder.
    let root = dir.path().join("app");
    std::fs::create_dir_all(root.join("tui"))?;
    std::fs::create_dir_all(root.join("core"))?;
    std::fs::write(root.join("tui/a.rs"), "a")?;
    std::fs::write(dir.path().join("outside"), "a")?;
    let git = |args: &'static [&'static str]| agenkitty_run::git::git(dir.path(), args);
    git(&["init", "-q"]).await?;
    git(&["add", "."]).await?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "-qm",
        "first",
    ])
    .await?;
    let recipes = parse(
        "[test]\ndefault = [\"all\"]\n[[test.scope]]\nname = \"tui\"\npaths = [\"tui/**\"]\nrun = [\"t\"]\n[[test.scope]]\nname = \"core\"\npaths = [\"core/**\"]\nrun = [\"c\"]\n",
    )?;
    let error = choose(&root, &recipes, None).await.expect_err("no changes");
    assert!(error.to_string().contains("`tui`, `core`"), "{error}");

    std::fs::write(root.join("tui/a.rs"), "b")?;
    std::fs::write(dir.path().join("outside"), "b")?;
    let (asked, chosen) = choose(&root, &recipes, Some("changed")).await?;
    assert_eq!(
        (asked.as_str(), chosen.names().as_str()),
        ("changed files", "tui")
    );

    std::fs::write(root.join("core/new file.rs"), "b")?;
    let (_, chosen) = choose(&root, &recipes, None).await?;
    assert_eq!(chosen.names(), "tui, core");
    assert_eq!(
        choose(&root, &recipes, Some("all")).await?.1.names(),
        "default"
    );
    assert_eq!(
        choose(&root, &recipes, Some("core")).await?.1.names(),
        "core"
    );
    assert_eq!(
        choose(&root, &recipes, Some("tui/a.rs")).await?.1.names(),
        "tui"
    );
    let (_, chosen) = choose(&root, &recipes, Some("core, tui/a.rs, core")).await?;
    assert_eq!(chosen.names(), "core, tui");
    let error = choose(&root, &recipes, Some("nope"))
        .await
        .expect_err("a stranger");
    assert!(
        error
            .to_string()
            .starts_with("No scope or path is called `nope`")
    );
    Ok(())
}
