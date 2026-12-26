use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::rc::Rc;
use std::time::UNIX_EPOCH;

use cargo_metadata::PackageName;

use super::Environment;
use super::session::SessionFolders;
use super::session::SessionVariables;
use super::tests;
use super::tree;
use super::tree::WatchScope;
use super::watch;
use super::watch::Check;
use super::watch::Watch;
use crate::call::Package;
use crate::cli::Refusal;
use crate::cli::tests::package;
use crate::constants::GIT;
use crate::constants::PREFIX;

type TestResult = Result<(), Box<dyn Error>>;

fn environment(root: &Path) -> Result<Environment, Box<dyn Error>> {
    Ok(Environment::from([
        ("PATH".into(), tests::search_path()?),
        ("HOME".into(), root.display().to_string()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
    ]))
}

fn start(root: &Path, packages: &[&Package]) -> Result<Watch, Box<dyn Error>> {
    let scope = WatchScope::new(&tests::workspace(root)?, packages)?;
    Ok(Watch::start(
        root,
        &environment(root)?,
        &SessionFolders::default(),
        Rc::new(scope),
    )?)
}

#[test]
fn cargo_inputs() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    fs::create_dir(root.join(".cargo"))?;
    for path in [
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain",
        "rust-toolchain.toml",
        ".cargo/config.toml",
    ] {
        let mut watch = start(root, &[])?;
        fs::write(root.join(path), "changed")?;
        assert_eq!(watch.check(), Check::Changed(path.into()), "{path}");
    }
    Ok(())
}

#[test]
fn member_inputs() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let a = package("a")?;
    for (packages, path) in [
        (&[&a][..], "a/src/lib.rs"),
        (&[&a], "b/src/lib.rs"),
        (&[&a], "c/Cargo.toml"),
        (&[], "c/src/lib.rs"),
    ] {
        let mut watch = start(root, packages)?;
        fs::write(root.join(path), "changed")?;
        assert_eq!(watch.check(), Check::Changed(path.into()), "{path}");
    }
    Ok(())
}

#[test]
fn outside_scope() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let mut env = environment(root)?;
    for name in ["activity", "run", "session"] {
        let path = root.join("a").join(name);
        fs::create_dir(&path)?;
        env.insert(name.into(), path.display().to_string());
    }
    let folders = SessionVariables {
        results:  &["run", "session"],
        activity: "activity",
    }
    .read(&env);
    let scope = Rc::new(WatchScope::new(
        &tests::workspace(root)?,
        &[&package("a")?],
    )?);
    let before = tree::read(root, &env, &folders)?.source(&scope).finish();
    let mut watch = Watch::start(root, &env, &folders, Rc::clone(&scope))?;
    for path in [
        "c/src/lib.rs",
        "a/run/data",
        "a/session/data",
        "a/activity/data",
    ] {
        fs::write(root.join(path), "changed")?;
        assert_eq!(watch.check(), Check::Same, "{path}");
    }
    assert_eq!(
        tree::read(root, &env, &folders)?.source(&scope).finish(),
        before
    );
    for path in ["notes", "Cargo.toml.bak", ".cargo"] {
        fs::write(root.join(path), "changed")?;
        assert_eq!(watch.check(), Check::Same, "{path}");
    }
    Ok(())
}

#[test]
fn nested_workspace() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let inner = root.join("inner");
    fs::create_dir(&inner)?;
    for name in ["Cargo.toml", "a", "b", "c"] {
        fs::rename(root.join(name), inner.join(name))?;
    }
    let mut watch = start(&inner, &[&package("a")?])?;
    fs::write(root.join("Cargo.lock"), "outer")?;
    assert_eq!(watch.check(), Check::Same);
    fs::write(inner.join("Cargo.lock"), "inner")?;
    assert_eq!(watch.check(), Check::Changed("inner/Cargo.lock".into()));
    Ok(())
}

#[test]
fn git_changes() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let mut watch = start(root, &[&package("a")?])?;
    fs::set_permissions(root.join("a/src/lib.rs"), fs::Permissions::from_mode(0o755))?;
    assert_eq!(watch.check(), Check::Changed("a/src/lib.rs".into()));

    let mut watch = start(root, &[&package("a")?])?;
    fs::write(root.join("a/src/new.rs"), "new")?;
    tests::git(root, &["add", "a/src/new.rs"])?;
    assert_eq!(watch.check(), Check::Changed("a/src/new.rs".into()));

    for (added, deleted, first) in [
        ("b/src/second.rs", "a/src/lib.rs", "a/src/lib.rs"),
        ("a/src/first.rs", "b/src/lib.rs", "a/src/first.rs"),
    ] {
        let mut watch = start(root, &[&package("a")?])?;
        fs::write(root.join(added), "other")?;
        fs::remove_file(root.join(deleted))?;
        assert_eq!(watch.check(), Check::Changed(first.into()));
    }
    Ok(())
}

