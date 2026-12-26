use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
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
    start_with_env(root, &environment(root)?, packages)
}

fn start_with_env(
    root: &Path,
    env: &Environment,
    packages: &[&Package],
) -> Result<Watch, Box<dyn Error>> {
    let scope = WatchScope::new(&tests::workspace(root)?, packages)?;
    Ok(Watch::start(
        root,
        env,
        &SessionFolders::default(),
        Rc::new(scope),
    )?)
}

fn changed_inputs(root: &Path, packages: &[&Package], paths: &[&str]) -> TestResult {
    let mut watch = start(root, packages)?;
    for path in paths.iter().rev() {
        let before = watch.current_facts()?;
        fs::write(root.join(path), "changed")?;
        assert_ne!(watch.current_facts()?, before, "{path}");
    }
    let expected: Vec<_> = paths.iter().map(PathBuf::from).collect();
    assert_eq!(watch.changed_paths()?, expected);
    Ok(())
}

#[test]
fn cargo_inputs() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    fs::create_dir(root.join(".cargo"))?;
    changed_inputs(
        root,
        &[],
        &[
            ".cargo/config.toml",
            "Cargo.lock",
            "Cargo.toml",
            "rust-toolchain",
            "rust-toolchain.toml",
        ],
    )
}

#[test]
fn member_inputs() -> TestResult {
    let dir = tests::repository()?;
    changed_inputs(
        dir.path(),
        &[&package("a")?],
        &["a/src/lib.rs", "b/src/lib.rs", "c/Cargo.toml"],
    )
}

#[test]
fn workspace_inputs() -> TestResult {
    let dir = tests::repository()?;
    changed_inputs(dir.path(), &[], &["c/src/lib.rs"])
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
    Ok(())
}

#[test]
fn unwatched_root_files() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let mut watch = start(root, &[&package("a")?])?;
    for path in ["notes", "Cargo.toml.bak", ".cargo"] {
        fs::write(root.join(path), "changed")?;
    }
    assert_eq!(watch.changed_paths()?, [] as [std::path::PathBuf; 0]);
    assert_eq!(watch.check(), Check::Same);
    Ok(())
}

#[test]
fn nested_workspace() -> TestResult {
    let dir = tests::repository_with_workspace("inner")?;
    let root = dir.path();
    let inner = root.join("inner");
    let mut watch = start(&inner, &[&package("a")?])?;
    fs::write(root.join("Cargo.lock"), "outer")?;
    fs::write(inner.join("Cargo.lock"), "inner")?;
    assert_eq!(watch.check(), Check::Changed("inner/Cargo.lock".into()));
    Ok(())
}

fn git_change(expected: &str, change: impl FnOnce(&Path) -> TestResult) -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let mut watch = start(root, &[&package("a")?])?;
    change(root)?;
    assert_eq!(watch.check(), Check::Changed(expected.into()));
    Ok(())
}

#[test]
fn executable_bit() -> TestResult {
    git_change("a/src/lib.rs", |root| {
        fs::set_permissions(root.join("a/src/lib.rs"), fs::Permissions::from_mode(0o755))?;
        Ok(())
    })
}

#[test]
fn staged_file() -> TestResult {
    git_change("a/src/new.rs", |root| {
        fs::write(root.join("a/src/new.rs"), "new")?;
        tests::git(root, &["add", "a/src/new.rs"])
    })
}

#[test]
fn deletion_sorts_first() -> TestResult {
    git_change("a/src/lib.rs", |root| {
        fs::write(root.join("b/src/second.rs"), "other")?;
        fs::remove_file(root.join("a/src/lib.rs"))?;
        Ok(())
    })
}

#[test]
fn addition_sorts_first() -> TestResult {
    git_change("a/src/first.rs", |root| {
        fs::write(root.join("a/src/first.rs"), "other")?;
        fs::remove_file(root.join("b/src/lib.rs"))?;
        Ok(())
    })
}

