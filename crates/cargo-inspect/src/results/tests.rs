use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitStatus;
use std::rc::Rc;

use cargo_metadata::Metadata;
use chrono::FixedOffset;
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;

use self::Change::Changed;
use self::Change::Same;
use super::Environment;
use super::hash::Hash;
use super::key;
use super::key::BuildFolder;
use super::key::BuildIdentity;
use super::key::Checkout;
use super::key::EnvironmentPolicy;
use super::key::GpuTestSelection;
use super::key::KeyInputs;
use super::key::Membership;
use super::key::OutputFolders;
use super::key::Step;
use super::key::StepKeys;
use super::key::VerdictKey;
use super::saved::Activity;
use super::saved::Author;
use super::saved::Claim;
use super::saved::DisplayMode;
use super::saved::Execution;
use super::saved::Host;
use super::saved::HostName;
use super::saved::Judgment;
use super::saved::Lookup;
use super::saved::LookupFacts;
use super::saved::LookupStage;
use super::saved::Machine;
use super::saved::Miss;
use super::saved::Record;
use super::saved::ResultStore;
use super::saved::Run;
use super::saved::SavedTime;
use super::saved::Source;
use super::saved::Transfer;
use super::saved::Zone;
use super::session::SessionVariables;
use super::tools;
use super::tools::LintTool;
use super::tools::LintVersions;
use super::tools::ToolError;
use super::tree;
use super::tree::Tree;
use super::watch::Check;
use super::watch::Watch;
use crate::call::Command as StepCommand;
use crate::call::GpuTests;
use crate::call::SavedResults;
use crate::cli::tests;
use crate::constants::CARGO;
use crate::constants::EXPIRING_LIMIT;
use crate::constants::GIT;
use crate::constants::HANG_GUARD;
use crate::constants::PREFIX;
use crate::constants::TAPLO;
use crate::workspace::WorkspaceFacts;

const REMOTE: HostName<'static> = HostName {
    word:  "mac",
    label: "the Mac",
};
const VARIABLES: SessionVariables<'static> = SessionVariables {
    results:  &["UNIT_RUN_DIR", "UNIT_SESSION_DIR"],
    activity: "UNIT_SESSION_DIR",
};
const LINT_TOOLS: [(LintTool, &str); 4] = [
    (LintTool::Mend, "cargo mend"),
    (LintTool::Taplo, TAPLO),
    (LintTool::Rustfmt, "rustfmt"),
    (LintTool::Clippy, "clippy"),
];

type ResultOf<T> = Result<T, Box<dyn Error>>;

pub(super) fn search_path() -> ResultOf<String> {
    std::env::var("PATH").map_err(|error| format!("cannot read PATH: {error}").into())
}

pub(super) fn git(root: &Path, args: &[&str]) -> ResultOf<()> {
    let result = Command::new(GIT)
        .env_clear()
        .env("PATH", search_path()?)
        .env("HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "maintenance.auto=false",
        ])
        .args(args)
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "{GIT} {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    Ok(())
}

fn commit(root: &Path) -> ResultOf<()> {
    git(root, &["add", "--all"])?;
    git(root, &["commit", "-qm", "Save the test inputs"])
}

pub(super) fn repository() -> ResultOf<TempDir> { repository_with_workspace("") }

pub(super) fn repository_with_workspace(relative: &str) -> ResultOf<TempDir> {
    let dir = TempDir::new()?;
    let root = dir.path();
    git(root, &["init", "-q"])?;
    fs::write(root.join(".gitignore"), "ignored/\n")?;
    let workspace = root.join(relative);
    fs::create_dir_all(&workspace)?;
    fs::write(
        workspace.join("Cargo.toml"),
        "[workspace]\nmembers=['a','b','c']\n",
    )?;
    for name in ["a", "b", "c"] {
        let folder = workspace.join(name);
        fs::create_dir_all(folder.join("src"))?;
        let dependencies = if name == "a" {
            "[dependencies]\nb={path='../b'}\n"
        } else {
            ""
        };
        fs::write(
            folder.join("Cargo.toml"),
            format!("[package]\nname='{name}'\nversion='1.0.0'\n{dependencies}"),
        )?;
        fs::write(folder.join("src/lib.rs"), "pub fn run() {}\n")?;
    }
    symlink("a/src/lib.rs", root.join("link"))?;
    commit(root)?;
    Ok(dir)
}

pub(super) fn workspace(root: &Path) -> ResultOf<WorkspaceFacts> {
    let mut packages = ["a", "b", "c"].map(|name| {
        json!({
            "id":name, "name":name, "version":"1.0.0", "targets":[], "features":{},
            "dependencies":[], "manifest_path":root.join(name).join("Cargo.toml")
        })
    });
    packages[0]["dependencies"] = json!([{
        "name":"b","kind":null,"req":"*","optional":false,"uses_default_features":true,
        "features":[],"path":root.join("b")
    }]);
    let metadata: Metadata = serde_json::from_value(json!({
        "packages":packages, "workspace_members":["a","b","c"], "workspace_root":root,
        "target_directory":root.join("target"),"version":1
    }))?;
    Ok(WorkspaceFacts::from(metadata))
}

pub(super) fn executable(path: &Path, script: &str) -> ResultOf<()> {
    fs::write(path, format!("#!/bin/sh\n{script}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Output of a fake tool, and the file that holds it.
struct FakeVersion {
    file: &'static str,
    text: &'static str,
}

impl From<LintTool> for FakeVersion {
    fn from(tool: LintTool) -> Self {
        let (file, text) = match tool {
            LintTool::Mend => ("cargo.d/mend", "git_hash: abc123\nbuild_id: first\n"),
            LintTool::Taplo => ("taplo.d/version", "taplo 1\n"),
            LintTool::Rustfmt => ("cargo.d/rustfmt", "fmt 1\n"),
            LintTool::Clippy => ("cargo.d/clippy", "clippy 1\n"),
        };
        Self { file, text }
    }
}

fn fake_identity(tool: LintTool) -> Result<String, ToolError> {
    tool.identity(ExitStatus::default(), FakeVersion::from(tool).text.into())
}

/// Versions that the fake tools give, read without a process.
fn fake_versions() -> LintVersions { LintVersions::collect(fake_identity) }

/// Fake versions, with `status` and `stdout` as the output of `changed`.
fn versions_with(changed: LintTool, status: ExitStatus, stdout: &[u8]) -> LintVersions {
    LintVersions::collect(|tool| {
        if tool == changed {
            tool.identity(status, stdout.into())
        } else {
            fake_identity(tool)
        }
    })
}

fn fake_tools(folder: &Path) -> ResultOf<()> {
    fs::create_dir_all(folder)?;
    executable(
        &folder.join(CARGO),
        r#"
case "$*" in
    'mend --build-info') file=mend ;;
    '+nightly fmt --version') file=rustfmt ;;
    'clippy --version') file=clippy ;;
    *) exit 2 ;;
esac
while IFS= read -r line; do printf '%s\n' "$line"; done < "$0.d/$file"
"#,
    )?;
    executable(
        &folder.join(TAPLO),
        r#"
[ "$*" = '--version' ] || exit 2
while IFS= read -r line; do printf '%s\n' "$line"; done < "$0.d/version"
"#,
    )?;
    fs::create_dir(folder.join("cargo.d"))?;
    fs::create_dir(folder.join("taplo.d"))?;
    for (tool, _) in LINT_TOOLS {
        let FakeVersion { file, text } = FakeVersion::from(tool);
        fs::write(folder.join(file), text)?;
    }
    Ok(())
}