#[test]
fn global_excludes() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    fs::write(root.join("a/local.rs"), "local")?;
    let config = tempfile::TempDir::new()?;
    let target = tempfile::TempDir::new()?;
    let direct = config.path().join("excludes");
    let link = config.path().join("link");
    let folder = config.path().join("folder");
    symlink(target.path().join("file"), &link)?;
    symlink(target.path(), &folder)?;
    for (configured, created) in [
        (direct.clone(), direct),
        (link, target.path().join("file")),
        (folder.join("ignore"), target.path().join("ignore")),
    ] {
        tests::git(
            root,
            &[
                "config",
                "core.excludesFile",
                &configured.display().to_string(),
            ],
        )?;
        let mut watch = start(root, &[&package("a")?])?;
        fs::write(created, "local.rs\n")?;
        assert_eq!(
            watch.check(),
            Check::Changed("a/local.rs".into()),
            "{configured:?}"
        );
    }
    Ok(())
}

#[test]
fn unreadable_folder_outside_scope() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let folder = root.join("private");
    fs::create_dir(&folder)?;
    let mut watch = start(root, &[&package("a")?])?;
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o000))?;
    fs::write(root.join("notes"), "outside")?;
    let unchanged = watch.check();
    fs::write(root.join("a/src/lib.rs"), "edited")?;
    let changed = watch.check();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    assert_eq!(unchanged, Check::Same);
    assert_eq!(changed, Check::Changed("a/src/lib.rs".into()));
    Ok(())
}

#[test]
fn unknown_package_scope() -> TestResult {
    let dir = tests::repository()?;
    let facts = tests::workspace(dir.path())?;
    let missing =
        Package::new("missing", &[PackageName::new("missing".into())]).map_err(Refusal::from)?;
    let Err(error) = WatchScope::new(&facts, &[&missing]) else {
        return Err("unknown package accepted".into());
    };
    assert_eq!(error.0, "missing");
    Ok(())
}

#[test]
fn git_reads() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let bin = root.join("ignored");
    fs::create_dir(&bin)?;
    tests::executable(
        &bin.join(GIT),
        &format!(
            r#"
printf x >> "$HOME/ignored/starts"
[ ! -f "$HOME/ignored/offline" ] || exit 1
if [ "$2" = ls-files ] && [ -f "$HOME/ignored/no-stats" ]; then exit 1; fi
export PATH="$ORIGINAL_PATH"
exec {GIT} "$@"
"#
        ),
    )?;
    let mut env = environment(root)?;
    let path = env["PATH"].clone();
    env.insert("PATH".into(), format!("{}:{path}", bin.display()));
    env.insert("ORIGINAL_PATH".into(), path);
    let folders = SessionFolders::default();
    let facts = tests::workspace(root)?;
    let scope = Rc::new(WatchScope::new(&facts, &[])?);
    let start_watch = || Watch::start(root, &env, &folders, Rc::clone(&scope));
    let offline = bin.join("offline");
    fs::write(&offline, "stop")?;
    assert!(start_watch().is_err());
    fs::remove_file(&offline)?;
    let no_stats = bin.join("no-stats");
    fs::write(&no_stats, "stop")?;
    let mut watch = start_watch()?;
    let starts = || fs::metadata(bin.join("starts")).map(|metadata| metadata.len());
    let without_stats = starts()?;
    fs::remove_file(no_stats)?;
    assert_eq!(watch.check(), Check::Same);
    let initial = starts()?;
    assert!(initial > without_stats);
    assert_eq!(watch.check(), Check::Same);
    assert_eq!(starts()?, initial);
    let path = root.join("a/src/lib.rs");
    fs::File::open(&path)?.set_modified(UNIX_EPOCH)?;
    assert_eq!(watch.check(), Check::Same);
    let refreshed = starts()?;
    assert!(refreshed > initial);
    assert_eq!(watch.check(), Check::Same);
    assert_eq!(starts()?, refreshed);
    fs::write(&offline, "stop")?;
    fs::write(path, "edited")?;
    assert_eq!(watch.check(), Check::Unreadable);
    fs::remove_file(offline)?;
    assert_eq!(watch.check(), Check::Changed("a/src/lib.rs".into()));
    Ok(())
}

#[test]
fn cancellation_line() {
    assert_eq!(
        watch::cancelled("test", Path::new("a/file name.rs")),
        format!(
            "{PREFIX} cancelled — the tree changed while test ran (a/file name.rs), so this result would be stale. Resubmit the test when your edits are done.\n"
        )
    );
}