#[test]
fn deleted_file_returns() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let path = root.join("a/src/lib.rs");
    fs::remove_file(&path)?;
    let mut watch = start(root, &[&package("a")?])?;
    fs::write(path, "restored")?;
    assert_eq!(watch.check(), Check::Changed("a/src/lib.rs".into()));
    Ok(())
}

fn global_excludes(configured: &Path, created: &Path) -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    fs::write(root.join("a/local.rs"), "local")?;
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
    Ok(())
}

#[test]
fn excludes_file() -> TestResult {
    let config = tempfile::TempDir::new()?;
    let direct = config.path().join("excludes");
    global_excludes(&direct, &direct)
}

#[test]
fn excludes_file_link() -> TestResult {
    let config = tempfile::TempDir::new()?;
    let target = tempfile::TempDir::new()?;
    let link = config.path().join("link");
    let file = target.path().join("file");
    symlink(&file, &link)?;
    global_excludes(&link, &file)
}

#[test]
fn excludes_folder_link() -> TestResult {
    let config = tempfile::TempDir::new()?;
    let target = tempfile::TempDir::new()?;
    let folder = config.path().join("folder");
    symlink(target.path(), &folder)?;
    global_excludes(&folder.join("ignore"), &target.path().join("ignore"))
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
    let dir = tempfile::TempDir::new()?;
    let facts = tests::workspace(dir.path())?;
    let missing =
        Package::new("missing", &[PackageName::new("missing".into())]).map_err(Refusal::from)?;
    let Err(error) = WatchScope::new(&facts, &[&missing]) else {
        return Err("unknown package accepted".into());
    };
    assert_eq!(error.0, "missing");
    Ok(())
}

fn git_environment(root: &Path) -> Result<Environment, Box<dyn Error>> {
    let bin = root.join("ignored");
    fs::create_dir(&bin)?;
    tests::executable(
        &bin.join(GIT),
        &format!(
            r#"
printf x >> "$HOME/ignored/starts"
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
    Ok(env)
}

fn starts(root: &Path) -> std::io::Result<u64> {
    fs::metadata(root.join("ignored/starts")).map(|metadata| metadata.len())
}

#[test]
fn missing_file_facts() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let env = git_environment(root)?;
    let no_stats = root.join("ignored/no-stats");
    fs::write(&no_stats, "stop")?;
    let mut watch = start_with_env(root, &env, &[])?;
    let without_stats = starts(root)?;
    fs::remove_file(no_stats)?;
    assert_eq!(watch.check(), Check::Same);
    let initial = starts(root)?;
    assert!(initial > without_stats);
    assert_eq!(watch.check(), Check::Same);
    assert_eq!(starts(root)?, initial);
    Ok(())
}

#[test]
fn touched_file() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let mut watch = start_with_env(root, &git_environment(root)?, &[])?;
    let initial = starts(root)?;
    assert_eq!(watch.check(), Check::Same);
    assert_eq!(starts(root)?, initial);
    let path = root.join("a/src/lib.rs");
    fs::File::open(&path)?.set_modified(UNIX_EPOCH)?;
    assert_eq!(watch.check(), Check::Same);
    let refreshed = starts(root)?;
    assert!(refreshed > initial);
    assert_eq!(watch.check(), Check::Same);
    assert_eq!(starts(root)?, refreshed);
    Ok(())
}

#[test]
fn git_recovers() -> TestResult {
    let dir = tests::repository()?;
    let root = dir.path();
    let git = root.join(".git");
    let offline = root.join("offline");
    let mut env = environment(root)?;
    // Prevent Git from finding a parent repository while .git is absent.
    env.insert("GIT_DIR".into(), git.display().to_string());
    fs::rename(&git, &offline)?;
    assert!(start_with_env(root, &env, &[]).is_err());
    fs::rename(&offline, &git)?;
    let mut watch = start_with_env(root, &env, &[])?;
    assert_eq!(watch.check(), Check::Same);
    fs::rename(&git, &offline)?;
    fs::write(root.join("a/src/lib.rs"), "edited")?;
    assert_eq!(watch.check(), Check::Unreadable);
    fs::rename(offline, git)?;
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