struct Project {
    dir:      TempDir,
    env:      Environment,
    facts:    WorkspaceFacts,
    versions: LintVersions,
    inputs:   KeyInputs,
    tree:     Tree,
}

impl Project {
    fn new() -> ResultOf<Self> {
        let dir = repository()?;
        let root = dir.path().canonicalize()?;
        let bin = root.join("ignored");
        fake_tools(&bin)?;
        let env = Environment::from([
            (
                "PATH".into(),
                format!("{}:{}", bin.display(), search_path()?),
            ),
            ("HOME".into(), root.display().to_string()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            (
                "UNIT_SESSION_DIR".into(),
                root.join("session").display().to_string(),
            ),
            (
                "UNIT_RUN_DIR".into(),
                root.join("run").display().to_string(),
            ),
        ]);
        let inputs = KeyInputs {
            rustc:         "rustc 1".into(),
            lint_settings: Hash::file(&bin.join("cargo.d/mend"))?,
            program:       Hash::file(&bin.join(CARGO))?,
            policy:        EnvironmentPolicy {
                names:    vec!["COLOR".into()],
                prefixes: vec!["DEMO_".into()],
                fixed:    Environment::from([("TERM".into(), "dumb".into())]),
            },
            forwarded:     Environment::new(),
            gpu:           GpuTestSelection {
                filter:  String::new(),
                targets: vec![],
            },
            checkout:      Checkout::Unused,
            outputs:       OutputFolders::new(
                root.clone(),
                root.join("target"),
                BuildFolder::Target,
            ),
        };
        let tree = tree::read(&root, &env, &VARIABLES.read(&env))?;
        Ok(Self {
            dir,
            versions: fake_versions(),
            env,
            facts: workspace(&root)?,
            inputs,
            tree,
        })
    }

    fn keys(&self, line: &str) -> ResultOf<StepKeys> { self.step(&self.tree, line, &self.inputs) }

    fn step(&self, tree: &Tree, line: &str, inputs: &KeyInputs) -> ResultOf<StepKeys> {
        let call = tests::command(line)?;
        let step = match &call {
            StepCommand::Test(test) => Step::Test(test),
            StepCommand::Lint(request) => Step::Lint(request, &self.versions),
            _ => return Err(line.into()),
        };
        let scope = step.scope(&self.facts)?;
        Ok(key::keys(tree, step, &scope, inputs))
    }

    fn pair(&self, tree: &Tree, inputs: &KeyInputs) -> ResultOf<Keys> {
        Ok(Keys {
            test: self.step(tree, "test a", inputs)?,
            lint: self.step(tree, "lint", inputs)?,
        })
    }
}

struct Keys {
    test: StepKeys,
    lint: StepKeys,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Change {
    Same,
    Changed,
}

const ALL: [Change; 5] = [Changed; 5];
const NONE: [Change; 5] = [Same; 5];
const TEST_ONLY: [Change; 5] = [Changed, Same, Same, Changed, Same];
const LINT_ONLY: [Change; 5] = [Same, Changed, Same, Same, Same];
const BUILD_ONLY: [Change; 5] = [Same, Same, Changed, Same, Same];

fn difference<T: PartialEq>(a: &T, b: &T) -> Change { if a == b { Same } else { Changed } }

impl Keys {
    // Compare test, lint, build, test content and lint content, in that order.
    fn compare(&self, other: &Self, expected: [Change; 5], case: &str) {
        assert_eq!(
            [
                difference(&self.test.verdict, &other.test.verdict),
                difference(&self.lint.verdict, &other.lint.verdict),
                difference(&self.test.build, &other.test.build),
                difference(&self.test.content, &other.test.content),
                difference(&self.lint.content, &other.lint.content),
            ],
            expected,
            "{case}"
        );
    }
}

#[test]
fn key_parts() -> ResultOf<()> {
    let project = Project::new()?;
    let baseline = project.pair(&project.tree, &project.inputs)?;
    assert!(matches!(baseline.test.build, BuildIdentity::Known(_)));
    assert!(matches!(baseline.lint.verdict, VerdictKey::Lint(_, _)));
    for verdict in [&baseline.test.verdict, &baseline.lint.verdict] {
        let text = verdict.to_string();
        assert_eq!(text.len(), 64);
        assert!(
            text.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
    let root = project.dir.path().canonicalize()?;
    let other_program = Hash::file(&root.join("ignored/taplo"))?;
    for (name, inputs, expected) in [
        ("same", project.inputs.clone(), NONE),
        (
            "lint settings",
            KeyInputs {
                lint_settings: other_program,
                ..project.inputs.clone()
            },
            [Changed, Changed, Same, Same, Same],
        ),
        (
            "fixed terminal",
            KeyInputs {
                policy: EnvironmentPolicy {
                    fixed: Environment::from([("TERM".into(), "ansi".into())]),
                    ..project.inputs.policy.clone()
                },
                ..project.inputs.clone()
            },
            TEST_ONLY,
        ),
        (
            "compiler",
            KeyInputs {
                rustc: "rustc 2".into(),
                ..project.inputs.clone()
            },
            ALL,
        ),
        (
            "version",
            KeyInputs {
                program: other_program,
                ..project.inputs.clone()
            },
            [Changed, Changed, Changed, Same, Same],
        ),
        (
            "forwarded",
            KeyInputs {
                forwarded: Environment::from([("CUSTOM".into(), String::new())]),
                ..project.inputs.clone()
            },
            TEST_ONLY,
        ),
        (
            "checkout",
            KeyInputs {
                checkout: Checkout::Pinned("revision".into()),
                ..project.inputs.clone()
            },
            [Changed, Same, Changed, Changed, Same],
        ),
    ] {
        baseline.compare(&project.pair(&project.tree, &inputs)?, expected, name);
    }
    compare_folders(&project, &baseline, &root)?;
    let another = Project::new()?;
    baseline.compare(
        &another.pair(&another.tree, &project.inputs)?,
        ALL,
        "Git root",
    );
    Ok(())
}

fn compare_folders(project: &Project, baseline: &Keys, root: &Path) -> ResultOf<()> {
    let target = root.join("target");
    fs::create_dir(&target)?;
    symlink(&target, root.join("alias"))?;
    let outputs = |target: PathBuf, build: PathBuf| {
        OutputFolders::new(root.to_path_buf(), target, BuildFolder::Named(build))
    };
    for (name, inputs, expected) in [
        (
            "target",
            KeyInputs {
                outputs: outputs(root.join("elsewhere"), target.clone()),
                ..project.inputs.clone()
            },
            BUILD_ONLY,
        ),
        (
            "build",
            KeyInputs {
                outputs: outputs(target.clone(), root.join("build")),
                ..project.inputs.clone()
            },
            BUILD_ONLY,
        ),
        (
            "resolved folders",
            KeyInputs {
                outputs: outputs(root.join("alias"), root.join("alias")),
                ..project.inputs.clone()
            },
            NONE,
        ),
        (
            "implicit build",
            KeyInputs {
                outputs: outputs(target.clone(), target),
                ..project.inputs.clone()
            },
            NONE,
        ),
    ] {
        baseline.compare(&project.pair(&project.tree, &inputs)?, expected, name);
    }
    Ok(())
}

#[test]
fn environment_keys() -> ResultOf<()> {
    let mut project = Project::new()?;
    let baseline = project.pair(&project.tree, &project.inputs)?;
    for (name, value, expected) in [
        ("RUSTFLAGS", "x", ALL),
        ("CARGO_PROFILE_DEV_DEBUG", "1", ALL),
        ("NEXTEST_CARGO_PROFILE", "release", ALL),
        ("CARGO_MAKEFLAGS", "-j", NONE),
        (crate::constants::SETTINGS, "settings.toml", NONE),
        (
            "NEXTEST_RETRIES",
            "1",
            [Changed, Changed, Same, Changed, Changed],
        ),
        ("COLOR", "", TEST_ONLY),
        ("DEMO_INPUT", "a", TEST_ONLY),
        ("TERM", "xterm", NONE),
        ("UNRELATED", "x", NONE),
    ] {
        project.tree.env.insert(name.into(), value.into());
        baseline.compare(
            &project.pair(&project.tree, &project.inputs)?,
            expected,
            name,
        );
        project.tree.env.remove(name);
    }
    Ok(())
}

#[test]
fn source_scope() -> ResultOf<()> {
    let project = Project::new()?;
    let root = project.dir.path();
    let read = || {
        project.pair(
            &tree::read(root, &project.env, &VARIABLES.read(&project.env))?,
            &project.inputs,
        )
    };
    let mut previous = project.pair(&project.tree, &project.inputs)?;
    let index = root.join(".git/index");
    let original = fs::read(&index)?;
    fs::File::open(root.join("a/src/lib.rs"))?.set_modified(std::time::UNIX_EPOCH)?;
    previous.compare(&read()?, NONE, "metadata only");
    assert_eq!(fs::read(index)?, original);
    for (path, expected) in [
        ("ignored/output", NONE),
        ("session/log", NONE),
        ("run/log", NONE),
        ("c/src/lib.rs", [Same, Changed, Same, Same, Changed]),
        ("c/Cargo.toml", ALL),
        ("b/src/lib.rs", ALL),
        ("a/src/lib.rs", ALL),
        ("notes\nsecond line", ALL),
    ] {
        let file = root.join(path);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(file, "edited\n")?;
        let current = read()?;
        previous.compare(&current, expected, path);
        previous = current;
    }
    Ok(())
}

#[test]
fn changed_entries_and_commit() -> ResultOf<()> {
    let project = Project::new()?;
    let root = project.dir.path();
    let read = || {
        project.pair(
            &tree::read(root, &project.env, &VARIABLES.read(&project.env))?,
            &project.inputs,
        )
    };
    let original = project.pair(&project.tree, &project.inputs)?;
    fs::remove_file(root.join("link"))?;
    symlink("b/src/lib.rs", root.join("link"))?;
    let linked = read()?;
    original.compare(&linked, ALL, "link to identical content");
    fs::remove_file(root.join("a/src/lib.rs"))?;
    let deleted = read()?;
    linked.compare(&deleted, ALL, "delete");
    let file = root.join("a/src/new\nfile");
    fs::write(&file, "first")?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
    let added = read()?;
    deleted.compare(&added, ALL, "untracked");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
    let executable = read()?;
    added.compare(
        &executable,
        [Changed, Same, Changed, Changed, Same],
        "mode only",
    );
    fs::write(file, "second")?;
    let changed = read()?;
    executable.compare(&changed, ALL, "untracked content");
    commit(root)?;
    changed.compare(
        &read()?,
        [Same, Changed, Same, Same, Changed],
        "commit identical content",
    );
    let mode_file = root.join("a/src/other");
    fs::write(&mode_file, "data")?;
    fs::set_permissions(&mode_file, fs::Permissions::from_mode(0o645))?;
    let with_mode = read()?;
    commit(root)?;
    with_mode.compare(
        &read()?,
        [Same, Changed, Same, Same, Changed],
        "owner cannot execute",
    );
    Ok(())
}

#[test]
fn command_words() -> ResultOf<()> {
    let project = Project::new()?;
    for (before, after, verdict, build) in [
        ("lint", "lint a", Same, Same),
        ("lint", "lint --check", Changed, Same),
        ("test a", "test a --filter one", Changed, Same),
        (
            "test a --filter one --filter two",
            "test a --filter two --filter one --filter one",
            Same,
            Same,
        ),
        ("test a --filter x", "test a --filter y", Changed, Same),
        ("test a", "test a --test suite", Changed, Changed),
        ("test a", "test a --run-ignored only", Changed, Changed),
        ("test a", "test a --features fast", Changed, Changed),
        (
            "test a --features a,bc",
            "test a --features ab,c",
            Changed,
            Changed,
        ),
        ("test", "test a,b", Changed, Same),
        ("test a,b", "test b,a", Changed, Same),
        (
            "test --features a,bc",
            "test --features ab,c",
            Changed,
            Same,
        ),
        ("test a", "test b", Changed, Changed),
    ] {
        let a = project.keys(before)?;
        let b = project.keys(after)?;
        assert_eq!(
            [
                difference(&a.verdict, &b.verdict),
                difference(&a.content, &b.content),
                difference(&a.build, &b.build)
            ],
            [verdict, verdict, build],
            "{before} vs {after}"
        );
    }
    for line in ["test", "test a,b"] {
        assert_eq!(project.keys(line)?.build, BuildIdentity::NotSinglePackage);
    }
    for (workspace, target, build) in [
        ("relative", "/out", "/work"),
        ("/repo", "relative", "/work"),
        ("/repo", "/out", "relative"),
        ("/repo", "/out", ""),
    ] {
        let inputs = KeyInputs {
            outputs: OutputFolders::new(
                workspace.into(),
                target.into(),
                BuildFolder::Named(build.into()),
            ),
            ..project.inputs.clone()
        };
        let invalid = project.step(&project.tree, "test a", &inputs)?;
        assert_eq!(invalid.build, BuildIdentity::InvalidFolders);
        assert_eq!(invalid.verdict, project.keys("test a")?.verdict);
    }
    Ok(())
}

#[test]
fn gpu_and_checkout() -> ResultOf<()> {
    let project = Project::new()?;
    let select = |mode, filter: &str, target: &str| -> ResultOf<StepKeys> {
        let inputs = KeyInputs {
            gpu: GpuTestSelection {
                filter:  filter.into(),
                targets: vec![target.into()],
            },
            ..project.inputs.clone()
        };
        let line = match mode {
            GpuTests::Only => "test a --gpu-tests only",
            GpuTests::None => "test a --gpu-tests none",
            GpuTests::WithTheOthers => "test a",
        };
        project.step(&project.tree, line, &inputs)
    };
    let base = select(GpuTests::Only, "test(draw)", "device")?;
    for other in [
        select(GpuTests::None, "test(draw)", "device")?,
        select(GpuTests::Only, "test(render)", "device")?,
        select(GpuTests::Only, "test(draw)", "other")?,
    ] {
        assert_ne!(base.verdict, other.verdict);
        assert_ne!(base.build, other.build);
        assert_ne!(base.content, other.content);
    }
    let checkout = |checkout| {
        project.step(
            &project.tree,
            "test a",
            &KeyInputs {
                checkout,
                ..project.inputs.clone()
            },
        )
    };
    assert_ne!(
        checkout(Checkout::Pinned("a".into()))?.verdict,
        checkout(Checkout::Pinned("b".into()))?.verdict
    );
    let call = Uuid::now_v7();
    let first = checkout(Checkout::Unpinned(call))?;
    assert_eq!(first, checkout(Checkout::Unpinned(call))?);
    assert_ne!(
        first.verdict,
        checkout(Checkout::Unpinned(Uuid::now_v7()))?.verdict
    );
    Ok(())
}

const LOG: &str = "first\nsecond\nthird\nfourth\nfifth\nsixth\n";
const PASS: &str =
    "`verify.sh lint` passed 2025-01-01 00:00:00 UTC, run by tester\nsaved_s=42\nstatus=0\n";
const FAIL: &str = "`verify.sh lint` failed with status 1 2025-01-01 00:00:00 UTC, run by tester\nsaved_s=42\nstatus=1\n";
const MAC: &str = "`verify.sh test a` passed on the Mac 2025-01-01 05:30:00 IST, run by tester\nsaved_s=42\nstatus=0\nhost=mac\n";

fn run(words: &str) -> ResultOf<Run<'_>> {
    Ok(Run {
        status: 0,
        judgment: Judgment::Complete,
        execution: Execution::Single(Host::Local),
        claim: Claim::Returned,
        source: Source::Same,
        words,
        role: Author::try_from("tester")?,
        seconds: 42,
        zone: Zone::Unavailable,
        time: "2025-01-01T00:00:00Z".parse()?,
    })
}

fn files(folder: &Path) -> std::io::Result<BTreeMap<String, String>> {
    fs::read_dir(folder)?
        .map(|entry| {
            let entry = entry?;
            Ok((
                entry.file_name().to_string_lossy().into_owned(),
                fs::read_to_string(entry.path())?,
            ))
        })
        .collect()
}

impl Project {
    fn cache(&self) -> PathBuf { Path::new(&self.env["UNIT_RUN_DIR"]).join("verify_cache") }
    fn record(&self, start: &StepKeys, end: &StepKeys, result: &Run<'_>) -> ResultOf<Record> {
        let log = self.dir.path().join("ignored/output");
        fs::write(&log, LOG)?;
        let saved = ResultStore::new(&VARIABLES.read(&self.env), Transfer::Plain);
        Ok(saved.record(start, end, &log, result, &self.env, HANG_GUARD)?)
    }
}

#[test]
fn empty_author() {
    for (text, reason) in [
        ("", "the author is empty"),
        ("name\nstatus=0", "the author contains a line break"),
        ("name\rhost=mac", "the author contains a line break"),
    ] {
        assert_eq!(
            Author::try_from(text).map_err(|error| error.to_string()),
            Err(reason.to_owned()),
            "{text:?}"
        );
    }
}

#[test]
fn session_folders() -> ResultOf<()> {
    let session = PathBuf::from("/unit/session");
    let mut env = Environment::from([
        ("UNIT_SESSION_DIR".into(), session.display().to_string()),
        ("UNIT_RUN_DIR".into(), "/unit/run".into()),
    ]);
    assert_eq!(
        Activity::from(&VARIABLES.read(&env)),
        Activity::Session(session.clone())
    );
    for (name, expected) in [
        ("UNIT_RUN_DIR", PathBuf::from("/unit/run/verify_cache")),
        ("UNIT_SESSION_DIR", session.join("verify_cache")),
    ] {
        let ResultStore::Folder(folder) = ResultStore::new(&VARIABLES.read(&env), Transfer::Plain)
        else {
            return Err(name.into());
        };
        assert_eq!(folder, expected);
        env.remove(name);
    }
    assert_eq!(
        Activity::from(&VARIABLES.read(&env)),
        Activity::OutsideSession
    );
    let names = SessionVariables {
        results:  &["FIRST", "SECOND"],
        activity: "ACTIVE",
    };
    let empty = Environment::from([
        ("FIRST".into(), String::new()),
        ("SECOND".into(), "/second".into()),
        ("ACTIVE".into(), String::new()),
    ]);
    let folders = names.read(&empty);
    assert_eq!(folders.named, [PathBuf::from("/second")]);
    assert_eq!(Activity::from(&folders), Activity::OutsideSession);
    let ResultStore::Folder(folder) = ResultStore::new(&folders, Transfer::Plain) else {
        return Err("empty first folder".into());
    };
    assert_eq!(folder, Path::new("/second/verify_cache"));
    assert!(matches!(
        ResultStore::new(&VARIABLES.read(&env), Transfer::Plain),
        ResultStore::Disabled
    ));
    Ok(())
}

#[test]
fn record_replaces_the_opposite_verdict() -> ResultOf<()> {
    let project = Project::new()?;
    let lint = project.keys("lint")?;
    let pass = run("lint")?;
    let fail = Run { status: 1, ..pass };
    for (result, extension, text) in [
        (pass, "pass", PASS),
        (fail, "fail", FAIL),
        (pass, "pass", PASS),
    ] {
        assert_eq!(project.record(&lint, &lint, &result)?, Record::Recorded);
        assert_eq!(
            files(&project.cache())?,
            BTreeMap::from([
                (format!("{}.{extension}", lint.verdict), text.into()),
                (format!("{}.log", lint.verdict), LOG.into()),
            ])
        );
    }
    let log = project.cache().join(format!("{}.log", lint.verdict));
    fs::remove_file(&log)?;
    fs::create_dir(log)?;
    assert!(project.record(&lint, &lint, &pass).is_err());
    let store = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    assert_eq!(
        store.lookup(&lint, Machine::Any, &lookup_facts("lint", &project.env)),
        Lookup::Miss(Miss::Missing)
    );
    Ok(())
}

#[test]
fn record_test_despite_no_cache() -> ResultOf<()> {
    let project = Project::new()?;
    let keys = project.keys("test a --no-cache")?;
    let offset = FixedOffset::east_opt(19_800).ok_or("invalid offset")?;
    let word = String::from("mac");
    let label = String::from("the Mac");
    let host = HostName {
        word:  &word,
        label: &label,
    };
    let mac = Run {
        execution: Execution::Single(Host::Named(&host)),
        zone: Zone::User(offset, "IST"),
        ..run("test a")?
    };
    assert_eq!(project.record(&keys, &keys, &mac)?, Record::Recorded);
    assert_eq!(
        files(&project.cache())?,
        BTreeMap::from([
            (format!("{}.pass", keys.verdict), MAC.into()),
            (format!("{}.log", keys.verdict), LOG.into()),
        ])
    );
    Ok(())
}

#[test]
fn record_requires_a_judgment() -> ResultOf<()> {
    let project = Project::new()?;
    fs::create_dir_all(project.cache())?;
    let lint = project.keys("lint")?;
    let test = project.keys("test a")?;
    let pass = run("lint")?;
    let fail = Run { status: 1, ..pass };
    for result in [
        Run { status: 2, ..fail },
        Run { status: 3, ..fail },
        Run {
            status: 125,
            ..fail
        },
        Run {
            status: 128,
            ..fail
        },
        Run {
            status: 137,
            ..fail
        },
        Run {
            judgment: Judgment::Killed,
            ..fail
        },
        Run {
            judgment: Judgment::PlacementFailed,
            ..fail
        },
        Run {
            judgment: Judgment::IncompleteFix,
            ..fail
        },
        Run {
            judgment: Judgment::FixLimit,
            ..fail
        },
        Run {
            execution: Execution::Dual,
            ..pass
        },
        Run {
            execution: Execution::RemoteMend,
            ..pass
        },
        Run {
            claim: Claim::Lost,
            ..pass
        },
        Run {
            source: Source::Changed,
            ..pass
        },
    ] {
        assert_eq!(
            project.record(&lint, &lint, &result)?,
            Record::Silent,
            "{result:?}"
        );
        assert_eq!(files(&project.cache())?, BTreeMap::new(), "{result:?}");
    }
    for status in [1, 125] {
        let result = Run {
            status,
            ..run("test a")?
        };
        assert_eq!(project.record(&test, &test, &result)?, Record::Silent);
        assert_eq!(files(&project.cache())?, BTreeMap::new());
    }
    for judgment in [
        Judgment::Killed,
        Judgment::PlacementFailed,
        Judgment::IncompleteFix,
        Judgment::FixLimit,
    ] {
        assert_eq!(
            project.record(&lint, &lint, &Run { judgment, ..pass })?,
            Record::Recorded
        );
    }
    Ok(())
}

#[test]
fn watch_and_end_keys_share_the_step_scope() -> ResultOf<()> {
    let project = Project::new()?;
    let root = project.dir.path();
    let StepCommand::Test(test) = tests::command("test a")? else {
        return Err("expected test".into());
    };
    let step = Step::Test(&test);
    let scope = Rc::new(step.scope(&project.facts)?);
    let start = key::keys(&project.tree, step, &scope, &project.inputs);
    drop(project.facts);
    let folders = VARIABLES.read(&project.env);
    let mut watch = Watch::start(root, &project.env, &folders, Rc::clone(&scope))?;
    fs::write(root.join("c/src/lib.rs"), "unrelated")?;
    assert_eq!(watch.check(), Check::Same);
    let end = tree::read(root, &project.env, &folders)?;
    assert_eq!(key::keys(&end, step, &scope, &project.inputs), start);
    fs::write(root.join("b/src/lib.rs"), "dependency")?;
    assert_eq!(watch.check(), Check::Changed("b/src/lib.rs".into()));
    let edited = tree::read(root, &project.env, &folders)?;
    assert_ne!(
        key::keys(&edited, step, &scope, &project.inputs).content,
        start.content
    );
    Ok(())
}

#[test]
fn record_requires_stable_keys() -> ResultOf<()> {
    let project = Project::new()?;
    fs::create_dir_all(project.cache())?;
    let root = project.dir.path();
    let update = KeyInputs {
        program: Hash::file(&root.join("ignored/taplo"))?,
        ..project.inputs.clone()
    };
    fs::write(root.join("a/src/lib.rs"), "edited")?;
    let edited = tree::read(root, &project.env, &VARIABLES.read(&project.env))?;
    for (line, expected) in [
        (
            "test a",
            "the tree changed while test ran, so this result was not recorded; the next test runs again.",
        ),
        (
            "lint",
            "the tree changed while lint ran, so this result was not recorded; the next lint runs again.",
        ),
    ] {
        let start = project.keys(line)?;
        let tools = project.step(&project.tree, line, &update)?;
        let end = project.step(&edited, line, &project.inputs)?;
        let result = run(line)?;
        assert_eq!(project.record(&start, &tools, &result)?, Record::Silent);
        assert_eq!(
            project.record(&start, &end, &result)?,
            Record::Line(format!("{PREFIX} {expected}\n"))
        );
        assert_eq!(files(&project.cache())?, BTreeMap::new());
    }
    Ok(())
}

fn lookup_facts<'a>(words: &'a str, env: &'a Environment) -> LookupFacts<'a> {
    LookupFacts {
        words,
        host: &REMOTE,
        saved: SavedResults::ByRule,
        membership: Membership::Valid,
        environment: env,
        limit: HANG_GUARD,
        stage: LookupStage::First,
        display: DisplayMode::Full,
    }
}

#[test]
fn lint_tool_versions() -> ResultOf<()> {
    let mut project = Project::new()?;
    let saved = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let baseline = project.pair(&project.tree, &project.inputs)?;
    let facts = lookup_facts("lint", &project.env);
    let result = run("lint")?;
    fs::create_dir_all(project.cache())?;
    for (tool, version) in [
        (LintTool::Mend, "git_hash: abc123\nbuild_id: second\n"),
        (LintTool::Rustfmt, "fmt 2\n"),
        (LintTool::Clippy, "clippy 2\n"),
        (LintTool::Taplo, "taplo 2\n"),
    ] {
        let case = format!("{tool:?}");
        project.versions = versions_with(tool, ExitStatus::default(), version.as_bytes());
        let current = project.pair(&project.tree, &project.inputs)?;
        assert!(matches!(current.lint.verdict, VerdictKey::Lint(_, _)));
        assert_ne!(
            baseline.lint.verdict.to_string(),
            current.lint.verdict.to_string(),
            "{case}"
        );
        baseline.compare(&current, LINT_ONLY, &case);
        project.versions = versions_with(tool, ExitStatus::default(), b"");
        let unavailable = project.pair(&project.tree, &project.inputs)?;
        assert_eq!(unavailable.lint.verdict, VerdictKey::UnknownTools, "{case}");
        baseline.compare(&unavailable, LINT_ONLY, &case);
        assert!(matches!(
            saved.lookup(&unavailable.lint, Machine::Any, &facts),
            Lookup::Miss(Miss::Tools)
        ));
        assert_eq!(
            project.record(&unavailable.lint, &unavailable.lint, &result)?,
            Record::Silent
        );
        assert_eq!(files(&project.cache())?, BTreeMap::new());
    }
    executable(&project.dir.path().join("ignored/cargo"), "kill -STOP $$")?;
    project.versions = tools::versions(&project.env, EXPIRING_LIMIT);
    assert!(matches!(
        project.versions,
        LintVersions::Unknown(ToolError::Timeout {
            tool: LintTool::Mend,
        })
    ));
    let unavailable = project.pair(&project.tree, &project.inputs)?;
    assert_eq!(unavailable.lint.verdict, VerdictKey::UnknownTools);
    baseline.compare(&unavailable, LINT_ONLY, "mend timeout");
    Ok(())
}

#[test]
fn tool_processes_give_all_versions() -> ResultOf<()> {
    let dir = TempDir::new()?;
    fake_tools(dir.path())?;
    let env = Environment::from([("PATH".into(), dir.path().display().to_string())]);
    match (tools::versions(&env, HANG_GUARD), fake_versions()) {
        (LintVersions::Known(read), LintVersions::Known(expected)) => assert_eq!(read, expected),
        unknown => return Err(format!("{unknown:?}").into()),
    }
    Ok(())
}

#[test]
fn tool_output_without_an_identity() -> ResultOf<()> {
    let success = ExitStatus::default();
    let failure = ExitStatus::from_raw(1 << 8);
    for (tool, name) in LINT_TOOLS {
        let text = FakeVersion::from(tool).text;
        for (status, stdout) in [(success, ""), (success, " \n"), (failure, text)] {
            let versions = versions_with(tool, status, stdout.as_bytes());
            let LintVersions::Unknown(error @ ToolError::NoVersion { tool: found }) = versions
            else {
                return Err(format!("{versions:?}").into());
            };
            assert_eq!(found, tool);
            assert_eq!(error.to_string(), format!("{name}: no version"));
        }
        for stdout in [b"\xff\n".as_slice(), b"a\0b\n"] {
            let versions = versions_with(tool, success, stdout);
            assert!(
                matches!(versions, LintVersions::Unknown(ToolError::BadText { tool: found }) if found == tool),
                "{versions:?}"
            );
        }
    }
    for identity in [
        "git_hash: unknown\nbuild_id: ok\n",
        "git_hash: abc123\n",
        "git_hash: abc123\nbuild_id: unknown\n",
        "git_hash: a\ngit_hash: b\nbuild_id: first\n",
    ] {
        assert!(
            matches!(
                versions_with(LintTool::Mend, success, identity.as_bytes()),
                LintVersions::Unknown(ToolError::BadField {
                    tool: LintTool::Mend,
                    ..
                })
            ),
            "{identity}"
        );
    }
    Ok(())
}

#[test]
fn tool_errors() -> ResultOf<()> {
    let dir = TempDir::new()?;
    let mut env = Environment::new();
    assert!(matches!(
        tools::versions(&env, HANG_GUARD),
        LintVersions::Unknown(ToolError::MissingPath {
            tool: LintTool::Mend,
        })
    ));
    env.insert("PATH".into(), dir.path().display().to_string());
    assert!(matches!(
        tools::versions(&env, HANG_GUARD),
        LintVersions::Unknown(ToolError::Start {
            tool: LintTool::Mend,
            ..
        })
    ));
    let read = ToolError::Read {
        tool:   LintTool::Clippy,
        source: std::io::Error::other("output"),
    };
    assert!(read.to_string().to_ascii_lowercase().contains("clippy"));
    Ok(())
}

fn seed(project: &Project, keys: &StepKeys, records: &[(&str, &str)]) -> ResultOf<()> {
    let folder = project.cache();
    fs::create_dir_all(&folder)?;
    for (extension, text) in records {
        fs::write(folder.join(format!("{}.{extension}", keys.verdict)), text)?;
    }
    Ok(())
}

#[test]
fn mend_after_wait() -> ResultOf<()> {
    let project = Project::new()?;
    let lint = project.keys("lint")?;
    seed(&project, &lint, &[("pass", PASS), ("log", LOG)])?;
    let saved = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let mut facts = lookup_facts("lint", &project.env);
    assert!(matches!(
        saved.lookup(&lint, Machine::Any, &facts),
        Lookup::Reused { .. }
    ));
    facts.stage = LookupStage::AfterWait;
    assert!(matches!(
        saved.lookup(&lint, Machine::Any, &facts),
        Lookup::Reused { .. }
    ));
    fs::write(
        project.dir.path().join("ignored/cargo.d/mend"),
        "git_hash: abc123\nbuild_id: new\n",
    )?;
    assert!(matches!(
        saved.lookup(&lint, Machine::Any, &facts),
        Lookup::Miss(Miss::Tools)
    ));
    let original = files(&project.cache())?;
    assert_eq!(project.record(&lint, &lint, &run("lint")?)?, Record::Silent);
    fs::remove_file(project.dir.path().join("ignored/cargo.d/mend"))?;
    assert_eq!(project.record(&lint, &lint, &run("lint")?)?, Record::Silent);
    assert_eq!(files(&project.cache())?, original);
    Ok(())
}

#[test]
fn lookup() -> ResultOf<()> {
    let project = Project::new()?;
    let saved = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let lint = project.keys("lint")?;
    let package = project.keys("lint a")?;
    let mac = project.keys("test a")?;
    let old = project.keys("test b")?;
    let filter = project.keys("test a --filter fast")?;
    let old_record = "`verify.sh test b` passed earlier\nsaved_s=9\n";
    let filtered = "`verify.sh test a --filter fast` passed earlier\nstatus=0\n";
    seed(
        &project,
        &lint,
        &[("pass", PASS), ("fail", FAIL), ("log", LOG)],
    )?;
    seed(&project, &mac, &[("pass", MAC), ("log", LOG)])?;
    seed(&project, &old, &[("pass", old_record), ("log", LOG)])?;
    seed(&project, &filter, &[("pass", filtered), ("log", LOG)])?;
    let initial = files(&project.cache())?;
    let coverage = format!(
        "{PREFIX} lint covers the workspace and every changed member, so that result answers this package too.\n"
    );
    for (keys, machine, words, first, extra, seconds) in [
        (
            &package,
            Machine::Local,
            "lint a",
            "`verify.sh lint` passed 2025-01-01 00:00:00 UTC, run by tester",
            coverage.as_str(),
            42,
        ),
        (
            &mac,
            Machine::Named(&REMOTE),
            "test a",
            "`verify.sh test a` passed on the Mac 2025-01-01 05:30:00 IST, run by tester",
            "",
            42,
        ),
        (
            &old,
            Machine::Local,
            "test b",
            "`verify.sh test b` passed earlier",
            "",
            9,
        ),
    ] {
        let facts = lookup_facts(words, &project.env);
        let response = saved.lookup(keys, machine, &facts);
        let Lookup::Reused {
            lines,
            saved: duration,
        } = response
        else {
            return Err(format!("{words}: {response:?}").into());
        };
        assert_eq!(duration, SavedTime::Seconds(seconds));
        let log = project.cache().join(format!("{}.log", keys.verdict));
        assert_eq!(
            lines,
            format!(
                "{PREFIX} PASS (recorded) — {first}\n\
             {extra}{PREFIX} the tree and every input are unchanged since, so nothing was rebuilt or re-run.\n\
             {PREFIX} that run's output is {}; its last lines:\n\
             second\nthird\nfourth\nfifth\nsixth\n\
             {PREFIX} add --no-cache to run it anyway (a flake hunt).\n",
                log.display()
            ).into_bytes()
        );
    }
    check_filtered_pass(&saved, &filter, &project.env)?;
    assert_eq!(files(&project.cache())?, initial);
    fs::remove_file(project.cache().join(format!("{}.pass", lint.verdict)))?;
    let remaining = files(&project.cache())?;
    let facts = lookup_facts("lint", &project.env);
    let Lookup::Replayed {
        status,
        lines,
        saved: SavedTime::Seconds(42),
    } = saved.lookup(&lint, Machine::Any, &facts)
    else {
        return Err("expected lint failure".into());
    };
    assert_eq!(status, 1);
    assert_eq!(
        lines,
        format!(
            "{PREFIX} FAIL (recorded) — `verify.sh lint` failed with status 1 2025-01-01 00:00:00 UTC, run by tester\n\
         {PREFIX} the tree and every input are unchanged since, so lint would fail the same way; nothing was re-run. Its output:\n\
         {LOG}{PREFIX} FAIL (recorded), status 1: fix the error above, wherever it is in the workspace, then lint again. --no-cache runs it anyway.\n"
        ).into_bytes()
    );
    assert_eq!(files(&project.cache())?, remaining);
    check_log_bytes(&project, &lint, &saved, &facts)
}

fn check_filtered_pass(saved: &ResultStore, filter: &StepKeys, env: &Environment) -> ResultOf<()> {
    let mut facts = lookup_facts("test a --filter fast", env);
    facts.display = DisplayMode::Filter;
    let Lookup::Reused {
        lines,
        saved: SavedTime::Missing,
    } = saved.lookup(filter, Machine::Any, &facts)
    else {
        return Err("expected filter pass".into());
    };
    assert_eq!(
        lines,
        format!("{PREFIX} PASS (recorded), skipped — `verify.sh test a --filter fast` passed earlier; the tree and every input are unchanged since, so nothing was built or run (--no-cache runs it anyway).\n").into_bytes()
    );
    Ok(())
}

fn check_log_bytes(
    project: &Project,
    lint: &StepKeys,
    saved: &ResultStore,
    facts: &LookupFacts<'_>,
) -> ResultOf<()> {
    for (kind, metadata) in [("fail", FAIL), ("pass", PASS)] {
        let damaged_time = metadata.replace("saved_s=42", "saved_s=bad");
        seed(project, lint, &[(kind, &damaged_time)])?;
        fs::write(
            project.cache().join(format!("{}.log", lint.verdict)),
            b"message\xff\n",
        )?;
        let response = saved.lookup(lint, Machine::Any, facts);
        match (kind, response) {
            (
                "pass",
                Lookup::Reused {
                    lines,
                    saved: SavedTime::Invalid,
                },
            )
            | (
                "fail",
                Lookup::Replayed {
                    lines,
                    saved: SavedTime::Invalid,
                    status: 1,
                },
            ) => {
                assert!(lines.windows(9).any(|part| part == b"message\xff\n"));
            },
            (_, other) => return Err(format!("unexpected {kind} response {other:?}").into()),
        }
    }
    Ok(())
}

fn saved_passes() -> ResultOf<Project> {
    let project = Project::new()?;
    let lint = project.keys("lint")?;
    let mac = project.keys("test a")?;
    let local = project.keys("test b")?;
    seed(&project, &lint, &[("pass", PASS)])?;
    seed(&project, &mac, &[("pass", MAC)])?;
    seed(
        &project,
        &local,
        &[("pass", "`verify.sh test b` passed earlier\nstatus=0\n")],
    )?;
    Ok(project)
}

#[test]
fn lookup_rejects_an_unknown_lint_package() -> ResultOf<()> {
    let project = saved_passes()?;
    let saved = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let mut metadata = project.facts.metadata().clone();
    metadata.workspace_members.retain(|id| id.repr != "b");
    let StepCommand::Lint(step) = tests::command("lint b")? else {
        return Err("expected lint".into());
    };
    let incomplete = WorkspaceFacts::from(metadata);
    let lint = Step::Lint(&step, &project.versions);
    let missing = key::keys(
        &project.tree,
        lint,
        &lint.scope(&incomplete)?,
        &project.inputs,
    );
    assert_eq!(
        saved.lookup(
            &missing,
            Machine::Any,
            &LookupFacts {
                membership: key::membership(&step.scope, &incomplete),
                ..lookup_facts("lint b", &project.env)
            }
        ),
        Lookup::UnknownPackage("b".into())
    );
    Ok(())
}

#[test]
fn lookup_treats_an_unrecognized_host_as_damage() -> ResultOf<()> {
    let project = saved_passes()?;
    let saved = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let mac = project.keys("test a")?;
    let other_host = HostName {
        word:  "builder",
        label: "the builder",
    };
    let other = LookupFacts {
        host: &other_host,
        ..lookup_facts("test a", &project.env)
    };
    assert_eq!(
        saved.lookup(&mac, Machine::Any, &other),
        Lookup::Miss(Miss::Damaged)
    );
    Ok(())
}

#[test]
fn test_lookup_ignores_a_failure_record() -> ResultOf<()> {
    let project = saved_passes()?;
    let saved = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let only_failure = project.keys("test")?;
    seed(&project, &only_failure, &[("fail", FAIL)])?;
    assert_eq!(
        saved.lookup(
            &only_failure,
            Machine::Any,
            &lookup_facts("test", &project.env)
        ),
        Lookup::Miss(Miss::Missing)
    );
    Ok(())
}

#[test]
fn lookup_respects_machine_and_cache_policy() -> ResultOf<()> {
    let project = saved_passes()?;
    let saved = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let lint = project.keys("lint")?;
    let mac = project.keys("test a")?;
    let local = project.keys("test b")?;
    let ignored = project.keys("test a --no-cache")?;
    let initial = files(&project.cache())?;
    let normal = SavedResults::ByRule;
    let named = Machine::Named(&REMOTE);
    for (keys, words, machine, policy, expected) in [
        (&mac, "test a", Machine::Local, normal, Miss::Machine),
        (&local, "test b", named, normal, Miss::Machine),
        (&lint, "lint", named, normal, Miss::Machine),
        (&mac, "test a", Machine::Other, normal, Miss::Machine),
        (
            &ignored,
            "test a",
            Machine::Any,
            SavedResults::Ignore,
            Miss::Disabled,
        ),
    ] {
        let facts = LookupFacts {
            saved: policy,
            ..lookup_facts(words, &project.env)
        };
        let response = saved.lookup(keys, machine, &facts);
        let Lookup::Miss(reason) = response else {
            return Err(format!("{words}: {response:?}").into());
        };
        assert_eq!(reason, expected, "{words} {machine:?}");
    }
    assert_eq!(files(&project.cache())?, initial);
    Ok(())
}

#[test]
fn disabled_store_neither_reads_nor_records() -> ResultOf<()> {
    let project = saved_passes()?;
    let mac = project.keys("test a")?;
    let initial = files(&project.cache())?;
    for (env, transfer) in [
        (&project.env, Transfer::Env),
        (&project.env, Transfer::Fetch),
        (&Environment::new(), Transfer::Plain),
    ] {
        let disabled = ResultStore::new(&VARIABLES.read(env), transfer);
        let facts = lookup_facts("test a", &project.env);
        assert!(matches!(
            disabled.lookup(&mac, Machine::Named(&REMOTE), &facts),
            Lookup::Miss(Miss::Disabled)
        ));
        let log = project.dir.path().join("ignored/not-saved");
        fs::write(&log, "new output")?;
        assert_eq!(
            disabled.record(&mac, &mac, &log, &run("test a")?, env, HANG_GUARD)?,
            Record::Silent
        );
    }
    assert_eq!(files(&project.cache())?, initial);
    Ok(())
}

#[test]
fn lookup_rejects_damaged_verdict_files() -> ResultOf<()> {
    let project = saved_passes()?;
    let saved = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let lint = project.keys("lint")?;
    for text in [
        "",
        "saved\nstatus=\n",
        "`verify.sh lint` passed\nstatus=\n",
        "`verify.sh lint` passed\nstatus=bad\n",
        "`verify.sh lint` passed\nhost=\n",
        "`verify.sh lint` passed\nhost=other\n",
    ] {
        seed(&project, &lint, &[("pass", text)])?;
        let facts = lookup_facts("lint", &project.env);
        assert!(matches!(
            saved.lookup(&lint, Machine::Any, &facts),
            Lookup::Miss(Miss::Damaged)
        ));
    }
    Ok(())
}

#[test]
fn test_second_lookup_misses_when_the_selected_failure_is_removed() -> ResultOf<()> {
    let mut project = Project::new()?;
    let lint = project.keys("lint")?;
    seed(&project, &lint, &[("fail", FAIL), ("log", LOG)])?;
    let path = project.cache().join(format!("{}.fail", lint.verdict));
    project
        .env
        .insert("REMOVE".into(), path.display().to_string());
    let store = ResultStore::new(&VARIABLES.read(&project.env), Transfer::Plain);
    let mut facts = lookup_facts("lint", &project.env);
    assert!(matches!(
        store.lookup(&lint, Machine::Any, &facts),
        Lookup::Replayed { status: 1, .. }
    ));
    executable(
        &project.dir.path().join("ignored/cargo"),
        r#"
[ "$*" = 'mend --build-info' ] || exit 2
rm "$REMOVE" || exit 1
while IFS= read -r line; do printf '%s\n' "$line"; done < "$0.d/mend"
"#,
    )?;
    facts.stage = LookupStage::AfterWait;
    assert_eq!(
        store.lookup(&lint, Machine::Any, &facts),
        Lookup::Miss(Miss::Missing)
    );
    Ok(())
}

#[test]
fn commit_during_status_uses_the_new_head() -> ResultOf<()> {
    let mut project = Project::new()?;
    let root = project.dir.path();
    let wrapper = root.join("ignored").join(GIT);
    project.env.insert("ORIGINAL_PATH".into(), search_path()?);
    executable(
        &wrapper,
        &format!(
            r#"
export PATH="$ORIGINAL_PATH"
if [ "$2" = status ]; then
    {GIT} "$@" || exit 1
    printf 'new content\n' > a/src/lib.rs
    exec {GIT} -c user.name=Tester -c user.email=test@example.invalid commit -qam updated
fi
exec {GIT} "$@"
"#
        ),
    )?;
    let during = tree::read(root, &project.env, &VARIABLES.read(&project.env))?;
    fs::remove_file(wrapper)?;
    let after = tree::read(root, &project.env, &VARIABLES.read(&project.env))?;
    let actual = project.pair(&during, &project.inputs)?;
    project
        .pair(&project.tree, &project.inputs)?
        .compare(&actual, ALL, "commit during status");
    actual.compare(&project.pair(&after, &project.inputs)?, NONE, "new HEAD");
    Ok(())
}
